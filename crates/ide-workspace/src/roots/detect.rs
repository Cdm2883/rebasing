//! Root detection from build files, per module directory (multi-module Maven /
//! Gradle builds, Cargo workspaces and monorepos are found by a bounded walk).

use super::{RootKind, SourceFolder, gradle, maven};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Module directories deeper than this below the project root are not looked at.
const MAX_DEPTH: usize = 6;
/// Upper bound on directories visited, so huge trees cost a few milliseconds at most.
const MAX_DIRS: usize = 4000;

const JVM_LANGS: &[&str] = &["java", "kotlin", "groovy", "scala"];
const GRADLE_FILES: &[&str] = &["build.gradle.kts", "build.gradle"];
/// Files that make a folder a Python project.
pub const PYTHON_FILES: &[&str] = &["pyproject.toml", "setup.py", "setup.cfg", "Pipfile", "requirements.txt"];
/// Never walked into while looking for modules (outputs, dependencies, VCS).
const SKIP_DIRS: &[&str] =
    &["node_modules", "target", "build", "dist", "out", "venv", "__pycache__", "vendor", "bower_components"];

/// Skipped folders that are never a virtual environment: not probed for its markers.
const NEVER_ENV_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".jj",
    ".idea",
    ".vscode",
    ".gradle",
    ".mvn",
    ".github",
    ".cache",
    ".next",
    ".nuxt",
    "node_modules",
    "target",
    "out",
    "__pycache__",
    "vendor",
    "bower_components",
];

/// A Python virtual environment (`python -m venv`, virtualenv, uv) or conda environment,
/// whatever it is named: its packages are dependencies, not modules of the project.
/// Returns the file that marks it.
pub(crate) fn virtual_env_marker(dir: &Path) -> Option<&'static str> {
    if dir.join("pyvenv.cfg").is_file() {
        Some("pyvenv.cfg")
    } else if dir.join("conda-meta").is_dir() {
        Some("conda-meta")
    } else {
        None
    }
}

/// Resolves the `gitdir:` target of a `.git` file in `dir`, if present.
fn gitfile_gitdir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if !meta.is_file() || meta.len() > 8192 {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let raw = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let target = Path::new(raw);
    Some(if target.is_absolute() { target.to_path_buf() } else { dir.join(target) })
}

/// The common `.git` directory of a Git checkout rooted at `dir`, if any.
fn common_git_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let gitdir = gitfile_gitdir(dir)?;
    if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
        let raw = common.trim();
        if !raw.is_empty() {
            let p = Path::new(raw);
            return Some(if p.is_absolute() { p.to_path_buf() } else { gitdir.join(p) });
        }
    }
    gitdir.is_dir().then_some(gitdir)
}

/// Records linked Git worktrees registered in `common_dir` that lie strictly below `canon_root`.
/// When `nested_repo` is `Some`, only excludes worktrees placed inside that repository or inside
/// a container subfolder (depth >= 2), preserving top-level sibling worktrees at depth 1.
fn linked_worktrees_from_common(
    canon_root: &Path,
    common_dir: &Path,
    nested_repo: Option<&Path>,
    out: &mut Vec<SourceFolder>,
) {
    let canon_common = dunce::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(canon_common.join("worktrees")) else { return };
    for entry in entries.flatten() {
        let wt_meta = entry.path();
        if !wt_meta.is_dir() || !wt_meta.join("commondir").is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(wt_meta.join("gitdir")) else { continue };
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let target = Path::new(raw);
        let wt_gitfile = if target.is_absolute() { target.to_path_buf() } else { wt_meta.join(target) };
        let Some(wt_dir) = wt_gitfile.parent() else { continue };
        let Ok(canon_wt) = dunce::canonicalize(wt_dir) else { continue };
        if !canon_wt.is_dir() || canon_wt == canon_root || !canon_wt.starts_with(canon_root) {
            continue;
        }
        let Ok(rel) = canon_wt.strip_prefix(canon_root) else { continue };
        let rel = super::normalize(&rel.to_string_lossy());
        if let Some(repo) = nested_repo
            && !canon_wt.starts_with(repo)
            && !rel.contains('/')
        {
            continue;
        }
        if !rel.is_empty() && !out.iter().any(|r| r.path == rel) {
            let from = join(&rel, ".git");
            out.push(SourceFolder { path: rel, kind: RootKind::Excluded, detected_from: Some(from) });
        }
    }
}

/// Whether `dir` (strictly below `canon_root`) is a linked Git worktree of a nested repository
/// whose main checkout also lives inside `canon_root`, placed inside that repo or inside a
/// container subfolder (depth >= 2) rather than as a top-level sibling.
fn is_nested_linked_worktree(canon_root: &Path, dir: &Path, rel: &str) -> bool {
    let Some(gitdir) = gitfile_gitdir(dir) else { return false };
    if !gitdir.join("commondir").is_file() {
        return false;
    }
    let Some(common) = common_git_dir(dir) else { return false };
    let canon_common = dunce::canonicalize(&common).unwrap_or(common);
    let Some(main_repo) = canon_common.parent() else { return false };
    if !main_repo.starts_with(canon_root) {
        return false;
    }
    let canon_dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    canon_dir.starts_with(main_repo) || rel.contains('/')
}

/// Build files whose changes can change the detected roots.
pub(crate) const BUILD_FILES: &[&str] = &[
    "pom.xml",
    ".classpath",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "Cargo.toml",
    "go.mod",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "requirements.txt",
    "package.json",
    "composer.json",
];

/// Folder names that are (or contain) conventional roots.
const ROOT_NAMES: &[&str] = &[
    "src",
    "main",
    "test",
    "tests",
    "__tests__",
    "java",
    "kotlin",
    "groovy",
    "scala",
    "resources",
    "benches",
    "examples",
    "target",
    "build",
    "node_modules",
    "dist",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
];

/// Whether a created / changed / removed project-relative path can change the detected roots.
pub fn affects_roots(rel: &Path) -> bool {
    let mut names = rel.iter().rev().filter_map(|c| c.to_str());
    let Some(name) = names.next() else { return false };
    BUILD_FILES.contains(&name)
        || ROOT_NAMES.contains(&name)
        || matches!(name, "pyvenv.cfg" | "conda-meta")
        // A Gradle source set (`src/integrationTest`) created or removed as a whole. Its name has
        // no extension, unlike the source files saved directly in `src` (`src/lib.rs`, `src/index.ts`).
        || (names.next() == Some("src") && !name.contains('.'))
}

/// Detects roots below `root`; paths in the result are unique and sorted.
pub fn detect(root: &Path) -> Vec<SourceFolder> {
    let mut out: Vec<SourceFolder> = Vec::new();
    let canon_root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // Linked worktrees of the repository holding `root` that are placed below `root`
    // are copies of the same repository and excluded from indexing and search.
    if let Some(enclosing) = canon_root.ancestors().find(|a| a.join(".git").exists())
        && let Some(common) = common_git_dir(enclosing)
    {
        linked_worktrees_from_common(&canon_root, &common, None, &mut out);
    }
    let mut queue: VecDeque<(String, usize)> = VecDeque::from([(String::new(), 0)]);
    let mut visited = 0;
    while let Some((rel, depth)) = queue.pop_front() {
        visited += 1;
        if visited > MAX_DIRS {
            tracing::debug!("root detection stopped after {MAX_DIRS} directories");
            break;
        }
        let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(&rel) };
        if !rel.is_empty() && out.iter().any(|r| r.path == rel && r.kind == RootKind::Excluded) {
            continue;
        }
        if !rel.is_empty() {
            if is_nested_linked_worktree(&canon_root, &dir, &rel) {
                let from = join(&rel, ".git");
                out.push(SourceFolder { path: rel, kind: RootKind::Excluded, detected_from: Some(from) });
                continue;
            }
            let dot_git = dir.join(".git");
            if dot_git.is_dir() {
                let canon_repo = dunce::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
                linked_worktrees_from_common(&canon_root, &dot_git, Some(&canon_repo), &mut out);
            }
        }
        // The listing alone decides which markers to probe: on a network share every
        // probe is a round trip, and most folders have none of them.
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<String> = Vec::new();
        let mut dirs: Vec<String> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(name.clone()),
                Ok(t) if t.is_file() => files.push(name.clone()),
                _ => {}
            }
            names.push(name);
        }
        let named = |n: &str| names.iter().any(|x| x == n);
        // A virtual environment is excluded, not searched (its packages ship build files).
        if !rel.is_empty()
            && (named("pyvenv.cfg") || named("conda-meta"))
            && let Some(marker) = virtual_env_marker(&dir)
        {
            if !out.iter().any(|r| r.path == rel) {
                let from = join(&rel, marker);
                out.push(SourceFolder { path: rel, kind: RootKind::Excluded, detected_from: Some(from) });
            }
            continue;
        }
        dirs.sort();
        let before = out.len();
        module_roots(root, &rel, &files, &mut out);
        if depth >= MAX_DEPTH {
            continue;
        }
        let found: Vec<String> = out[before..].iter().map(|r| r.path.clone()).collect();
        for name in dirs {
            let child = join(&rel, &name);
            // Roots are not searched for nested modules (`src/main/java` can be huge).
            if found.iter().any(|f| *f == child || f.is_empty() && name == "src") {
                continue;
            }
            // Skipping discovery is not an exclusion: marked hidden/conventional
            // environments (`.venv`, `venv`) still need an explicit root for index and
            // watcher filtering. Folders searched below are checked once listed.
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                if !NEVER_ENV_DIRS.contains(&name.as_str())
                    && let Some(marker) = virtual_env_marker(&root.join(&child))
                    && !out.iter().any(|r| r.path == child)
                {
                    let from = join(&child, marker);
                    out.push(SourceFolder { path: child, kind: RootKind::Excluded, detected_from: Some(from) });
                }
                continue;
            }
            queue.push_back((child, depth + 1));
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_owned() } else { format!("{rel}/{name}") }
}

/// Roots of the module in `rel` (whose plain files are `files`), appended to `out`.
fn module_roots(root: &Path, rel: &str, files: &[String], out: &mut Vec<SourceFolder>) {
    let has = |f: &str| files.iter().any(|x| x == f);
    let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut add = |sub: &str, kind: RootKind, from: &str| {
        let path = if sub.is_empty() { rel.to_owned() } else { join(rel, sub) };
        if out.iter().any(|r| r.path == path) || !root.join(&path).is_dir() {
            return;
        }
        out.push(SourceFolder { path, kind, detected_from: Some(join(rel, from)) });
    };

    if has("pom.xml") {
        for lang in JVM_LANGS {
            add(&format!("src/main/{lang}"), RootKind::Source, "pom.xml");
            add(&format!("src/test/{lang}"), RootKind::Test, "pom.xml");
        }
        add("src/main/resources", RootKind::Resources, "pom.xml");
        add("src/test/resources", RootKind::TestResources, "pom.xml");
        if let Ok(text) = std::fs::read_to_string(dir.join("pom.xml")) {
            for (sub, kind) in maven::extra_roots(&text) {
                add(&sub, kind, "pom.xml");
            }
        }
        add("target", RootKind::Excluded, "pom.xml");
    }

    if let Some(file) = GRADLE_FILES.iter().find(|f| has(f)) {
        for (set, sub) in source_sets(&dir) {
            let test = gradle::is_test_set(&set);
            let kind = |lang: &str| match (lang == "resources", test) {
                (true, true) => RootKind::TestResources,
                (true, false) => RootKind::Resources,
                (false, true) => RootKind::Test,
                (false, false) => RootKind::Source,
            };
            add(&format!("src/{set}/{sub}"), kind(&sub), file);
        }
        if let Ok(text) = std::fs::read_to_string(dir.join(file)) {
            for (sub, kind) in gradle::extra_roots(&text) {
                add(&sub, kind, file);
            }
        }
        add("build", RootKind::Excluded, file);
        add(".gradle", RootKind::Excluded, file);
    }

    if has("Cargo.toml") {
        add("src", RootKind::Source, "Cargo.toml");
        add("examples", RootKind::Source, "Cargo.toml");
        add("tests", RootKind::Test, "Cargo.toml");
        add("benches", RootKind::Test, "Cargo.toml");
        add("target", RootKind::Excluded, "Cargo.toml");
    }

    if has("go.mod") {
        add("", RootKind::Source, "go.mod");
    }

    if let Some(file) = PYTHON_FILES.iter().find(|f| has(f)) {
        // `src` layout, else the flat layout's module directory itself.
        if dir.join("src").is_dir() {
            add("src", RootKind::Source, file);
        } else {
            add("", RootKind::Source, file);
        }
        add("tests", RootKind::Test, file);
        add("test", RootKind::Test, file);
        for ex in [".venv", "venv", "__pycache__"] {
            add(ex, RootKind::Excluded, file);
        }
    }

    // An Eclipse project without Maven or Gradle: its `.classpath` is the source model.
    if has(".classpath")
        && !has("pom.xml")
        && !GRADLE_FILES.iter().any(|f| has(f))
        && let Some(cp) = super::eclipse::classpath(&dir)
    {
        for (sub, test) in &cp.sources {
            add(sub, if *test { RootKind::Test } else { RootKind::Source }, ".classpath");
        }
        if let Some(output) = &cp.output {
            add(output, RootKind::Excluded, ".classpath");
        }
    }

    // Before `package.json`: a Laravel app's `tests/` is the PHP test root.
    if has("composer.json")
        && let Ok(text) = std::fs::read_to_string(dir.join("composer.json"))
    {
        for (sub, kind) in composer_roots(&text) {
            add(&sub, kind, "composer.json");
        }
    }

    if has("package.json") {
        // A JVM build's `src` holds source sets, not JavaScript.
        if !has("pom.xml") && !GRADLE_FILES.iter().any(|f| has(f)) {
            add("src", RootKind::Source, "package.json");
            // Served at `/` by Vite, Next and Create React App: `href="/logo.svg"` resolves here.
            add("public", RootKind::Resources, "package.json");
            for t in ["test", "tests", "__tests__"] {
                add(t, RootKind::Test, "package.json");
            }
        }
        add("node_modules", RootKind::Excluded, "package.json");
    }
}

/// `autoload.psr-4` folders as Source roots and `autoload-dev.psr-4` ones as Test roots, relative to
/// the `composer.json` folder; paths that leave it or point into `vendor/` are left out.
fn composer_roots(text: &str) -> Vec<(String, RootKind)> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let mut out = Vec::new();
    for (section, kind) in [("autoload", RootKind::Source), ("autoload-dev", RootKind::Test)] {
        let Some(map) = json.get(section).and_then(|a| a.get("psr-4")).and_then(|m| m.as_object()) else { continue };
        for value in map.values() {
            let paths: Vec<&str> = match value {
                serde_json::Value::String(p) => vec![p.as_str()],
                serde_json::Value::Array(a) => a.iter().filter_map(|p| p.as_str()).collect(),
                _ => Vec::new(),
            };
            for path in paths {
                let parts: Vec<&str> = path.split(['/', '\\']).filter(|c| !c.is_empty() && *c != ".").collect();
                if path.starts_with(['/', '\\'])
                    || parts.iter().any(|c| *c == ".." || c.contains(':'))
                    || parts.first() == Some(&"vendor")
                {
                    continue;
                }
                let sub = parts.join("/");
                if !out.iter().any(|(p, _)| *p == sub) {
                    out.push((sub, kind));
                }
            }
        }
    }
    out
}

/// Gradle's conventional `src/<set>/<lang>` folders that exist: `(set, lang)`.
fn source_sets(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(sets) = std::fs::read_dir(dir.join("src")) else { return out };
    let mut sets: Vec<_> = sets.flatten().filter(|e| e.path().is_dir()).collect();
    sets.sort_by_key(|e| e.file_name());
    for set in sets {
        let set_name = set.file_name().to_string_lossy().into_owned();
        for sub in JVM_LANGS.iter().chain(&["resources"]) {
            if set.path().join(sub).is_dir() {
                out.push((set_name.clone(), (*sub).to_owned()));
            }
        }
    }
    out
}

