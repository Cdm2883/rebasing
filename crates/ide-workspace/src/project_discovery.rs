//! Bounded discovery of independent projects selected through the workspace folder picker.

use ide_core::{CancellationToken, IdeError, IdeResult, IpcPath};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 20_000;
const SKIP_DIRS: &[&str] = &["node_modules", "target", "build", "dist", "vendor", ".venv", ".git"];

#[derive(Debug, Serialize, Deserialize, specta::Type)]
pub struct DiscoveredProject {
    pub path: IpcPath,
    pub root: IpcPath,
    pub relative_path: String,
}

#[derive(Debug, Default, Serialize, Deserialize, specta::Type)]
pub struct ProjectDiscovery {
    /// Selected projects and folders with no discovered projects retain the direct-add behaviour.
    pub direct: Vec<IpcPath>,
    pub projects: Vec<DiscoveredProject>,
    pub truncated: bool,
}

fn check_cancel(cancel: &CancellationToken) -> IdeResult<()> {
    if cancel.is_cancelled() { Err(IdeError::cancelled()) } else { Ok(()) }
}

fn is_project(dir: &Path, cancel: &CancellationToken) -> IdeResult<bool> {
    for marker in crate::roots::BUILD_FILES.iter().chain([".git", ".idea", "CMakeLists.txt"].iter()) {
        check_cancel(cancel)?;
        if std::fs::symlink_metadata(dir.join(marker))
            .is_ok_and(|m| m.is_file() || matches!(*marker, ".git" | ".idea") && m.is_dir())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Does not follow symlinks or descend into a project. The entry budget spans all selected folders.
pub fn discover(folders: Vec<PathBuf>, cancel: &CancellationToken) -> IdeResult<ProjectDiscovery> {
    discover_with_limit(folders, cancel, MAX_ENTRIES)
}

fn discover_with_limit(
    folders: Vec<PathBuf>,
    cancel: &CancellationToken,
    mut remaining: usize,
) -> IdeResult<ProjectDiscovery> {
    let mut result = ProjectDiscovery::default();
    let mut seen_roots = HashSet::new();
    let mut seen_projects = HashSet::new();
    for root in folders {
        check_cancel(cancel)?;
        if !seen_roots.insert(root.clone()) {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&root)?;
        // A link explicitly selected by the picker may still be added, but never traversed.
        if metadata.is_symlink() || is_project(&root, cancel)? {
            result.direct.push(root.into());
            continue;
        }
        if !metadata.is_dir() {
            return Err(IdeError::invalid("Choose a project folder"));
        }
        let mut found = false;
        let mut queue = VecDeque::from([(root.clone(), 0)]);
        while let Some((dir, depth)) = queue.pop_front() {
            check_cancel(cancel)?;
            if depth > 0 && is_project(&dir, cancel)? {
                found = true;
                if seen_projects.insert(dir.clone()) {
                    result.projects.push(DiscoveredProject {
                        relative_path: ide_core::ipc_path::to_ipc(dir.strip_prefix(&root).unwrap()),
                        path: dir.into(),
                        root: root.clone().into(),
                    });
                }
                continue;
            }
            if depth == MAX_DEPTH {
                continue;
            }
            if remaining == 0 {
                result.truncated = true;
                continue;
            }
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) if depth == 0 => return Err(error.into()),
                Err(_) => continue,
            };
            let mut children = Vec::new();
            for entry in entries {
                check_cancel(cancel)?;
                if remaining == 0 {
                    result.truncated = true;
                    break;
                }
                remaining -= 1;
                let Ok(entry) = entry else { continue };
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                if entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && crate::roots::virtual_env_marker(&entry.path()).is_none()
                {
                    children.push(entry.path());
                }
            }
            children.sort();
            queue.extend(children.into_iter().map(|path| (path, depth + 1)));
        }
        if !found {
            result.direct.push(root.into());
        }
    }
    check_cancel(cancel)?;
    Ok(result)
}

