//! The repositories of a project (IDEA's VCS roots): the one containing the project
//! root plus those nested below it (separate clones side by side, submodules).

use crate::{Backend, FileStatus, Repo};
use ide_core::{IdeError, IdeResult, IpcPath};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How deep below the project root nested repositories are looked for.
const MAX_DEPTH: usize = 4;

/// Folders never searched for nested repositories (dependencies, build output).
const SKIPPED: &[&str] = &["node_modules", "target", "build", "dist", "out", "vendor", "venv", "__pycache__"];

/// A folder the nested-repository search neither looks at nor descends into.
fn not_searched(path: &Path, skip: &dyn Fn(&Path) -> bool) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    name.starts_with('.') || SKIPPED.contains(&name.as_ref()) || skip(path)
}

/// Walks folders up to [`MAX_DEPTH`] levels below `root`, passing the parent's context to
/// `visit`. A visit can prune the folder or return the context for its children.
/// Directory symlinks are visited as candidate roots without descending into their children,
/// avoiding symlink cycles and external subtree crawls.
fn walk_nested<C: Copy>(
    root: &Path,
    skip: &dyn Fn(&Path) -> bool,
    context: C,
    mut visit: impl FnMut(&Path, C) -> Option<C>,
) {
    let mut stack = vec![(root.to_path_buf(), 0, context)];
    while let Some((dir, depth, context)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let is_symlink = ft.is_symlink();
            if !ft.is_dir() && !is_symlink {
                continue;
            }
            let path = entry.path();
            if not_searched(&path, skip) || (is_symlink && !path.is_dir()) {
                continue;
            }
            if let Some(child_context) = visit(&path, context)
                && !is_symlink
                && depth + 1 < MAX_DEPTH
            {
                stack.push((path, depth + 1, child_context));
            }
        }
    }
}

/// Drops duplicate repositories pointing to the same canonical worktree, preferring non-symlink
/// roots over symlinked ones and breaking ties lexicographically by root path.
fn deduplicate_repos(mut repos: Vec<Arc<Repo>>) -> Vec<Arc<Repo>> {
    let priority = |root: &Path, canon: &Path| -> u8 {
        if root.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            2
        } else if canon != root {
            1
        } else {
            0
        }
    };
    let mut entries: Vec<(Arc<Repo>, PathBuf, u8)> = repos
        .drain(..)
        .map(|repo| {
            let root = repo.root();
            let canon = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            let rank = priority(root, &canon);
            (repo, canon, rank)
        })
        .collect();
    entries.sort_by(|(a, _, rank_a), (b, _, rank_b)| rank_a.cmp(rank_b).then_with(|| a.root().cmp(b.root())));
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for (repo, canon, _) in entries {
        if seen.insert(canon) {
            out.push(repo);
        }
    }
    out.sort_by(|a, b| a.root().cmp(b.root()));
    out
}

/// Folders below `root` holding one of `markers` (a working copy's `.svn`), searched like
/// nested Git repositories are: the same depth, and the same hidden, dependency and `skip`
/// folders left out. `root` itself is not included. Sorted.
pub fn marked_folders(root: &Path, markers: &[&str], skip: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk_nested(root, skip, (), |path, ()| {
        if markers.iter().any(|m| path.join(m).exists()) {
            found.push(path.to_path_buf());
        }
        Some(())
    });
    found.sort();
    found
}

/// The repositories of a project, sorted by root; lookups pick the innermost one.
#[derive(Clone, Default)]
pub struct Repos {
    repos: Vec<Arc<Repo>>,
    primary: Option<usize>,
}

struct IgnoreRules {
    git: gix::Repository,
    excludes: gix::worktree::Stack,
}

impl IgnoreRules {
    fn read(repo: &Repo) -> Option<Self> {
        let git = repo
            .gix()
            .inspect_err(
                |e| tracing::debug!(root = %repo.root().display(), error = %e.message, "cannot read ignore rules"),
            )
            .ok()?;
        let source = gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped;
        // `WorktreeThenIdMappingIfNotSkipped` only reads index entries carrying `SKIP_WORKTREE`.
        // Outside sparse checkouts no entry carries that bit, so an empty index builds the exact
        // same worktree exclude stack without parsing large `.git/index` files.
        let excludes = if git.config_snapshot().boolean("core.sparseCheckout").unwrap_or(false) {
            let index = git.index_or_empty().ok()?;
            git.excludes(&index, None, source).ok()?.detach()
        } else {
            let empty = gix::index::State::new(git.object_hash());
            git.excludes(&empty, None, source).ok()?.detach()
        };
        Some(Self { git, excludes })
    }

    fn ignores(&mut self, repo: &Repo, path: &Path) -> bool {
        let Ok(rel) = repo.given_rel_path(path) else { return false };
        self.excludes
            .at_path(gix::bstr::BStr::new(rel.as_bytes()), Some(gix::index::entry::Mode::DIR), &self.git.objects)
            .is_ok_and(|platform| platform.is_excluded())
    }
}

enum RepoRules {
    Disabled,
    Pending,
    Loaded(Option<Box<IgnoreRules>>),
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdateTarget {
    pub root: IpcPath,
    pub parent: Option<IpcPath>,
    pub detached_submodule: bool,
}

impl Repos {
    /// Discovers repositories in independent project folders of a workspace.
    pub fn discover_roots(roots: &[PathBuf], skip: &dyn Fn(&Path) -> bool) -> IdeResult<Self> {
        let mut repos = Vec::new();
        for root in roots {
            for repo in Self::discover(root, skip)?.repos {
                if !repos.iter().any(|r: &Arc<Repo>| r.root() == repo.root()) {
                    repos.push(repo);
                }
            }
        }
        let repos = deduplicate_repos(repos);
        let primary = (!repos.is_empty()).then_some(0);
        Ok(Self { repos, primary })
    }

    /// Whether [`Self::discover`] from `project_root` looks for a repository at `dir`, below it.
    pub fn searched(project_root: &Path, dir: &Path, skip: &dyn Fn(&Path) -> bool) -> bool {
        let Ok(rel) = dir.strip_prefix(project_root) else { return false };
        let depth = rel.components().count();
        let mut path = project_root.to_path_buf();
        (1..=MAX_DEPTH).contains(&depth)
            && rel.components().all(|c| {
                path.push(c);
                !not_searched(&path, skip)
            })
    }

    /// The repository containing `project_root` and every repository whose worktree
    /// root lies below it (up to [`MAX_DEPTH`] levels; hidden and dependency folders and
    /// folders `skip` rejects are not searched).
    pub fn discover(project_root: &Path, skip: &dyn Fn(&Path) -> bool) -> IdeResult<Self> {
        Self::discover_nested(project_root, skip, false)
    }

    /// [`Self::discover`], pruning folders ignored by their enclosing repository's rules.
    /// Rules that can't be read leave every folder in that repository searched.
    pub fn discover_unignored(project_root: &Path, skip: &dyn Fn(&Path) -> bool) -> IdeResult<Self> {
        Self::discover_nested(project_root, skip, true)
    }

    fn discover_nested(project_root: &Path, skip: &dyn Fn(&Path) -> bool, respect_ignores: bool) -> IdeResult<Self> {
        let initial_rules = || if respect_ignores { RepoRules::Pending } else { RepoRules::Disabled };
        let mut repos: Vec<_> = Repo::discover(project_root)?.into_iter().map(|repo| (repo, initial_rules())).collect();
        let enclosing = (!repos.is_empty()).then_some(0usize);
        walk_nested(project_root, skip, enclosing, |path, owner| {
            if let Some(owner) = owner {
                let (repo, rules) = &mut repos[owner];
                if matches!(rules, RepoRules::Pending) {
                    *rules = RepoRules::Loaded(IgnoreRules::read(repo).map(Box::new));
                }
                if let RepoRules::Loaded(Some(rules)) = rules
                    && rules.ignores(repo, path)
                {
                    return None;
                }
            }
            if path.join(".git").exists()
                && let Ok(Some(r)) = Repo::discover(path)
                && r.root() == path
                && !repos.iter().any(|(repo, _)| repo.root() == r.root())
            {
                let owner = repos.len();
                repos.push((r, initial_rules()));
                return Some(Some(owner));
            }
            Some(owner)
        });
        let mut repos: Vec<_> = repos.into_iter().map(|(repo, _)| repo).collect();
        // Declared submodules remain Git roots under ignored folders or beyond the
        // filesystem scan's depth. An uninitialized submodule has no Git worktree.
        let mut next = 0;
        while next < repos.len() {
            let parent = &repos[next];
            let children = parent.initialized_submodules().unwrap_or_else(|error| {
                tracing::debug!(root = %parent.root().display(), %error, "cannot list Git submodules");
                Vec::new()
            });
            for path in children {
                if path.starts_with(project_root)
                    && !repos.iter().any(|r| r.root() == path)
                    && let Ok(Some(repo)) = Repo::discover(&path)
                    && repo.root() == path
                {
                    repos.push(repo);
                }
            }
            next += 1;
        }
        Ok(Self::new(repos, project_root))
    }

    /// Only the repository containing `project_root` (the quick lookup on project open).
    pub fn enclosing(project_root: &Path) -> IdeResult<Self> {
        Ok(Self::new(Repo::discover(project_root)?.into_iter().collect(), project_root))
    }

    /// Directory Mappings applied: the repositories at `excluded` roots are dropped (their
    /// files stay in the project) and those at `added` roots join, the primary one being the
    /// repository of `project_root` if it remains.
    pub fn mapped(&self, excluded: &[PathBuf], added: &[PathBuf], project_root: &Path) -> Self {
        let same = |a: &Path, b: &Path| a == b || dunce::canonicalize(a).ok() == dunce::canonicalize(b).ok();
        let mut repos: Vec<Arc<Repo>> =
            self.repos.iter().filter(|r| !excluded.iter().any(|e| same(e, r.root()))).cloned().collect();
        for root in added {
            if excluded.iter().any(|e| same(e, root)) || repos.iter().any(|r| same(r.root(), root)) {
                continue;
            }
            match Repo::discover(root) {
                Ok(Some(r)) if same(r.root(), root) => repos.push(Arc::new(r)),
                Ok(_) => tracing::debug!("mapped directory {} is not a git root", root.display()),
                Err(e) => tracing::debug!("mapped directory {}: {}", root.display(), e.message),
            }
        }
        repos.sort_by(|a, b| a.root().cmp(b.root()));
        let roots: Vec<&Path> = repos.iter().map(|r| r.root()).collect();
        let primary = innermost(&roots, project_root, false).or((!repos.is_empty()).then_some(0));
        Self { repos, primary }
    }

    /// The linked worktrees of this set that Git removed ([`Repo::is_unregistered_worktree`]). Reads
    /// the disk: call it without holding the lock the set is kept under.
    pub fn unregistered_worktrees(&self) -> Vec<Arc<Repo>> {
        self.repos.iter().filter(|r| r.is_unregistered_worktree()).cloned().collect()
    }

    /// This set without `removed` (the same repositories, not the same paths), keeping the primary
    /// one; `None` when none of them is in it. A removed primary is replaced as a scan would: the
    /// repository of `mapped_root` with Directory Mappings ([`Self::mapped`]), otherwise the first
    /// one ([`Self::discover_roots`]).
    pub fn without(&self, removed: &[Arc<Repo>], mapped_root: Option<&Path>) -> Option<Self> {
        let repos: Vec<Arc<Repo>> =
            self.repos.iter().filter(|r| !removed.iter().any(|x| Arc::ptr_eq(x, r))).cloned().collect();
        if repos.len() == self.repos.len() {
            return None;
        }
        let kept_primary =
            self.primary.and_then(|i| self.repos.get(i)).and_then(|p| repos.iter().position(|r| Arc::ptr_eq(r, p)));
        let roots: Vec<&Path> = repos.iter().map(|r| r.root()).collect();
        let primary = kept_primary
            .or_else(|| mapped_root.and_then(|root| innermost(&roots, root, false)))
            .or((!repos.is_empty()).then_some(0));
        Some(Self { repos, primary })
    }

    /// Worktree roots, sorted.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.repos.iter().map(|r| r.root().to_path_buf()).collect()
    }

    fn new(repos: Vec<Repo>, project_root: &Path) -> Self {
        let repos = deduplicate_repos(repos.into_iter().map(Arc::new).collect());
        let roots: Vec<&Path> = repos.iter().map(|r| r.root()).collect();
        let primary = innermost(&roots, project_root, false).or((!repos.is_empty()).then_some(0));
        Self { repos, primary }
    }

    pub fn is_empty(&self) -> bool {
        self.repos.is_empty()
    }

    pub fn all(&self) -> &[Arc<Repo>] {
        &self.repos
    }

    /// Selects the roots that Update Project operates on. Detached children are
    /// included with their selected superproject and read its updated pointer.
    pub fn project_update_plan(&self, roots: &[Option<PathBuf>]) -> IdeResult<Vec<ProjectUpdateTarget>> {
        let selected: BTreeSet<&Path> = if roots.is_empty() {
            self.repos.iter().map(|repo| repo.root()).collect()
        } else {
            roots
                .iter()
                .map(|root| {
                    match root {
                        Some(root) => self.at_root(root),
                        None => self.primary(),
                    }
                    .map(|repo| repo.root())
                    .ok_or_else(|| IdeError::unavailable("The selected repository is no longer part of the project"))
                })
                .collect::<IdeResult<_>>()?
        };
        let mut parents = BTreeMap::new();
        for parent in &self.repos {
            for path in parent.initialized_submodules().unwrap_or_default() {
                parents.insert(path, parent.root());
            }
        }
        let mut included = BTreeSet::new();
        let mut targets = Vec::new();
        for repo in &self.repos {
            let root = repo.root();
            let parent = parents.get(root).copied();
            let is_selected = selected.contains(root);
            if !is_selected && !parent.is_some_and(|p| included.contains(p)) {
                continue;
            }
            let (branch, head) = repo.head()?;
            let detached_submodule = branch.is_none() && head.is_some() && parent.is_some();
            if is_selected || detached_submodule {
                included.insert(root);
                targets.push(ProjectUpdateTarget {
                    root: root.into(),
                    parent: parent.map(Into::into),
                    detached_submodule,
                });
            }
        }
        Ok(targets)
    }

    /// The repository of the project root, else the first one.
    pub fn primary(&self) -> Option<&Arc<Repo>> {
        self.primary.map(|i| &self.repos[i])
    }

    /// The innermost repository containing `path` (a file or folder). A nested repository's
    /// root is an entry of the enclosing repository (a submodule or untracked folder there), so
    /// it belongs to that one; to the repository itself only when nothing encloses it.
    pub fn for_path(&self, path: &Path) -> Option<&Arc<Repo>> {
        let roots: Vec<&Path> = self.repos.iter().map(|r| r.root()).collect();
        let found = innermost(&roots, path, true).or_else(|| {
            // Another spelling of the same location (symlinks, /var vs /private/var).
            let canon = dunce::canonicalize(path).ok()?;
            let roots: Vec<PathBuf> =
                roots.iter().map(|r| dunce::canonicalize(r).unwrap_or_else(|_| r.to_path_buf())).collect();
            innermost(&roots.iter().map(PathBuf::as_path).collect::<Vec<_>>(), &canon, true)
        });
        found.map(|i| &self.repos[i])
    }

    /// The repository whose worktree root is `root` (the repository a repository-scoped
    /// command was given).
    pub fn at_root(&self, root: &Path) -> Option<&Arc<Repo>> {
        self.repos.iter().find(|r| r.root() == root).or_else(|| {
            let canon = dunce::canonicalize(root).ok()?;
            self.repos.iter().find(|r| dunce::canonicalize(r.root()).is_ok_and(|r| r == canon))
        })
    }

    /// `paths` grouped by the repository each belongs to (paths outside every repository are dropped).
    pub fn group(&self, paths: &[PathBuf]) -> Vec<(Arc<Repo>, Vec<PathBuf>)> {
        let mut out: Vec<(Arc<Repo>, Vec<PathBuf>)> = Vec::new();
        for p in paths {
            let Some(repo) = self.for_path(p) else { continue };
            match out.iter_mut().find(|(r, _)| Arc::ptr_eq(r, repo)) {
                Some((_, list)) => list.push(p.clone()),
                None => out.push((repo.clone(), vec![p.clone()])),
            }
        }
        out
    }

    /// Changes of every repository. A nested repository reports its own files, so the
    /// enclosing one's "untracked folder" entry for it, and its entries inside it, are dropped. A repository that cannot
    /// be read (e.g. deleted since the last scan) is left out; fails only when all fail.
    ///
    /// The reads go through [`Backend`], the Changes-view surface — repositories of a
    /// future second backend slot in here once `Repos` learns to hold them.
    pub fn status(&self) -> IdeResult<Vec<FileStatus>> {
        self.read_status(self.all_status_groups(), |repo, _| (repo as &dyn Backend).status())
    }

    /// Ignored entries for the staging tree. Commit and status consumers read the regular status.
    pub fn ignored_files(&self) -> IdeResult<Vec<FileStatus>> {
        self.read_status(self.all_status_groups(), |repo, _| repo.ignored_files())
    }

    fn all_status_groups(&self) -> Vec<(Arc<Repo>, Vec<PathBuf>)> {
        self.repos.iter().map(|repo| (repo.clone(), Vec::new())).collect()
    }

    /// [`status`](Self::status) for `paths` only. A repository root requests that repository's
    /// full status as well as its entry in the enclosing repository (e.g. a submodule).
    /// Other paths go to their innermost repository.
    pub fn status_paths(&self, paths: &[PathBuf]) -> IdeResult<Vec<FileStatus>> {
        self.read_status(self.status_groups(paths), |repo, mine| (repo as &dyn Backend).status_paths(mine))
    }

    /// A root supersedes other pathspecs for the same repository in this batch.
    fn status_groups(&self, paths: &[PathBuf]) -> Vec<(Arc<Repo>, Vec<PathBuf>)> {
        let mut groups = self.group(paths);
        let mut whole = Vec::new();
        for (owner, mine) in &groups {
            for path in mine {
                // Resolve aliases only when for_path needed its canonical fallback. An ordinary
                // watcher batch should not pay for a realpath on every changed file.
                let root = if path.starts_with(owner.root()) {
                    self.repos.iter().find(|r| r.root() == path)
                } else {
                    self.at_root(path)
                };
                whole.extend(root);
            }
        }
        for own in whole {
            let root = own.root().to_path_buf();
            match groups.iter_mut().find(|(r, _)| Arc::ptr_eq(r, own)) {
                Some((_, list)) => *list = vec![root],
                None => groups.push((own.clone(), vec![root])),
            }
        }
        groups
    }

    /// A nested repository reports its own files. When a repository cannot be read,
    /// the operation can still display the other repositories' results.
    fn read_status(
        &self,
        groups: Vec<(Arc<Repo>, Vec<PathBuf>)>,
        status: impl Fn(&Repo, &[PathBuf]) -> IdeResult<Vec<FileStatus>>,
    ) -> IdeResult<Vec<FileStatus>> {
        let mut out = Vec::new();
        let mut first_error = None;
        let mut read = 0;
        for (repo, mine) in groups {
            // A worktree deleted under the project: skipped (logged once) until it is back.
            if repo.check_valid().is_err() {
                continue;
            }
            let nested: Vec<&Path> = self
                .repos
                .iter()
                .map(|r| r.root())
                .filter(|r| *r != repo.root() && r.starts_with(repo.root()))
                .collect();
            let status = match status(&repo, &mine) {
                Ok(status) => {
                    read += 1;
                    status
                }
                Err(e) => {
                    tracing::warn!("git status of {}: {e}", repo.root().display());
                    first_error.get_or_insert(e);
                    continue;
                }
            };
            // A file belongs to its innermost repository: the nested one reports what lies
            // inside it, including files the enclosing one still tracks there (#4990).
            out.extend(status.into_iter().filter(|f| {
                let skipped_root =
                    matches!(f.unstaged, Some(crate::ChangeKind::Untracked | crate::ChangeKind::Ignored))
                        && nested.iter().any(|n| f.path.0 == *n);
                let in_nested = nested.iter().any(|n| f.path.0 != *n && f.path.0.starts_with(n));
                !skipped_root && !in_nested
            }));
        }
        match first_error {
            Some(e) if read == 0 => Err(e),
            _ => Ok(out),
        }
    }
}

/// Index of the innermost of `roots` containing `path`. With `strict`, a root equal to
/// `path` counts only when no other root contains it.
fn innermost(roots: &[&Path], path: &Path, strict: bool) -> Option<usize> {
    let best = |strict: bool| {
        roots
            .iter()
            .enumerate()
            .filter(|(_, r)| path.starts_with(r) && !(strict && **r == path))
            .max_by_key(|(_, r)| r.as_os_str().len())
            .map(|(i, _)| i)
    };
    best(strict).or_else(|| best(false))
}

