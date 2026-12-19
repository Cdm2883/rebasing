//! User-owned project execution decisions. Project settings never grant trust.
use crate::catalogue::TrustClass;
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};

#[derive(Clone, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrustDecisions {
    pub projects: Vec<PathBuf>,
    pub locations: Vec<PathBuf>,
    pub restricted: Vec<PathBuf>,
}

pub struct TrustStore {
    file: PathBuf,
    state: Mutex<IdeResult<TrustDecisions>>,
    /// Folders trusted for this process only, by the client that started it ([`TRUSTED_ROOT_ENV`]).
    inherited: Mutex<Vec<PathBuf>>,
}

/// Set by the desktop when it starts the server in a dev container of a folder the user trusts
/// there: the project folder in the container, trusted without asking again. Never persisted.
pub const TRUSTED_ROOT_ENV: &str = "OPENIDEA_TRUSTED_ROOT";

impl TrustStore {
    pub fn load(config: &Path, data: &Path) -> Self {
        let file = data.join("project-trust.json");
        let state = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| IdeError::invalid(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let projects = ide_workspace::RecentProjects::load(config)
                    .paths()
                    .into_iter()
                    .filter_map(|p| dunce::canonicalize(p).ok())
                    .collect();
                let migrated = TrustDecisions { projects, ..Default::default() };
                persist(&file, &migrated).map(|()| migrated)
            }
            Err(e) => Err(e.into()),
        };
        Self { file, state: Mutex::new(state), inherited: Mutex::default() }
    }

    pub fn decisions(&self) -> IdeResult<TrustDecisions> {
        self.state.lock().clone()
    }

    /// Re-reads persisted `project-trust.json` from disk so trust revocations made by another
    /// OpenIDEA process (e.g. desktop revoking trust while `--scheduler` or `--daemon` runs)
    /// take effect immediately before scheduled execution.
    pub fn reload(&self) -> IdeResult<()> {
        let loaded = match std::fs::read(&self.file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| IdeError::invalid(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TrustDecisions::default()),
            Err(e) => Err(e.into()),
        };
        let mut state = self.state.lock();
        let res = loaded.as_ref().map(|_| ()).map_err(Clone::clone);
        *state = loaded;
        res
    }

    pub fn trusted(&self, path: &Path) -> IdeResult<bool> {
        let root = project_folder(path)?;
        let decisions = self.decisions()?;
        Ok(!decisions.restricted.contains(&root)
            && (decisions.projects.contains(&root)
                || decisions.locations.iter().any(|p| root.starts_with(p))
                || self.inherited.lock().contains(&root)))
    }

    pub fn window_trusted(&self, root: &Path) -> IdeResult<bool> {
        if !self.trusted(root)? {
            return Ok(false);
        }
        if let Some(workspace) = ide_workspace::workspace::Workspace::load(root)?
            && !workspace.is_container(root)
        {
            for member in workspace.projects.iter().filter(|p| *p != root && p.exists()) {
                if !self.trusted(member)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Trusts `path` for this process without recording a decision (see [`TRUSTED_ROOT_ENV`]).
    pub fn inherit(&self, path: &Path) -> IdeResult<()> {
        let root = dunce::canonicalize(path)?;
        let mut inherited = self.inherited.lock();
        if !inherited.contains(&root) {
            inherited.push(root);
        }
        Ok(())
    }

    pub fn decide(&self, path: &Path, trusted: bool, folder: bool) -> IdeResult<()> {
        let root = match dunce::canonicalize(path) {
            Ok(root) => root,
            Err(_) if !trusted && path.is_absolute() => path.to_path_buf(),
            Err(error) => return Err(error.into()),
        };
        let mut state = self.state.lock();
        let mut next = state.clone()?;
        next.projects.retain(|p| p != &root);
        next.restricted.retain(|p| p != &root);
        if trusted {
            next.projects.push(root.clone());
            if folder && let Some(parent) = root.parent() {
                let parent = parent.to_path_buf();
                if !next.locations.contains(&parent) {
                    next.locations.push(parent);
                }
            }
        } else {
            next.restricted.push(root);
        }
        persist(&self.file, &next)?;
        *state = Ok(next);
        Ok(())
    }

    pub fn add_location(&self, path: &Path) -> IdeResult<()> {
        let root = dunce::canonicalize(path)?;
        if !root.is_dir() {
            return Err(IdeError::invalid("trusted location must be an existing directory"));
        }
        let mut state = self.state.lock();
        let mut next = state.clone()?;
        if !next.locations.contains(&root) {
            next.locations.push(root);
            persist(&self.file, &next)?;
            *state = Ok(next);
        }
        Ok(())
    }

    pub fn remove_location(&self, path: &Path) -> IdeResult<()> {
        let mut state = self.state.lock();
        let mut next = state.clone()?;
        next.locations.retain(|p| p != path);
        persist(&self.file, &next)?;
        *state = Ok(next);
        Ok(())
    }
}

/// `path` without symlinks. The error for a missing folder names it.
fn project_folder(path: &Path) -> IdeResult<PathBuf> {
    dunce::canonicalize(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            IdeError::not_found(format!("Project folder does not exist: {}", path.display()))
        }
        _ => e.into(),
    })
}

fn persist<T: Serialize>(file: &Path, state: &T) -> IdeResult<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| IdeError::internal(e.to_string()))?;
    ide_vfs::write_atomic(file, &bytes)?;
    Ok(())
}

impl crate::Host {
    pub async fn set_project_trust(&self, path: &Path, trusted: bool, folder: bool) -> IdeResult<()> {
        self.trust.decide(path, trusted, folder)?;
        self.refresh_project_trust().await
    }

    pub async fn refresh_project_trust(&self) -> IdeResult<()> {
        for project in self.projects().into_iter().filter(|p| !p.light) {
            let trusted = self.trust.window_trusted(&project.root).unwrap_or(false);
            let roots = project.content_roots();
            let previous = project.trusted.swap(trusted, std::sync::atomic::Ordering::AcqRel);
            if let Ok(Some(workspace)) = ide_workspace::workspace::Workspace::load(&project.root) {
                let mut known = project.member_trust.write();
                let current_members: std::collections::BTreeSet<PathBuf> =
                    workspace.projects.into_iter().filter(|m| m != &project.root).collect();
                known.retain(|k, _| current_members.contains(k));
                for member in current_members {
                    let member_trusted = self.trust.trusted(&member).unwrap_or(false);
                    if known.insert(member.clone(), member_trusted) != Some(member_trusted) {
                        project.sink.emit(ide_core::IdeEvent::ProjectTrustChanged {
                            root: member.into(),
                            trusted: member_trusted,
                        });
                    }
                }
            }
            if previous == trusted {
                continue;
            }
            if project.content_roots() != roots {
                project.refresh_index_scope();
                let p = project.clone();
                tokio::task::spawn_blocking(move || p.refresh_repositories());
                project.sink.emit(ide_core::IdeEvent::ProjectRootsChanged { root: project.root.clone().into() });
            } else if !project.vcs_providers.is_empty() {
                let p = project.clone();
                tokio::task::spawn_blocking(move || p.refresh_backends());
            }
            let repos = project.repos();
            if let Some(watch) = &project.git_metadata {
                watch.set_repos(repos.all(), &project.root);
            }
            for repo in repos.all() {
                project.sink.emit(ide_core::IdeEvent::MailmapChanged { root: repo.root().to_path_buf().into() });
            }
            if trusted {
                self.environment.direnv_opened(&project.root, &project.sink);
                let p = project.clone();
                self.runtime.spawn_blocking(move || crate::github_auth::apply_to_project(&p));
            } else {
                self.environment.direnv_closed(&project.root);
                crate::github_auth::clear_project_env(&project);
            }
            project.sink.emit(ide_core::IdeEvent::ProjectTrustChanged { root: project.root.clone().into(), trusted });
        }
        Ok(())
    }
}

impl crate::Host {
    /// Whether `window` may run a command of class `trust`.
    pub fn authorize(&self, window: &str, trust: TrustClass) -> IdeResult<()> {
        if trust == TrustClass::Always {
            return Ok(());
        }
        match self.project(window) {
            Ok(project) if project.light && trust == TrustClass::OutsideProject => Ok(()),
            Ok(project) => project.require_trust(),
            Err(_) if matches!(trust, TrustClass::OutsideRestricted | TrustClass::OutsideProject) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrustStatus {
    pub root: ide_core::IpcPath,
    pub trusted: bool,
    pub decided: bool,
}
impl TrustStore {
    pub fn status(&self, path: &Path) -> IdeResult<TrustStatus> {
        let root = project_folder(path)?;
        let trusted = self.trusted(&root)?;
        let state = self.decisions()?;
        Ok(TrustStatus { decided: trusted || state.restricted.contains(&root), root: root.into(), trusted })
    }
}

