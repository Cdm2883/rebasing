//! Shared filesystem rules for discovering builds and resolving their owners.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

pub const SEARCH_DEPTH: usize = 3;

/// Folders that hold dependencies or build output rather than the project's own builds: hidden
/// folders (`.build`, `.git`), package checkouts (`node_modules`, `SourcePackages`, `Pods`,
/// `Carthage`) and build products (`target`, `build`, `DerivedData`, …).
pub fn is_skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules"
                | "target"
                | "build"
                | "dist"
                | "vendor"
                | "out"
                | "bin"
                | "obj"
                | "venv"
                | "SourcePackages"
                | "Pods"
                | "Carthage"
                | "DerivedData"
        )
}

pub fn children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                return false;
            }
            !is_skipped_dir(&entry.file_name().to_string_lossy())
        })
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

pub fn discover(root: &Path, markers: &[&str]) -> Vec<PathBuf> {
    discover_matching(root, SEARCH_DEPTH, true, |dir| markers.iter().any(|marker| dir.join(marker).is_file()))
}

pub fn discover_skipping(root: &Path, markers: &[&str], skip_dir: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    discover_matching_skipping(root, SEARCH_DEPTH, true, &crate::CancellationToken::new(), skip_dir, |dir| {
        markers.iter().any(|marker| dir.join(marker).is_file())
    })
}

/// Whether `dir` is a linked Git worktree: its `.git` is a file pointing at a gitdir with a
/// `commondir` (or, when that gitdir is unavailable, at `…/worktrees/<name>`). Java build
/// discovery treats it as a copy of the project. Submodules (`…/modules/<name>`) and regular
/// repositories (a `.git` directory) remain discoverable.
pub fn is_linked_worktree(dir: &Path) -> bool {
    let git = dir.join(".git");
    if !git.is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&git) else { return false };
    let Some(gitdir) = text.lines().find_map(|line| line.strip_prefix("gitdir:")).map(str::trim) else {
        return false;
    };
    let gitdir = dir.join(gitdir);
    if gitdir.is_dir() {
        return gitdir.join("commondir").is_file();
    }
    gitdir.parent().and_then(Path::file_name).is_some_and(|name| name == "worktrees")
}

/// The common `.git` directory of the repository a linked worktree in `dir` belongs to.
/// `None` when the gitdir target is unavailable, so the owning repository cannot be told.
fn worktree_common_dir(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join(".git")).ok()?;
    let raw = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    if raw.is_empty() {
        return None;
    }
    let target = Path::new(raw);
    let gitdir = if target.is_absolute() { target.to_path_buf() } else { dir.join(target) };
    if !gitdir.is_dir() {
        return None;
    }
    let common_raw = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common_raw = common_raw.trim();
    if common_raw.is_empty() {
        return None;
    }
    let common = Path::new(common_raw);
    Some(if common.is_absolute() { common.to_path_buf() } else { gitdir.join(common) })
}

/// Whether `dir`, a linked worktree below the opened `root`, belongs to a repository that
/// itself lives inside `root` (placed inside that repository or in a container subfolder).
/// Such worktrees are copies of an in-tree checkout and are pruned from discovery. Worktrees
/// whose main checkout lies outside `root` are independent projects: a folder collecting
/// sibling worktrees of different repositories stays fully discoverable (#11173).
fn is_nested_worktree(root: &Path, dir: &Path) -> bool {
    let Some(common) = worktree_common_dir(dir) else { return true };
    let canon_root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_common = dunce::canonicalize(&common).unwrap_or(common);
    let Some(main_repo) = canon_common.parent() else { return true };
    if !main_repo.starts_with(&canon_root) {
        return false;
    }
    let canon_dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if canon_dir.starts_with(main_repo) {
        return true;
    }
    let Ok(rel) = dir.strip_prefix(root) else { return true };
    rel.components().count() > 1
}

/// The opened folder may itself be a worktree. Only prune nested checkouts: linked worktrees
/// of a repository that itself lives inside the opened folder, not top-level sibling
/// worktrees whose main checkout lies elsewhere (#11173).
pub fn discover_jvm(root: &Path, markers: &[&str], skip_dir: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    discover_skipping(root, markers, |dir| skip_dir(dir) || is_linked_worktree(dir) && is_nested_worktree(root, dir))
}

pub fn discover_matching(
    root: &Path,
    max_depth: usize,
    stop_at_match: bool,
    marked: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    discover_matching_cancellable(root, max_depth, stop_at_match, &crate::CancellationToken::new(), marked)
}

pub fn discover_matching_cancellable(
    root: &Path,
    max_depth: usize,
    stop_at_match: bool,
    cancel: &crate::CancellationToken,
    marked: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    discover_matching_skipping(root, max_depth, stop_at_match, cancel, |_| false, marked)
}

pub fn discover_matching_skipping(
    root: &Path,
    max_depth: usize,
    stop_at_match: bool,
    cancel: &crate::CancellationToken,
    skip_dir: impl Fn(&Path) -> bool,
    marked: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        if cancel.is_cancelled() {
            break;
        }
        if marked(&dir) {
            found.push(dir.clone());
            if stop_at_match {
                continue;
            }
        }
        // A source folder may itself be a build root (e.g. src/pom.xml), but
        // source trees without their own build marker are never searched.
        let source = dir.join("src");
        if source.is_dir() && !source.is_symlink() && !skip_dir(&source) && marked(&source) {
            found.push(source);
        }
        if depth < max_depth {
            pending.extend(
                children(&dir)
                    .into_iter()
                    .rev()
                    .filter(|child| !child.ends_with("src") && !skip_dir(child))
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Expands workspace member patterns one level deep: `dir`, `dir/*`, `dir/**`.
pub fn expand_members(root: &Path, patterns: &[String], marker: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for pattern in patterns {
        let pattern = pattern.trim().trim_start_matches("./").trim_end_matches('/');
        if pattern.is_empty() || pattern.starts_with('!') {
            continue;
        }
        let base = pattern.strip_suffix("/**").or_else(|| pattern.strip_suffix("/*"));
        match base {
            Some(base) if !base.contains('*') => {
                dirs.extend(children(&root.join(base)).into_iter().filter(|d| d.join(marker).is_file()))
            }
            None if !pattern.contains('*') => {
                let dir = root.join(pattern);
                if dir.join(marker).is_file() {
                    dirs.push(dir);
                }
            }
            _ => {}
        }
    }
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

pub fn node_workspace_members(root: &Path) -> Vec<PathBuf> {
    let package = std::fs::read(root.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .unwrap_or_default();
    expand_members(root, &node_workspace_patterns(root, &package), "package.json")
}

fn node_workspace_patterns(root: &Path, pkg: &serde_json::Value) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    let ws = pkg.get("workspaces");
    let list = ws
        .and_then(serde_json::Value::as_array)
        .or_else(|| ws.and_then(|w| w.get("packages")).and_then(serde_json::Value::as_array));
    if let Some(list) = list {
        patterns.extend(list.iter().filter_map(serde_json::Value::as_str).map(str::to_owned));
    }
    if let Ok(yaml) = std::fs::read_to_string(root.join("pnpm-workspace.yaml")) {
        let mut in_packages = false;
        for line in yaml.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if !line.starts_with([' ', '\t', '-']) {
                in_packages = trimmed.starts_with("packages:");
                continue;
            }
            if in_packages && let Some(item) = trimmed.strip_prefix('-') {
                let item = item.split(" #").next().unwrap_or_default().trim().trim_matches(['"', '\'']);
                patterns.push(item.to_owned());
            }
        }
    }
    patterns
}

/// The closest package manager declaration or lockfile, shared by build and run.
pub fn package_manager(root: &Path) -> &'static str {
    for dir in root.ancestors() {
        let package = std::fs::read(dir.join("package.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if let Some(pm) = package.as_ref().and_then(|p| p.get("packageManager")).and_then(|p| p.as_str()) {
            match pm.split('@').next().unwrap_or_default() {
                "pnpm" => return "pnpm",
                "yarn" => return "yarn",
                "bun" => return "bun",
                "npm" => return "npm",
                _ => {}
            }
        }
        for (marker, pm) in [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
            ("package-lock.json", "npm"),
        ] {
            if dir.join(marker).is_file() {
                return pm;
            }
        }
    }
    "npm"
}

pub fn resolve(root: &Path, path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in root.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => {
                out.pop();
            }
            component => out.push(component),
        }
    }
    out
}

pub fn relative(root: &Path, path: &Path) -> PathBuf {
    let path = resolve(root, path);
    path.strip_prefix(resolve(root, Path::new(""))).unwrap_or(&path).to_path_buf()
}

