//! "Search in comments and strings" for file moves / renames: textual
//! occurrences of the old file name, qualified name or path that no language
//! server updates (comments, string literals, plain-text and config files).

use crate::file_moves::FileMove;
use crate::roots::{ProjectRoots, RootKind};
use ide_core::{FileEdit, Pos, Range, TextEdit, WorkspaceEdit};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

/// Files above this size are not searched.
const MAX_FILE: u64 = 1024 * 1024;
/// Occurrences reported at most.
const MAX_OCCURRENCES: usize = 5000;

const CODE_EXTENSIONS: &[&str] = &[
    "java", "kt", "kts", "scala", "groovy", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "rs", "py", "go",
    "c", "h", "cc", "cpp", "hpp", "cs", "swift", "rb", "php", "sh", "bash", "zsh", "dart", "lua",
];
const HASH_COMMENT: &[&str] = &["py", "sh", "bash", "zsh", "rb"];
const CLASS_FILES: &[&str] = &["java", "kt", "kts", "scala", "groovy"];

fn rel(root: &Path, path: &Path) -> Option<String> {
    let r = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    (!r.is_empty()).then_some(r)
}

fn ext(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or("", |(_, e)| e)
}

/// `com.acme.Foo` for `src/main/java/com/acme/Foo.java` (or a package folder).
fn qualified_name(roots: &ProjectRoots, rel: &str, is_dir: bool) -> Option<String> {
    let root = roots.root_for(rel)?;
    if !matches!(root.kind, RootKind::Source | RootKind::Test) {
        return None;
    }
    let inner = if root.path.is_empty() { rel } else { rel.strip_prefix(&root.path)?.trim_start_matches('/') };
    let inner = if is_dir {
        inner
    } else {
        if !CLASS_FILES.contains(&ext(inner)) {
            return None;
        }
        inner.rsplit_once('.')?.0
    };
    let fq = inner.replace('/', ".");
    (fq.contains('.') && fq.split('.').all(|s| !s.is_empty() && !s.contains(' '))).then_some(fq)
}

/// Text replacements (old → new) for `moves`, longest first: file name, class
/// name and qualified name (JVM files), and project-relative path.
pub fn move_replacements(root: &Path, roots: &ProjectRoots, moves: &[FileMove]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |old: String, new: String| {
        if old != new && !old.is_empty() && !new.is_empty() && !out.iter().any(|(o, _)| *o == old) {
            out.push((old, new));
        }
    };
    for m in moves {
        let (Some(from), Some(to)) = (rel(root, &m.from), rel(root, &m.to)) else { continue };
        let is_dir = m.from.is_dir() || m.to.is_dir();
        let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_owned();
        let (old_name, new_name) = (name(&from), name(&to));
        if !is_dir && old_name.contains('.') {
            push(old_name.clone(), new_name.clone());
            if CLASS_FILES.contains(&ext(&old_name))
                && let (Some((a, _)), Some((b, _))) = (old_name.rsplit_once('.'), new_name.rsplit_once('.'))
            {
                push(a.to_owned(), b.to_owned());
            }
        }
        if let (Some(a), Some(b)) = (qualified_name(roots, &from, is_dir), qualified_name(roots, &to, is_dir)) {
            push(a, b);
        }
        if from.contains('/') || to.contains('/') {
            push(from, to);
        }
    }
    out.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
    out
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Whether byte offset `at` of `line` is inside a comment or string literal (line-local heuristic).
fn in_comment_or_string(line: &str, at: usize, hash_comments: bool) -> bool {
    let t = line.trim_start();
    if t.starts_with("/*") || t.starts_with('*') {
        return true;
    }
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut prev = '\0';
    for (i, c) in line.char_indices() {
        if i >= at {
            return quote.is_some();
        }
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if c == '"' || c == '\'' || c == '`' {
                    quote = Some(c);
                } else if (prev == '/' && matches!(c, '/' | '*')) || (hash_comments && c == '#') {
                    return true;
                }
            }
        }
        prev = c;
    }
    quote.is_some()
}

fn utf16_col(line: &str, byte: usize) -> u32 {
    line[..byte].encode_utf16().count() as u32
}

/// Occurrences in one file's text.
fn occurrences_in(text: &str, extension: &str, replacements: &[(String, String)]) -> Vec<TextEdit> {
    let code = CODE_EXTENSIONS.contains(&extension);
    let hash = HASH_COMMENT.contains(&extension);
    let mut edits = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for (old, new) in replacements {
            let mut from = 0;
            while let Some(i) = line[from..].find(old.as_str()) {
                let start = from + i;
                let end = start + old.len();
                from = end;
                let before = line[..start].chars().next_back();
                let after = line[end..].chars().next();
                if before.is_some_and(is_ident) || after.is_some_and(is_ident) {
                    continue;
                }
                if taken.iter().any(|&(a, b)| start < b && a < end) {
                    continue;
                }
                if code && !in_comment_or_string(line, start, hash) {
                    continue;
                }
                taken.push((start, end));
                let line_no = n as u32;
                edits.push(TextEdit {
                    range: Range::new(
                        Pos::new(line_no, utf16_col(line, start)),
                        Pos::new(line_no, utf16_col(line, end)),
                    ),
                    new_text: new.clone(),
                });
            }
        }
    }
    edits.sort_by_key(|e| (e.range.start.line, e.range.start.col));
    edits
}

/// Searches the project (honouring `excludes` and .gitignore) for `replacements`
/// in comments, strings and non-code files. `cancelled` is polled per file.
pub fn find_text_occurrences(
    root: &Path,
    excludes: &[String],
    replacements: &[(String, String)],
    cancelled: &(dyn Fn() -> bool + Sync),
) -> WorkspaceEdit {
    if replacements.is_empty() {
        return WorkspaceEdit::default();
    }
    let found: Mutex<Vec<(PathBuf, Vec<TextEdit>)>> = Mutex::new(Vec::new());
    let count = std::sync::atomic::AtomicUsize::new(0);
    ide_vfs::walk_files(root, excludes, |path| {
        if cancelled() || count.load(std::sync::atomic::Ordering::Relaxed) >= MAX_OCCURRENCES {
            return;
        }
        if std::fs::metadata(path).map_or(true, |m| m.len() > MAX_FILE) {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else { return };
        let Ok(text) = String::from_utf8(bytes) else { return };
        if !replacements.iter().any(|(old, _)| text.contains(old.as_str())) {
            return;
        }
        let name = path.to_string_lossy();
        let edits = occurrences_in(&text, ext(&name), replacements);
        if !edits.is_empty() {
            count.fetch_add(edits.len(), std::sync::atomic::Ordering::Relaxed);
            found.lock().push((path.to_path_buf(), edits));
        }
    });
    let mut files = found.into_inner();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    WorkspaceEdit {
        files: files
            .into_iter()
            .map(|(path, edits)| FileEdit::Edit { path: path.into(), edits, version: None })
            .collect(),
        ..Default::default()
    }
}

