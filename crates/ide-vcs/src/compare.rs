//! Selection-scoped revision → working-tree comparison over the existing root registry.
use crate::{ChangeKind, Repos, cli, ops};
use ide_core::{CancellationToken, IdeError, IdeResult, IpcPath};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CompareScope {
    pub repositories: Vec<IpcPath>,
    /// Selected content outside registered repositories; workspace parents expand to their skipped children.
    pub skipped_paths: Vec<IpcPath>,
    pub single_file: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkingTreeChange {
    pub path: String,
    pub kind: ChangeKind,
    pub old_path: Option<String>,
    pub added: u32,
    pub removed: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryComparison {
    pub root: IpcPath,
    /// Resolved commit, so opening a diff later uses the same left side as the listing.
    pub revision: Option<String>,
    pub files: Vec<WorkingTreeChange>,
    pub error: Option<String>,
    /// The requested revision does not resolve to a commit in this repository.
    #[serde(default)]
    pub missing_revision: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CompareResult {
    pub repositories: Vec<RepositoryComparison>,
    pub skipped_paths: Vec<IpcPath>,
}

fn normalized(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn comparison_children(path: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name() != ".git" && entry.file_name() != ".openidea")
        .map(|entry| entry.path())
        .collect()
}

impl Repos {
    pub fn compare_scope(&self, paths: &[PathBuf]) -> CompareScope {
        let paths: Vec<_> = paths.iter().map(|p| normalized(p)).collect();
        let repositories = self
            .all()
            .iter()
            .filter(|r| {
                let root = normalized(r.root());
                paths.iter().any(|p| {
                    root.starts_with(p)
                        || self.at_root(p).or_else(|| self.for_path(p)).is_some_and(|owner| owner.root() == r.root())
                })
            })
            .map(|r| IpcPath(r.root().to_path_buf()))
            .collect();
        let mut skipped = std::collections::BTreeSet::new();
        for path in &paths {
            if self.at_root(path).or_else(|| self.for_path(path)).is_some() {
                continue;
            }
            if self.all().iter().any(|r| r.root().starts_with(path)) {
                for child in comparison_children(path) {
                    if self.has_outside_content(&child) {
                        skipped.insert(child);
                    }
                }
            } else {
                skipped.insert(path.clone());
            }
        }
        let skipped_paths = skipped
            .into_iter()
            .map(|mut path| {
                if path.is_dir() {
                    path.push("");
                }
                IpcPath(path)
            })
            .collect();
        CompareScope { repositories, skipped_paths, single_file: paths.len() == 1 && !paths[0].is_dir() }
    }

    fn has_outside_content(&self, path: &Path) -> bool {
        if self.at_root(path).or_else(|| self.for_path(path)).is_some() {
            return false;
        }
        !self.all().iter().any(|r| r.root().starts_with(path))
            || comparison_children(path).iter().any(|child| self.has_outside_content(child))
    }

    pub fn compare_paths(
        &self,
        paths: &[PathBuf],
        revision: &str,
        repositories: Option<&[PathBuf]>,
        cancel: &CancellationToken,
    ) -> IdeResult<CompareResult> {
        if revision.trim().is_empty() || revision.starts_with('-') {
            return Err(IdeError::invalid("invalid revision"));
        }
        let scope = self.compare_scope(paths);
        let paths: Vec<_> = paths.iter().map(|p| normalized(p)).collect();
        let mut result = CompareResult { repositories: Vec::new(), skipped_paths: scope.skipped_paths };
        for root in scope.repositories {
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            if repositories.is_some_and(|roots| !roots.iter().any(|r| normalized(r) == normalized(&root.0))) {
                continue;
            }
            let repo = self.at_root(&root.0).expect("scope comes from registry");
            let _scope = repo.execution_scope();
            let mut missing_revision = false;
            let mut compare = || -> IdeResult<(String, Vec<WorkingTreeChange>)> {
                // Worktree comparisons must not run repository-defined clean/process filters
                // in Restricted Mode. External diff and textconv are disabled below as well.
                let overrides = cli::filter_overrides(repo.root(), cancel)?;
                let run = |args: &[&str]| {
                    let mut full: Vec<&str> = overrides.iter().map(String::as_str).collect();
                    full.extend_from_slice(args);
                    cli::run_cancellable(repo.root(), &full, cancel)
                };
                // --quiet documents exit 1 for an unresolved revision; other failures keep their diagnostics.
                // No `--end-of-options` (Git 2.30+ for `rev-parse`): a revision is never an option here.
                if revision.starts_with('-') {
                    return Err(IdeError::invalid(format!("Invalid revision: {revision}")));
                }
                let resolve_args = ["rev-parse", "--verify", "--quiet", &format!("{revision}^{{commit}}")];
                let resolved = cli::run_cancellable_raw(repo.root(), &resolve_args, cancel)?;
                if resolved.code != Some(0) {
                    missing_revision = resolved.code == Some(1);
                    return Err(cli::failure(&resolve_args, &resolved.stderr, &resolved.stdout, resolved.code));
                }
                let resolved = resolved.stdout_str().trim().to_owned();
                // Disable textconv/external diff; these are also safe in untrusted projects.
                let diff = |options: &[&str]| {
                    let fixed = &["diff", "--no-ext-diff", "--no-textconv"][..];
                    run(&[fixed, cli::submodule_guards(), options, &[resolved.as_str(), "--"]].concat())
                };
                let names = diff(&["--name-status", "-z", "-M"])?;
                let stats = diff(&["--numstat", "-z", "--no-renames"])?;
                let stats: std::collections::HashMap<_, _> = ops::parse_numstat(&stats.stdout_str())
                    .into_iter()
                    .map(|(path, added, removed)| (path, (added, removed)))
                    .collect();
                let mut files = Vec::new();
                let contains = |rel: &str| {
                    let absolute = repo.root().join(rel);
                    // Nested clones contribute their own files, never the enclosing repo's entries.
                    let own = self.at_root(&absolute).or_else(|| self.for_path(&absolute));
                    own.is_some_and(|r| r.root() == repo.root()) && paths.iter().any(|p| absolute.starts_with(p))
                };
                let untracked: Vec<String> = run(&["ls-files", "--others", "--exclude-standard", "-z"])?
                    .stdout_str()
                    .split('\0')
                    .filter(|p| !p.is_empty() && contains(p))
                    .map(str::to_owned)
                    .collect();
                let local: std::collections::HashSet<&str> = untracked.iter().map(String::as_str).collect();
                let mut reappeared = std::collections::BTreeSet::new();
                for mut file in ops::parse_name_status(&names.stdout_str()) {
                    if cancel.is_cancelled() {
                        return Err(IdeError::cancelled());
                    }
                    let new_in = contains(&file.path);
                    let old_in = file.old_path.as_deref().is_some_and(contains);
                    if !new_in && !old_in {
                        continue;
                    }
                    let original = file.path.clone();
                    if file.old_path.is_some() && new_in != old_in {
                        if old_in {
                            file.path = file.old_path.take().unwrap();
                            file.kind = ChangeKind::Deleted;
                        } else {
                            file.old_path = None;
                            file.kind = ChangeKind::Added;
                        }
                    }
                    if file.kind == ChangeKind::Renamed
                        && let Some(old) = file.old_path.take_if(|old| local.contains(old.as_str()))
                    {
                        file.kind = ChangeKind::Added;
                        reappeared.insert(old);
                    }
                    if file.kind == ChangeKind::Deleted && local.contains(file.path.as_str()) {
                        reappeared.insert(file.path);
                        continue;
                    }
                    let count = |path: &str| stats.get(path).copied().unwrap_or_default();
                    let (added, removed) = match &file.old_path {
                        Some(old) => (count(&original).0, count(old).1),
                        None => count(&file.path),
                    };
                    files.push(WorkingTreeChange {
                        path: file.path,
                        kind: file.kind,
                        old_path: file.old_path,
                        added,
                        removed,
                    });
                }
                if files.iter().any(|f| f.kind == ChangeKind::Renamed) {
                    let renamed = diff(&["--numstat", "-z", "-M"])?;
                    let indexes: std::collections::HashMap<_, _> = files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.kind == ChangeKind::Renamed)
                        .map(|(index, f)| (f.path.clone(), index))
                        .collect();
                    let mut records =
                        renamed.stdout_str().split('\0').map(str::to_owned).collect::<Vec<_>>().into_iter();
                    while let Some(record) = records.next() {
                        if cancel.is_cancelled() {
                            return Err(IdeError::cancelled());
                        }
                        let fields: Vec<_> = record.splitn(3, '\t').collect();
                        if fields.len() == 3 && fields[2].is_empty() {
                            let _old = records.next();
                            if let Some(path) = records.next()
                                && let Some(index) = indexes.get(&path)
                            {
                                let file = &mut files[*index];
                                file.added = fields[0].parse().unwrap_or(0);
                                file.removed = fields[1].parse().unwrap_or(0);
                            }
                        }
                    }
                }
                // A path of the revision that is back as an untracked file is one change, not a
                // deletion plus an untracked file: modified when its content differs, else unchanged.
                if !reappeared.is_empty() {
                    let gix = repo.gix()?;
                    for path in &reappeared {
                        if cancel.is_cancelled() {
                            return Err(IdeError::cancelled());
                        }
                        let old = crate::repo::blob_at(&gix, path, &resolved)?.unwrap_or_default();
                        let new = std::fs::read(repo.root().join(path));
                        if new.as_ref().is_ok_and(|new| *new == old) {
                            continue;
                        }
                        let (added, removed) = match new {
                            Ok(new) if old.len().max(new.len()) <= 10 * 1024 * 1024 => {
                                crate::diff::line_counts(&old, &new)
                            }
                            _ => (0, 0),
                        };
                        files.push(WorkingTreeChange {
                            path: path.clone(),
                            kind: ChangeKind::Modified,
                            old_path: None,
                            added,
                            removed,
                        });
                    }
                }
                for path in untracked.iter().filter(|p| !reappeared.contains(*p)) {
                    if cancel.is_cancelled() {
                        return Err(IdeError::cancelled());
                    }
                    let absolute = repo.root().join(path);
                    // Match the existing diff viewer's large/binary-file policy without loading large files for counts.
                    let added = if std::fs::metadata(&absolute).is_ok_and(|m| m.len() <= 10 * 1024 * 1024) {
                        let bytes = std::fs::read(&absolute).unwrap_or_default();
                        if bytes.contains(&0) {
                            0
                        } else {
                            (bytes.iter().filter(|b| **b == b'\n').count()
                                + usize::from(!bytes.is_empty() && bytes.last() != Some(&b'\n')))
                                as u32
                        }
                    } else {
                        0
                    };
                    files.push(WorkingTreeChange {
                        path: path.clone(),
                        kind: ChangeKind::Untracked,
                        old_path: None,
                        added,
                        removed: 0,
                    });
                }
                files.sort_by(|a, b| a.path.cmp(&b.path));
                Ok((resolved, files))
            };
            let comparison = match compare() {
                Ok((revision, files)) => {
                    RepositoryComparison { root, revision: Some(revision), files, error: None, missing_revision: false }
                }
                Err(_) if cancel.is_cancelled() => return Err(IdeError::cancelled()),
                Err(e) => RepositoryComparison {
                    root,
                    revision: None,
                    files: Vec::new(),
                    error: (!missing_revision).then_some(e.message),
                    missing_revision,
                },
            };
            result.repositories.push(comparison);
        }
        Ok(result)
    }
}

