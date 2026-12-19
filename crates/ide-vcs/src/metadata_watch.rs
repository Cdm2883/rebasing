use crate::Repo;
use ide_core::{IdeError, IdeResult};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(100);
const MAX_WAIT: Duration = Duration::from_secs(1);

/// Watches the Git metadata (`HEAD`, `index`, `packed-refs`, `refs/**`) of repositories whose
/// git directories lie outside the project's own file watcher: a project opened in a
/// subfolder of its repository, a linked worktree, a mapped repository elsewhere. Commits,
/// checkouts and resets run in a terminal then reach the IDE like those below the project.
/// So do edits of their mailmaps outside it.
pub struct MetadataWatch {
    watcher: Mutex<RecommendedWatcher>,
    dirs: Arc<Mutex<BTreeMap<PathBuf, Scope>>>,
}

/// The files of a watched directory that count.
#[derive(Clone, Debug, PartialEq)]
enum Scope {
    /// Every non-lock file below it, watched recursively (`refs`).
    Refs,
    /// These files only (Git metadata and mailmaps can share a folder).
    Files(BTreeSet<OsString>),
    /// The watched path itself: a mailmap on macOS, where a non-recursive watch of its folder
    /// still receives that folder's whole subtree from FSEvents (a mailmap in the home folder).
    File,
}

fn metadata() -> Scope {
    Scope::Files(["HEAD", "index", "packed-refs", "config", "config.worktree"].map(OsString::from).into())
}

impl MetadataWatch {
    /// `changed` receives the metadata files that changed, coalesced over short bursts.
    pub fn new(changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> IdeResult<Self> {
        let dirs = Arc::new(Mutex::new(BTreeMap::<PathBuf, Scope>::new()));
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let watched = dirs.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if event.kind.is_access() {
                return;
            }
            let dirs = watched.lock().unwrap_or_else(|e| e.into_inner());
            for path in event.paths.iter().filter(|p| is_metadata(&dirs, p)) {
                let _ = tx.send(path.clone());
            }
        })
        .map_err(|e| IdeError::internal(format!("Git metadata watcher: {e}")))?;
        std::thread::Builder::new()
            .name("openidea-git-metadata".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let deadline = Instant::now() + MAX_WAIT;
                    let mut paths = BTreeSet::from([first]);
                    while Instant::now() < deadline
                        && let Ok(path) = rx.recv_timeout(QUIET)
                    {
                        paths.insert(path);
                    }
                    changed(paths.into_iter().collect());
                }
            })
            .map_err(|e| IdeError::internal(format!("Git metadata watcher: {e}")))?;
        Ok(Self { watcher: Mutex::new(watcher), dirs })
    }

    /// Watches the metadata of `repos` that the project watcher of `covered` doesn't report:
    /// git directories outside it, and submodule git directories (`.git/modules/…`) inside it.
    pub fn set_repos(&self, repos: &[Arc<Repo>], covered: &Path) {
        // Held from before the mailmaps are read: a call that read them earlier can't replace
        // the watches of one that read them later.
        let mut watcher = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        let covered = dunce::canonicalize(covered).unwrap_or_else(|_| covered.to_path_buf());
        let mut wanted = BTreeMap::new();
        let mut git_dirs = BTreeSet::new();
        for repo in repos {
            let Ok([git_dir, common_dir]) = repo.metadata_dirs() else { continue };
            for (dir, scope) in
                [(git_dir, metadata()), (common_dir.clone(), metadata()), (common_dir.join("refs"), Scope::Refs)]
            {
                let Ok(dir) = dunce::canonicalize(&dir) else { continue };
                if scope != Scope::Refs {
                    git_dirs.insert(dir.clone());
                }
                if !watched_by_project(&covered, &dir) {
                    wanted.insert(dir, scope);
                }
            }
        }
        for repo in repos {
            for file in repo.mailmap_files() {
                // The project watcher ignores e.g. .git/info/mailmap. Leave refs to the
                // recursive watch, which a non-recursive one below it would replace on Linux.
                if let Some(dir) = file.ancestors().find(|dir| git_dirs.contains(*dir)) {
                    if file.starts_with(dir.join("refs")) {
                        continue;
                    }
                } else if watched_by_project(&covered, &file) {
                    continue;
                }
                // FSEvents resolves a watched symlink to its target. Watch the link's
                // directory for replacements and the target itself for content edits.
                if cfg!(target_os = "macos") && !file.is_symlink() {
                    wanted.entry(file).or_insert(Scope::File);
                } else if let (Some(dir), Some(name)) = (file.parent(), file.file_name())
                    && let Scope::Files(names) =
                        wanted.entry(dir.to_path_buf()).or_insert(Scope::Files(BTreeSet::new()))
                {
                    names.insert(name.to_os_string());
                }
            }
        }
        // Not held while notify (un)watches: on macOS that waits for the event thread, whose
        // callback locks `dirs`.
        // Published before the new watches start, so what they report at once counts.
        let dirs = std::mem::replace(&mut *self.dirs.lock().unwrap_or_else(|e| e.into_inner()), wanted.clone());
        for dir in dirs.keys().filter(|d| !wanted.contains_key(*d)) {
            let _ = watcher.unwatch(dir);
        }
        let failed: Vec<_> = wanted
            .iter()
            .filter(|(dir, scope)| {
                // A folder watched for a mailmap may since have become a repository's `refs`.
                match dirs.get(*dir) {
                    Some(old) if (*old == Scope::Refs) == (**scope == Scope::Refs) => return false,
                    Some(_) => {
                        let _ = watcher.unwatch(dir);
                    }
                    None => {}
                }
                let mode = if **scope == Scope::Refs { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
                watcher
                    .watch(dir, mode)
                    .map_err(|e| tracing::debug!("Git metadata watcher {}: {e}", dir.display()))
                    .is_err()
            })
            .map(|(dir, _)| dir.clone())
            .collect();
        if !failed.is_empty() {
            let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
            for dir in &failed {
                dirs.remove(dir);
            }
        }
    }

    pub fn watched_dirs(&self) -> Vec<PathBuf> {
        self.dirs.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }
}

fn watched_by_project(root: &Path, dir: &Path) -> bool {
    dir.strip_prefix(root)
        .is_ok_and(|rel| !rel.components().skip_while(|c| c.as_os_str() != ".git").any(|c| c.as_os_str() == "modules"))
}

fn is_metadata(dirs: &BTreeMap<PathBuf, Scope>, path: &Path) -> bool {
    dirs.iter().any(|(dir, scope)| match (path.strip_prefix(dir), scope) {
        (Ok(rest), Scope::Refs) => {
            !rest.as_os_str().is_empty() && !path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".lock"))
        }
        (Ok(rest), Scope::Files(names)) => names.contains(rest.as_os_str()),
        (Ok(rest), Scope::File) => rest.as_os_str().is_empty(),
        (Err(_), _) => false,
    })
}

