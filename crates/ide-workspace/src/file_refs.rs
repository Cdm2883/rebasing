//! File references in text (`href="css/a.css"`, `url(../img/x.png)`,
//! `open("data/x.csv")`), resolved like IDEA's file references: relative to the
//! referencing file, `/`-rooted paths against the project root and its resource
//! roots (`public/`, `src/main/resources`), which web servers serve at `/`.

use std::path::{Component, Path, PathBuf};

/// Whether `value` names a local file at all (not a URL, an anchor, a data URI
/// or a template expression), so an unresolved one is worth reporting.
pub fn is_file_reference(value: &str) -> bool {
    let v = value.trim();
    !(v.is_empty()
        || v.starts_with('#')
        || v.starts_with("//")
        || v.starts_with('~')
        || has_scheme(v)
        || ["{{", "${", "<%", "{%", "<?", "@{"].iter().any(|t| v.contains(t)))
}

/// `http:`, `mailto:`, `data:`, `javascript:`… (a Windows drive `C:` is a path).
fn has_scheme(v: &str) -> bool {
    match v.find(':') {
        Some(i) if i > 1 => v[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)),
        _ => false,
    }
}

/// The path part: no `?query` / `#fragment`, percent-decoded.
pub fn path_part(value: &str) -> String {
    let bare = value.trim().split(['?', '#']).next().unwrap_or_default();
    percent_decode(bare)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// Removes `.` and resolves `..` lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Directories a reference's path is looked up in, most likely first.
pub fn base_dirs(path: &str, from: &Path, root: Option<&Path>, resource_roots: &[PathBuf]) -> Vec<PathBuf> {
    // A file outside the project is not served from its roots.
    let root = root.filter(|r| from.starts_with(r));
    let mut dirs: Vec<PathBuf> = Vec::new();
    if path.starts_with('/') {
        dirs.extend(root.map(Path::to_path_buf));
        if root.is_some() {
            dirs.extend(resource_roots.iter().cloned());
        }
        dirs.push(PathBuf::from("/"));
    } else {
        dirs.extend(from.parent().map(Path::to_path_buf));
        // `img/a.png` from a page served at the root; never for `./` or `../`.
        if !path.starts_with('.') {
            dirs.extend(root.map(Path::to_path_buf));
        }
    }
    let mut seen = Vec::new();
    dirs.retain(|d| {
        let fresh = !seen.contains(d);
        seen.push(d.clone());
        fresh
    });
    dirs
}

/// Whether a path written in `from` may be looked up: joining a share's path replaces the
/// directory it is joined to, and looking it up signs in to that share's server.
fn reachable(path: &Path, from: &Path) -> bool {
    ide_vfs::content_path_allowed(path, &[from])
}

/// Paths `value` may point at, most likely first.
pub fn candidates(value: &str, from: &Path, root: Option<&Path>, resource_roots: &[PathBuf]) -> Vec<PathBuf> {
    let path = path_part(value);
    let rel = path.trim_start_matches('/');
    base_dirs(&path, from, root, resource_roots)
        .iter()
        .map(|d| normalize(&d.join(rel)))
        .filter(|p| reachable(p, from))
        .collect()
}

/// The existing file or directory `value` names, if any.
pub fn resolve(value: &str, from: &Path, root: Option<&Path>, resource_roots: &[PathBuf]) -> Option<PathBuf> {
    if !is_file_reference(value) || path_part(value).is_empty() {
        return None;
    }
    candidates(value, from, root, resource_roots).into_iter().find(|p| p.exists())
}

/// The existing file `value` names when `base` serves it at `/` (a web content folder):
/// `/jsp/a.jsp` is `base/jsp/a.jsp`, whatever the project root holds.
pub fn resolve_served(value: &str, base: &Path, from: &Path) -> Option<PathBuf> {
    if !is_file_reference(value) {
        return None;
    }
    let rel = path_part(value);
    let rel = rel.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let path = normalize(&base.join(rel));
    (reachable(&path, from) && path.exists()).then_some(path)
}

/// An entry offered when completing a path.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PathCompletion {
    pub name: String,
    pub dir: bool,
}

/// Entries of the directories `prefix` (the path typed so far) continues in:
/// the part before its last `/`, looked up like a reference. Dot files only
/// when the last segment starts with `.`.
pub fn complete(prefix: &str, from: &Path, root: Option<&Path>, resource_roots: &[PathBuf]) -> Vec<PathCompletion> {
    let prefix = percent_decode(prefix);
    let (dir_part, last) = prefix.rsplit_once('/').map_or(("", prefix.as_str()), |(d, l)| (d, l));
    let dir_value =
        if prefix.starts_with('/') { format!("/{}", dir_part.trim_start_matches('/')) } else { dir_part.to_owned() };
    let show_hidden = last.starts_with('.');
    let rel = dir_value.trim_start_matches('/');
    let mut out: Vec<PathCompletion> = Vec::new();
    for base in base_dirs(&dir_value, from, root, resource_roots) {
        // The file system root only as a last resort for `/` paths.
        if base == Path::new("/") && !out.is_empty() {
            continue;
        }
        let dir = normalize(&base.join(rel));
        if !reachable(&dir, from) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if (name.starts_with('.') && !show_hidden) || out.iter().any(|c| c.name == name) {
                continue;
            }
            let dir = e.file_type().is_ok_and(|t| t.is_dir()) || e.path().is_dir();
            out.push(PathCompletion { name, dir });
        }
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

