//! Explicit workspaces reference project folders without changing them.
//! Attaching folders writes only the primary project's `.openidea/` directory.
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILE: &str = ".openidea/workspace.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub version: u32,
    pub name: String,
    #[serde(serialize_with = "serialize_projects")]
    #[specta(type = Vec<String>)]
    pub projects: Vec<PathBuf>,
}

fn serialize_projects<S: serde::Serializer>(projects: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
    projects.iter().map(|path| ide_core::ipc_path::to_ipc(path)).collect::<Vec<_>>().serialize(serializer)
}

impl Workspace {
    pub fn is_container(&self, root: &Path) -> bool {
        self.projects.first().is_none_or(|p| p != root)
    }

    /// `name_of`: the name File › Rename Project… gave a member, else its folder name is shown.
    pub fn display_name(&self, root: &Path, primary: &str, name_of: impl Fn(&Path) -> Option<String>) -> String {
        if self.is_container(root) {
            return self.name.clone();
        }
        match self.projects.get(1) {
            Some(other) => format!(
                "{primary}, {}{}",
                name_of(other).unwrap_or_else(|| other.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                if self.projects.len() > 2 { "..." } else { "" }
            ),
            None => primary.to_owned(),
        }
    }

    pub fn load(root: &Path) -> IdeResult<Option<Self>> {
        let bytes = match std::fs::read(root.join(FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut workspace: Self =
            serde_json::from_slice(&bytes).map_err(|e| IdeError::invalid(format!("Invalid workspace: {e}")))?;
        if workspace.version != 1 {
            return Err(IdeError::invalid("Unsupported workspace version"));
        }
        workspace.name = valid_name(&workspace.name)?;
        workspace.projects = match normalize_projects(root, workspace.projects.clone()) {
            Ok(projects) => projects,
            // A file written elsewhere (an older release, another machine) must not make its
            // folder impossible to open: keep the projects that are valid together and leave
            // the file as it is until the workspace is saved again.
            Err(error) => {
                let mut kept = Vec::new();
                for project in workspace.projects {
                    let mut candidate = kept.clone();
                    candidate.push(project.clone());
                    match normalize_projects(root, candidate) {
                        Ok(projects) => kept = projects,
                        Err(e) => tracing::warn!("workspace {}: skipping {}: {e}", root.display(), project.display()),
                    }
                }
                tracing::warn!("workspace {}: {error}", root.display());
                kept
            }
        };
        Ok(Some(workspace))
    }

    pub fn save(root: &Path, name: &str, projects: Vec<PathBuf>, create: bool) -> IdeResult<Self> {
        Self::write(root, name, projects, create, false)
    }

    /// Creates private attachment metadata in an existing primary project.
    pub fn attach(root: &Path, name: &str, projects: Vec<PathBuf>) -> IdeResult<Self> {
        Self::write(root, name, projects, true, true)
    }

    fn write(root: &Path, name: &str, projects: Vec<PathBuf>, create: bool, attach: bool) -> IdeResult<Self> {
        let name = valid_name(name)?;
        let root = destination(root)?;
        let previous = Self::load(&root)?;
        if create && previous.is_some() {
            return Err(IdeError::invalid("This folder already contains a workspace"));
        }
        if !create && previous.is_none() {
            return Err(IdeError::invalid("This folder is not a workspace"));
        }
        let projects = normalize_projects(&root, projects)?;
        if !attach
            && previous.as_ref().is_none_or(|w| w.is_container(&root))
            && projects.iter().any(|p| root.starts_with(p))
        {
            return Err(IdeError::invalid("Store the workspace outside its linked project folders"));
        }
        if attach && projects.first() != Some(&root) {
            return Err(IdeError::invalid("The primary project must be the first attached folder"));
        }
        for path in &projects {
            if !path.is_dir() && !previous.as_ref().is_some_and(|w| w.projects.contains(path)) {
                return Err(IdeError::invalid(format!("Project folder does not exist: {}", path.display())));
            }
        }
        if previous.as_ref().is_some_and(|w| !w.is_container(&root)) && projects.first() != Some(&root) {
            return Err(IdeError::invalid("The primary project cannot be detached"));
        }
        std::fs::create_dir_all(&root)?;
        let workspace = Self { version: 1, name, projects };
        let bytes = serde_json::to_vec_pretty(&workspace).map_err(|e| IdeError::internal(e.to_string()))?;
        let file = root.join(FILE);
        std::fs::create_dir_all(file.parent().expect("workspace metadata directory"))?;
        if create {
            std::fs::OpenOptions::new().write(true).create_new(true).open(file)?.write_all(&bytes)?;
        } else {
            ide_vfs::write_atomic(&file, &bytes)?;
        }
        Ok(workspace)
    }
}

fn destination(path: &Path) -> IdeResult<PathBuf> {
    if !path.is_absolute() {
        return Err(IdeError::invalid("Choose an absolute workspace location"));
    }
    if path.exists() {
        return Ok(dunce::canonicalize(path)?);
    }
    let parent = path.parent().ok_or_else(|| IdeError::invalid("Invalid workspace location"))?;
    let name = path.file_name().ok_or_else(|| IdeError::invalid("Invalid workspace location"))?;
    Ok(destination(parent)?.join(name))
}

fn valid_name(name: &str) -> IdeResult<String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['\n', '\r']) {
        return Err(IdeError::invalid("Enter a workspace name"));
    }
    Ok(name.to_owned())
}

/// A workspace file can come with a cloned repository, and looking a folder up on a network
/// share signs in to that share's server: only local drives and the share `from` is on are
/// looked up.
fn reachable(path: &Path, from: &Path) -> IdeResult<()> {
    if ide_vfs::content_path_allowed(path, &[from]) {
        return Ok(());
    }
    Err(IdeError::invalid(format!(
        "Project folder is not on a local drive or the workspace's share: {}",
        path.display()
    )))
}

fn normalize_projects(root: &Path, projects: Vec<PathBuf>) -> IdeResult<Vec<PathBuf>> {
    let mut result = Vec::new();
    for path in projects {
        let path = if path.is_absolute() { path } else { root.join(path) };
        reachable(&path, root)?;
        let path = match dunce::canonicalize(&path) {
            Ok(path) if path.is_dir() => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => path,
            _ => return Err(IdeError::invalid(format!("Project folder does not exist: {}", path.display()))),
        };
        if path != root && path.join(FILE).exists() {
            let mut nested: Workspace = serde_json::from_slice(&std::fs::read(path.join(FILE))?)
                .map_err(|e| IdeError::invalid(format!("Invalid workspace: {e}")))?;
            let primary = nested.projects.first().map(|p| if p.is_absolute() { p.clone() } else { path.join(p) });
            if let Some(primary) = &primary {
                reachable(primary, &path)?;
            }
            if let Some(primary) = primary.and_then(|p| dunce::canonicalize(p).ok()) {
                nested.projects[0] = primary;
            }
            if nested.is_container(&path) {
                return Err(IdeError::invalid("Add project folders instead of nesting workspaces"));
            }
        }
        if !result.contains(&path) {
            result.push(path);
        }
    }
    if result.iter().enumerate().any(|(i, p)| (p == root && i != 0) || (p != root && root.starts_with(p))) {
        return Err(IdeError::invalid("Store the workspace outside its linked project folders"));
    }
    Ok(result)
}

