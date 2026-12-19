//! One open project folder: documents, repositories, watchers and the
//! per-project services, opened by [`crate::Host::open_project`].

use crate::Host;
use ide_core::workflow_settings::VcsMappings;
use ide_core::{CancellationToken, IdeError, IdeEvent, IdeResult, LanguageId, SharedSink};
use ide_language::{FileTypes, LanguageRegistry};
use ide_text::AppliedChange;
use ide_vcs::{Backend, BackendProvider, FileStatus, Repo, Repos};
use ide_vfs::Watcher;
use ide_workspace::documents::DocumentObserver;
use ide_workspace::{Documents, LocalHistory, ProjectRoots, SettingsStore, SourceFolder};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

type VcsStatusFlight = crate::singleflight::Singleflight<crate::ops::vcs::VcsStatusKey, IdeResult<Vec<FileStatus>>>;

/// [`Project::excluded_dirs`] and what it was computed from.
struct ExcludedDirs {
    epoch: u64,
    exclude: Vec<String>,
    ignored: Vec<String>,
    structure: ide_core::settings::ProjectStructureSettings,
    detected: Vec<SourceFolder>,
    members: BTreeMap<PathBuf, Vec<String>>,
    globs: Vec<String>,
    generation: u64,
    matcher: Arc<globset::GlobSet>,
}

/// Everything bound to one open project folder.
pub struct Project {
    pub(crate) trusted: Arc<AtomicBool>,
    pub(crate) files_events_active: Arc<AtomicBool>,
    /// Cancelled synchronously when this project incarnation begins closing.
    pub(crate) closed: CancellationToken,
    /// Stops the background unwatched-document sync loop; cancelled with `closed`.
    unwatched_sync: CancellationToken,
    pub root: PathBuf,
    /// The project's event sink: every window it is open in ([`Self::views`]), recording
    /// diagnostics once.
    pub sink: SharedSink,
    /// The windows the project is open in.
    pub views: Arc<crate::ProjectViews>,
    /// The app's language definitions with this project's File Types applied.
    pub languages: Arc<LanguageRegistry>,
    pub settings: Arc<SettingsStore>,
    pub documents: Arc<Documents>,
    pub history: Arc<LocalHistory>,
    /// Git repositories: the one containing the project root and those nested below it.
    pub repos: Arc<RwLock<Repos>>,
    /// Working copies of the other version control systems ([`Host::with_vcs_provider`]) holding
    /// the project root or a content root. Found in a trusted project only.
    pub backends: Arc<RwLock<Vec<Arc<dyn Backend>>>>,
    pub(crate) vcs_providers: Arc<[Arc<dyn BackendProvider>]>,
    /// Held for a whole scan of `backends`, so overlapping scans (project open, trust change)
    /// finish in turn and the last one reads the current trust.
    backend_scan: Arc<Mutex<()>>,
    /// Set by a Retry that dropped repositories, until a scan updates the metadata watches.
    repos_retried: Arc<AtomicBool>,
    /// Folders with a working-copy marker that a scan did not make roots, with the marker's time then.
    unresolved_markers: Arc<Mutex<HashMap<PathBuf, Option<std::time::SystemTime>>>>,
    /// Explicitly opened external logs remain read-only and outside project indexing.
    pub(crate) external_log_repos: RwLock<Vec<Arc<Repo>>>,
    /// Roots auto-detected from project files; see [`Project::roots`].
    pub detected_roots: Arc<RwLock<Vec<SourceFolder>>>,
    /// The excluded folders of the workspace's other projects; see [`member_excludes`].
    pub(crate) member_excludes: MemberExcludes,
    /// Rebasing's own runtime directories (`data_dir`, `local_data_dir`, and the server's
    /// `logs`/`run`/`server`), excluded whenever they sit inside a watched root so opening `~`
    /// or `/` cannot watch, index or snapshot the IDE's own state.
    internal_dirs: Vec<PathBuf>,
    /// The roots framework UI modes look up: content roots, workspace projects.
    framework_roots: FrameworkRoots,
    /// Last reported trust state of attached workspace members.
    pub(crate) member_trust: RwLock<BTreeMap<PathBuf, bool>>,
    /// Per-project cache directory.
    pub cache_dir: PathBuf,
    pub(crate) watcher: Arc<Watcher>,
    /// Watchers of the Project Structure content roots outside the project folder.
    pub(crate) content_watchers: Mutex<Vec<(PathBuf, Watcher)>>,
    pub(crate) _scratch_watcher: Option<Watcher>,
    /// Git metadata of repositories whose git directory lies outside the project folder.
    pub(crate) git_metadata: Option<Arc<ide_vcs::MetadataWatch>>,
    /// Coalesces overlapping full `vcs_status` walks for this project.
    pub(crate) vcs_status_flight: Arc<VcsStatusFlight>,
    /// Keeps open revision documents of a moving revision on what it names now.
    pub(crate) revision_documents: Arc<crate::ops::vcs::RevisionDocuments>,
    /// [`Self::exclude_globs`] last compiled, with the inputs it came from.
    excluded_dirs: Mutex<Option<ExcludedDirs>>,
    /// Bumped when an input of [`Self::exclude_globs`] on disk may have changed.
    exclusions_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// A LightEdit window's loose files ([`Host::open_light`]): global settings only,
    /// nothing indexed, no repositories or project services.
    pub light: bool,
}

pub(crate) type UntitledBuffers = Vec<(String, String, bool)>;

pub struct OpenedProject {
    pub project: Arc<Project>,
    /// The previous and new key of each carried draft. Absent when reusing the same project.
    pub carried_untitled: Option<BTreeMap<String, String>>,
}

pub(crate) type MemberExcludes = Arc<RwLock<BTreeMap<PathBuf, Vec<String>>>>;

fn restore_untitled(project: &Project, carried: UntitledBuffers) -> BTreeMap<String, String> {
    carried
        .into_iter()
        .filter_map(|(key, text, dirty)| match project.documents.restore_untitled_buffer(&key, &text, dirty) {
            Ok(actual) => Some((key, actual)),
            Err(error) => {
                tracing::error!(%key, %error, "cannot restore carried untitled draft");
                None
            }
        })
        .collect()
}

impl Host {
    /// The project of folder `root` when a window has it open (not LightEdit).
    fn open_elsewhere(&self, root: &Path) -> Option<Arc<Project>> {
        self.projects.read().iter().find(|(_, p)| p.root == root && !p.light).map(|(_, p)| p.clone())
    }

    /// The windows of a project `window` opens, its sink, and the refresh of its revision
    /// documents that every repository change published through the sink asks for.
    fn project_sink(
        &self,
        window: &str,
    ) -> (Arc<crate::ProjectViews>, SharedSink, Arc<crate::ops::vcs::RevisionDocuments>) {
        let views = Arc::new(crate::ProjectViews::new(window, (self.window_sink_for)(window)));
        let revisions = crate::ops::vcs::RevisionDocuments::new(self.runtime.clone());
        let sink = revisions.observe(crate::diagnostics_store::recording(self.diagnostics.clone(), views.clone()));
        (views, sink, revisions)
    }

    pub fn open_project(&self, window: &str, root: &Path) -> IdeResult<Arc<Project>> {
        self.open_project_with_untitled(window, root).map(|result| result.project)
    }

    pub fn open_project_with_untitled(&self, window: &str, root: &Path) -> IdeResult<OpenedProject> {
        let started = std::time::Instant::now();
        let root = dunce::canonicalize(root)?;
        let opening = self.opening(window);
        let _opening = opening.lock();
        let mut carried = Vec::new();
        // Reject a damaged manifest before replacing the currently open project.
        let _is_workspace = ide_workspace::workspace::Workspace::load(&root)?.is_some();
        // The window reloaded (or asked again) for the project it already has: keep
        // it, with its warm caches and unsaved documents.
        if let Ok(current) = self.project(window)
            && current.root == root
            && !current.light
        {
            return Ok(OpenedProject { project: current, carried_untitled: None });
        }
        // One open of a folder at a time, whichever windows ask: the second joins the first.
        let opening_root = self.opening(&format!("root:{}", root.display()));
        let _opening_root = opening_root.lock();
        // A project whose last window is leaving meanwhile takes no new one: this opens anew.
        if let Some(shared) = self.open_elsewhere(&root)
            && shared.views.attach(window, (self.window_sink_for)(window))
        {
            self.close_project_for_switch(window, &mut carried);
            self.insert_project(window, shared.clone());
            let carried_untitled = Some(restore_untitled(&shared, carried));
            tracing::info!(window, root = %root.display(), windows = ?shared.views.windows(), "joined an open project");
            return Ok(OpenedProject { project: shared, carried_untitled });
        }
        self.wait_detached_closes_for(&root);
        let (views, sink, revision_documents) = self.project_sink(window);
        let trusted = Arc::new(AtomicBool::new(self.trust.window_trusted(&root)?));
        let settings = SettingsStore::load(&self.config_dir, Some(&root));
        let detected_roots = Arc::new(RwLock::new(ide_workspace::roots::detect(&root)));
        let member_excludes: MemberExcludes = Arc::new(RwLock::new(member_excludes(&settings, &root)));
        let initial_member_trust: BTreeMap<PathBuf, bool> = ide_workspace::workspace::Workspace::load(&root)
            .ok()
            .flatten()
            .map(|ws| {
                ws.projects
                    .into_iter()
                    .filter(|p| p != &root)
                    .map(|p| {
                        let t = self.trust.trusted(&p).unwrap_or(false);
                        (p, t)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let internal_dirs = host_internal_dirs(&self.config_dir, &self.data_dir, &self.local_data_dir);
        let mut excludes = exclude_globs(
            &root,
            &settings.effective(),
            &detected_roots.read(),
            &member_excludes.read(),
        );
        excludes.extend(internal_exclude_globs(&root, &internal_dirs));
        let extra_roots = content_roots(&settings.effective(), &root, trusted.load(Ordering::Acquire));

        // The project's own registry: File Types associations may be project-scoped.
        let languages = Arc::new(self.languages.fork());
        languages.set_file_types(FileTypes::from_settings(&settings.effective().files, Some(&root)));
        let framework_roots: FrameworkRoots = Arc::new(RwLock::new(language_server_roots(&root, extra_roots.clone())));
        let documents = documents(&sink, &languages, Some(&root), &framework_roots);
        documents.set_file_defaults(ide_workspace::FileDefaults::from_settings(&settings.effective(), Some(&root)));
        let history = Arc::new(LocalHistory::open(&self.data_dir.join("history"), &root)?);
        {
            let history = history.clone();
            let retention = history_retention(&settings.effective());
            history.set_retention(retention);
            std::thread::Builder::new().name("openidea-history-prune".into()).spawn(move || {
                if let Err(e) = history.apply_retention(retention) {
                    tracing::warn!("local history: {e}");
                }
            })?;
        }
        let project_key = project_key(&root);
        let settings = Arc::new(settings);
        documents.add_observer(Arc::new(HistoryObserver::new(history.clone())));
        let repos = Arc::new(RwLock::new(Repos::enclosing(&root)?));
        let backends: Arc<RwLock<Vec<Arc<dyn Backend>>>> = Arc::default();
        let providers = self.vcs_providers.clone();
        let vcs_providers: Arc<[Arc<dyn BackendProvider>]> = providers.into();
        let backend_scan: Arc<Mutex<()>> = Arc::default();
        let repos_retried: Arc<AtomicBool> = Arc::default();
        let unresolved_markers: Arc<Mutex<HashMap<PathBuf, Option<std::time::SystemTime>>>> = Arc::default();
        for repo in repos.read().all() {
            repo.set_execution_allowed(trusted.load(Ordering::Acquire));
        }
        let git_metadata = git_metadata_watch(&root, &sink, &repos);
        if let Some(watch) = &git_metadata {
            watch.set_repos(repos.read().all(), &root);
        }
        // Shared handle: `unwatched_reason` is a live query on the watcher,
        // filled after `start` returns so the on-change callback can reach it.
        let watcher_weak = Arc::new(std::sync::OnceLock::<std::sync::Weak<Watcher>>::new());
        // One-shot latch for the post-start watch-limit warning (#1915): the
        // synchronous startup walk and a later batch can both observe it.
        let notify_watch_exhausted = Arc::new(AtomicBool::new(false));
        let files_events_active = Arc::new(AtomicBool::new(true));
        let vcs_status_flight: Arc<VcsStatusFlight> = Arc::default();
        let exclusions_epoch: Arc<std::sync::atomic::AtomicU64> = Arc::default();
        let watcher = {
            let files_events_active = files_events_active.clone();
            let vcs_status_flight = vcs_status_flight.clone();
            let exclusions_epoch = exclusions_epoch.clone();
            let repos = repos.clone();
            let git_metadata = git_metadata.clone();
            let settings = settings.clone();
            let documents = documents.clone();
            let languages = languages.clone();
            let sink = sink.clone();
            let root = root.clone();
            let detected_roots = detected_roots.clone();
            let member_excludes = member_excludes.clone();
            let internal_excludes = internal_exclude_globs(&root, &internal_dirs);
            let history = history.clone();
            let runtime = self.runtime.clone();
            let trusted = trusted.clone();
            let notify_watch_exhausted = notify_watch_exhausted.clone();
            let watcher_weak = watcher_weak.clone();
            let host = self.this.clone();
            let settings_file = settings.file(ide_workspace::settings::SettingsScope::Project).map(Path::to_path_buf);
            let (backends, vcs_providers, backend_scan, unresolved_markers) =
                (backends.clone(), vcs_providers.clone(), backend_scan.clone(), unresolved_markers.clone());
            let repos_retried = repos_retried.clone();
            let markers: Vec<String> = vcs_providers.iter().filter_map(|p| p.marker().map(str::to_owned)).collect();
            let _ = (&files_events_active, &runtime, &languages);
            Watcher::start(
                &root.clone(),
                excludes.clone(),
                sink.clone(),
                Box::new(move |batch| {
                    let changed: Vec<PathBuf> = batch.created.iter().chain(&batch.modified).cloned().collect();
                    if !changed.is_empty()
                        || !batch.removed.is_empty()
                        || !batch.vcs.is_empty()
                        || !batch.ignore_rules.is_empty()
                        || !batch.excluded_dirs.is_empty()
                    {
                        vcs_status_flight.invalidate();
                    }
                    let (ignored, _ignored_gone) = ignored_changes(batch);
                    // Not while loading: a first `use flake` may write `flake.lock` itself.
                    if trusted.load(Ordering::Acquire)
                        && !ide_core::project_env::is_loading(&root)
                        && let Some(file) = crate::direnv::reload_offer(&root, changed.iter().chain(&batch.removed))
                    {
                        let status = ide_core::event::DirenvStatus::Changed { file };
                        sink.emit(IdeEvent::Direnv { root: root.clone().into(), status });
                    }
                    // Atomic saves by external tools surface as `created`.
                    documents.on_disk_changed(&[&changed[..], &ignored].concat());
                    // Dropped events: an open file's own may be among them.
                    if let Some(scope) = &batch.rescan {
                        documents.on_events_dropped(|path| scope.covers_file(path));
                    }
                    // A framework's root marker (`angular.json`) created or deleted: its
                    // templates gain or lose their mode.
                    if batch.created.iter().chain(&batch.removed).any(|p| languages.is_framework_marker(p))
                        || batch.modified.iter().any(|p| languages.is_content_marker(p))
                    {
                        documents.redetect_languages();
                    }
                    record_external_changes(&history, &changed, &batch.removed);
                    // The project's settings file, edited outside the Settings UI (it may be ignored).
                    if let Some(file) = &settings_file
                        && changed.iter().chain(&batch.removed).chain(&batch.ignored).any(|p| p == file)
                        && let Some(host) = host.upgrade()
                    {
                        crate::ops::project::project_settings_file_changed(&host, &root);
                    }
                    // A repository was cloned / initialised / removed below the project:
                    // its `.git/HEAD` appeared or went. A linked worktree's `.git` is a
                    // plain gitfile, and that file is the only marker written inside the
                    // worktree itself, so the `.git` path counts too.
                    let known = repos.read().roots();
                    let mut git_dirs = changed.iter().chain(&batch.removed).chain(&batch.vcs).any(|p| {
                        let dir = if p.ends_with(".git/HEAD") {
                            p.parent().and_then(Path::parent)
                        } else if p.ends_with(".git") {
                            p.parent()
                        } else {
                            None
                        };
                        let Some(dir) = dir else { return false };
                        known.iter().any(|r| r == dir) != p.exists()
                    });
                    // A linked worktree was registered or unregistered in the main
                    // gitdir: `git worktree add` / `remove` creates or deletes
                    // `.git/worktrees/<name>`.
                    git_dirs |= batch.vcs.iter().any(|p| {
                        let rest: Vec<_> = p
                            .components()
                            .skip_while(|c| c.as_os_str() != ".git")
                            .skip(1)
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect();
                        matches!(rest.as_slice(), [first, ..] if first == "worktrees" && rest.len() <= 2)
                    });
                    // `git worktree add` writes the worktree's gitfile before its gitdir's
                    // `HEAD`: a rescan in between finds no repository there yet.
                    git_dirs |= batch.vcs.iter().any(|p| {
                        let Some(gitdir) = p.parent().filter(|_| p.ends_with("HEAD")) else { return false };
                        if !gitdir.parent().is_some_and(|d| d.ends_with(".git/worktrees")) {
                            return false;
                        }
                        let worktree = std::fs::read_to_string(gitdir.join("gitdir"))
                            .and_then(|gitfile| dunce::canonicalize(gitdir.join(gitfile.trim())));
                        worktree.ok().as_deref().and_then(Path::parent).is_some_and(|dir| {
                            !known.iter().any(|r| r == dir) && repository_searched(&root, dir, &settings.effective())
                        })
                    });
                    // A repository folder moved or restored into the project.
                    git_dirs |= batch.created.iter().any(|p| p.join(".git").exists());
                    // A repository folder or symlink removed from the project.
                    git_dirs |= batch.removed.iter().any(|p| known.iter().any(|r| r == p || r.starts_with(p)));
                    // Build files, conventional folders, or linked Git worktrees changed: re-detect roots.
                    let touched = changed.iter().chain(&batch.removed).filter_map(|p| p.strip_prefix(&root).ok());
                    let touched: Vec<&Path> = touched.collect();
                    let build_roots_changed = touched.iter().copied().any(ide_workspace::roots::affects_roots);
                    if build_roots_changed
                        || touched.iter().any(|p| *p == Path::new(ide_workspace::workspace::FILE))
                    {
                        exclusions_epoch.fetch_add(1, Ordering::AcqRel);
                    }
                    let removed_worktree = !batch.removed.is_empty()
                        && detected_roots.read().iter().any(|r| {
                            r.is_detected_worktree() && batch.removed.iter().any(|p| *p == root.join(&r.path))
                        });
                    if build_roots_changed || git_dirs || removed_worktree {
                        let fresh = ide_workspace::roots::detect(&root);
                        if *detected_roots.read() != fresh {
                            let effective = settings.effective();
                            let members = member_excludes.read();
                            let mut fresh_excludes = exclude_globs(
                                &root,
                                &effective,
                                &fresh,
                                &members,
                            );
                            fresh_excludes.extend(internal_excludes.iter().cloned());
                            if let Some(watcher) = watcher_weak.get().and_then(std::sync::Weak::upgrade) {
                                watcher.set_excludes(&fresh_excludes);
                            }
                            drop(members);
                            *detected_roots.write() = fresh;
                            sink.emit(IdeEvent::ProjectRootsChanged { root: root.clone().into() });
                        }
                    }
                    if git_dirs {
                        scan_repositories(
                            &root,
                            &repos,
                            git_metadata.as_deref(),
                            &settings,
                            &sink,
                            trusted.load(Ordering::Acquire),
                            &repos_retried,
                        );
                    }
                    let vcs: Vec<PathBuf> = batch.vcs.iter().filter(|p| vcs_path_changed(p)).cloned().collect();
                    let touched = [&changed[..], &batch.removed, &batch.ignored, &vcs].concat();
                    forget_blames(repos.read().all(), &touched);
                    emit_mailmap_changed(&sink, repos.read().all(), &touched, git_metadata.as_deref(), &root);
                    if git_dirs {
                        sink.emit(IdeEvent::VcsChanged { root: root.clone().into() });
                    } else if !vcs.is_empty() {
                        emit_vcs_changed(&sink, &root, repos.read().all(), &vcs);
                    }
                    // A working copy appeared below the project (or went): its marker is the signal.
                    if !markers.is_empty() && trusted.load(Ordering::Acquire) {
                        let known: Vec<PathBuf> = backends.read().iter().map(|b| b.root().to_path_buf()).collect();
                        let mut folders: HashSet<&Path> = HashSet::new();
                        for p in &batch.created {
                            let is_marker = p.file_name().is_some_and(|n| markers.iter().any(|m| n == m.as_str()));
                            folders.extend(if !is_marker && p.is_dir() { Some(p.as_path()) } else { p.parent() });
                        }
                        let fresh: Vec<PathBuf> = folders
                            .iter()
                            .filter(|d| !known.iter().any(|r| r == *d) && markers.iter().any(|m| d.join(m).exists()))
                            .filter(|d| unresolved_markers.lock().get(**d) != Some(&marker_time(d, &markers)))
                            .map(|d| d.to_path_buf())
                            .collect();
                        let gone = batch.removed.iter().any(|p| known.iter().any(|r| r.starts_with(p)));
                        if !fresh.is_empty() || gone {
                            let (backends, providers, lock, trust) =
                                (backends.clone(), vcs_providers.clone(), backend_scan.clone(), trusted.clone());
                            let (unresolved, markers) = (unresolved_markers.clone(), markers.clone());
                            let (root, settings, sink) = (root.clone(), settings.clone(), sink.clone());
                            let rescan = move || {
                                let scan = BackendScan {
                                    backends: &backends,
                                    providers: &providers,
                                    lock: &lock,
                                    trusted: &trust,
                                };
                                scan.run(&root, &settings, &sink);
                                let known: Vec<PathBuf> =
                                    backends.read().iter().map(|b| b.root().to_path_buf()).collect();
                                let mut unresolved = unresolved.lock();
                                for d in fresh.into_iter().filter(|d| !known.contains(d)) {
                                    let time = marker_time(&d, &markers);
                                    unresolved.insert(d, time);
                                }
                            };
                            if let Err(e) = std::thread::Builder::new().name("openidea-vcs-roots".into()).spawn(rescan)
                            {
                                tracing::warn!("looking for working copies again: {e}");
                            }
                        }
                    }
                    // A watch limit hit after startup: surface it once.
                    if !notify_watch_exhausted.load(Ordering::Relaxed)
                        && let Some(msg) =
                            watcher_weak.get().and_then(std::sync::Weak::upgrade).and_then(|w| w.unwatched_reason())
                    {
                        sink.emit(IdeEvent::Notify {
                            level: ide_core::event::NotifyLevel::Warning,
                            title: "External file changes sync may be slow".into(),
                            body: Some(msg),
                        });
                        notify_watch_exhausted.store(true, Ordering::Relaxed);
                    }
                }),
            )?
        };
        let watcher = Arc::new(watcher);
        let _ = watcher_weak.set(Arc::downgrade(&watcher));
        if let Some(reason) = watcher.polling() {
            sink.emit(IdeEvent::Notify {
                level: ide_core::event::NotifyLevel::Warning,
                title: "External file changes sync may be slow".into(),
                body: Some(reason.into()),
            });
        }
        // A watch can also be refused part-way through the synchronous startup walk.
        if let Some(reason) = watcher.unwatched_reason() {
            sink.emit(IdeEvent::Notify {
                level: ide_core::event::NotifyLevel::Warning,
                title: "External file changes sync may be slow".into(),
                body: Some(reason),
            });
            notify_watch_exhausted.store(true, Ordering::Relaxed);
        }

        // Scratch files live outside the project; watch them too so open editors follow changes there.
        let scratch_watcher = {
            let dir = self.data_dir.join("scratches");
            let documents = documents.clone();
            std::fs::create_dir_all(&dir).ok().and_then(|()| {
                Watcher::start(
                    &dir,
                    Vec::new(),
                    sink.clone(),
                    Box::new(move |batch| {
                        let changed: Vec<PathBuf> = batch.created.iter().chain(&batch.modified).cloned().collect();
                        documents.on_disk_changed(&changed);
                        if let Some(scope) = &batch.rescan {
                            documents.on_events_dropped(|path| scope.covers_file(path));
                        }
                    }),
                )
                .map_err(|e| tracing::warn!("scratches watcher: {e}"))
                .ok()
            })
        };

        let content_watchers = extra_roots
            .iter()
            .filter_map(|r| {
                let globs = root_globs(&settings.effective(), &member_excludes.read(), r);
                let w = content_root_watcher(
                    r,
                    globs.as_deref().unwrap_or(&excludes),
                    &sink,
                    &documents,
                    &history,
                    &repos,
                )?;
                Some((r.clone(), w))
            })
            .collect();

        // The source keeps its documents until fallible destination setup finishes.
        self.close_project_for_switch(window, &mut carried);
        self.wait_detached_closes_for(&root);
        if trusted.load(Ordering::Acquire) {
            self.environment.direnv_opened(&root, &sink);
        }
        {
            let (root, repos, settings, sink) = (root.clone(), repos.clone(), settings.clone(), sink.clone());
            let (git_metadata, backends, providers, trust) =
                (git_metadata.clone(), backends.clone(), vcs_providers.clone(), trusted.clone());
            let (scan, retried) = (backend_scan.clone(), repos_retried.clone());
            let trusted = trusted.load(Ordering::Acquire);
            if let Err(error) = std::thread::Builder::new().name("openidea-vcs-roots".into()).spawn(move || {
                scan_repositories(&root, &repos, git_metadata.as_deref(), &settings, &sink, trusted, &retried);
                let backend_scan =
                    BackendScan { backends: &backends, providers: &providers, lock: &scan, trusted: &trust };
                backend_scan.run(&root, &settings, &sink);
            }) {
                tracing::warn!(%error, "cannot start repository scan");
            }
        }
        tracing::info!("opened {} in window {window} in {} ms", root.display(), started.elapsed().as_millis());

        let closed = CancellationToken::new();
        let project = Arc::new(Project {
            trusted,
            unwatched_sync: closed.child_token(),
            closed,
            root,
            sink,
            views,
            languages,
            settings,
            documents,
            history,
            repos,
            backends,
            vcs_providers,
            backend_scan,
            repos_retried,
            unresolved_markers,
            external_log_repos: RwLock::default(),
            detected_roots,
            member_excludes,
            internal_dirs,
            framework_roots,
            member_trust: RwLock::new(initial_member_trust),
            cache_dir: self.local_data_dir.join("cache").join(&project_key),
            watcher,
            content_watchers: Mutex::new(content_watchers),
            _scratch_watcher: scratch_watcher,
            git_metadata,
            vcs_status_flight,
            excluded_dirs: Mutex::default(),
            exclusions_epoch,
            revision_documents,
            files_events_active,
            light: false,
        });
        project.revision_documents.bind(&project);
        self.insert_project(window, project.clone());
        let carried_untitled = Some(restore_untitled(&project, carried));
        project.start_unwatched_document_sync(&self.runtime);
        if project.is_trusted() {
            let p = project.clone();
            self.runtime.spawn_blocking(move || {
                crate::github_auth::apply_to_project(&p);
            });
        }
        Ok(OpenedProject { project, carried_untitled })
    }
}

impl Host {
    /// Opens `window` for editing loose files (LightEdit), `file` first: documents
    /// with syntax highlighting, saving and Local History over the global settings,
    /// without an index, repositories or project settings. A
    /// window already in LightEdit keeps its session; only its watchers grow.
    pub fn open_light(&self, window: &str, file: &Path) -> IdeResult<Arc<Project>> {
        self.open_light_with_untitled(window, Some(file)).map(|result| result.project)
    }

    /// LightEdit without a file (a welcome window's File › New File): rooted
    /// at the user's home folder, watching nothing until a buffer is saved
    /// into a real folder ([`Project::watch_light_dir`]).
    pub fn open_light_empty(&self, window: &str) -> IdeResult<Arc<Project>> {
        self.open_light_with_untitled(window, None).map(|result| result.project)
    }

    pub fn open_light_with_untitled(&self, window: &str, file: Option<&Path>) -> IdeResult<OpenedProject> {
        if let Some(file) = file {
            let file = dunce::canonicalize(file)?;
            if file.is_dir() {
                return Err(IdeError::invalid(format!("{} is a folder", file.display())));
            }
            let dir = file.parent().ok_or_else(|| IdeError::invalid("no parent folder"))?;
            return self.open_light_in(window, dir.to_path_buf(), Some(dir));
        }
        let dir = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
        self.open_light_in(window, dir, None)
    }

    fn open_light_in(&self, window: &str, dir: PathBuf, watch_dir: Option<&Path>) -> IdeResult<OpenedProject> {
        let opening = self.opening(window);
        let _opening = opening.lock();
        if let Ok(current) = self.project(window)
            && current.light
        {
            if let Some(dir) = watch_dir {
                current.watch_light_dir(dir);
            }
            return Ok(OpenedProject { project: current, carried_untitled: None });
        }
        if let Some(dir) = watch_dir {
            self.wait_detached_closes_for(dir);
        }
        let (views, sink, revision_documents) = self.project_sink(window);
        let settings = Arc::new(SettingsStore::load(&self.config_dir, None));
        let effective = settings.effective();
        let languages = Arc::new(self.languages.fork());
        languages.set_file_types(FileTypes::from_settings(&effective.files, None));
        let documents = documents(&sink, &languages, None, &FrameworkRoots::default());
        documents.set_file_defaults(ide_workspace::FileDefaults::from_settings(&effective, None));
        let history = Arc::new(LocalHistory::open(&self.data_dir.join("history"), &dir)?);
        history.set_retention(history_retention(&effective));
        documents.add_observer(Arc::new(HistoryObserver::new(history.clone())));
        let watcher = match watch_dir {
            Some(dir) => light_watcher(dir, &sink, &documents, &history)?,
            // A quiet private folder stands in until the first save brings a
            // real folder in.
            None => {
                let idle = self.local_data_dir.join("light-edit");
                std::fs::create_dir_all(&idle)?;
                light_watcher(&idle, &sink, &documents, &history)?
            }
        };
        let project_key = project_key(&dir);
        let closed = CancellationToken::new();
        let trusted = Arc::new(AtomicBool::new(false));
        let project = Arc::new(Project {
            trusted,
            unwatched_sync: closed.child_token(),
            closed,
            sink,
            views,
            languages,
            settings,
            documents,
            history,
            repos: Arc::default(),
            backends: Arc::default(),
            vcs_providers: Arc::new([]),
            backend_scan: Arc::default(),
            repos_retried: Arc::default(),
            unresolved_markers: Arc::default(),
            external_log_repos: RwLock::default(),
            detected_roots: Arc::default(),
            member_excludes: Arc::default(),
            internal_dirs: host_internal_dirs(&self.config_dir, &self.data_dir, &self.local_data_dir),
            framework_roots: Arc::default(),
            member_trust: RwLock::default(),
            cache_dir: self.local_data_dir.join("cache").join(&project_key),
            watcher: Arc::new(watcher),
            content_watchers: Mutex::new(Vec::new()),
            _scratch_watcher: None,
            git_metadata: None,
            vcs_status_flight: Arc::default(),
            excluded_dirs: Mutex::default(),
            exclusions_epoch: Arc::default(),
            revision_documents,
            files_events_active: Arc::new(AtomicBool::new(false)),
            light: true,
            root: dir,
        });
        project.revision_documents.bind(&project);
        tracing::info!("window {window} edits {} without a project", project.root.display());
        let mut carried = Vec::new();
        self.close_project_for_switch(window, &mut carried);
        if let Some(dir) = watch_dir {
            self.wait_detached_closes_for(dir);
        }
        self.insert_project(window, project.clone());
        let carried_untitled = Some(restore_untitled(&project, carried));
        Ok(OpenedProject { project, carried_untitled })
    }
}

/// Why a tool that writes or runs refuses a project the user hasn't trusted.
pub(crate) const RESTRICTED_MODE: &str = "Project is in Restricted Mode. Trust the project to enable execution.";

impl Project {
    pub fn is_trusted(&self) -> bool {
        self.trusted.load(Ordering::Acquire)
    }

    pub fn require_trust(&self) -> IdeResult<()> {
        if self.is_trusted() { Ok(()) } else { Err(IdeError::unavailable(RESTRICTED_MODE)) }
    }

    fn is_covered_by_watchers(&self, path: &Path) -> bool {
        self.watcher.covers_file(path)
            || self.content_watchers.lock().iter().any(|(_, w)| w.covers_file(path))
            || self._scratch_watcher.as_ref().is_some_and(|w| w.covers_file(path))
    }

    fn is_covered_by_watchers_nonblocking(&self, path: &Path) -> bool {
        self.watcher.covers_file(path)
            || self.content_watchers.try_lock().is_some_and(|w| w.iter().any(|(_, w)| w.covers_file(path)))
            || self._scratch_watcher.as_ref().is_some_and(|w| w.covers_file(path))
    }

        /// The project watcher cannot see every open file (for example, dependency sources
    /// outside its roots or generated sources in excluded build folders). Check only
    /// those open documents on a blocking worker, rather than scanning those directories.
    fn start_unwatched_document_sync(self: &Arc<Self>, runtime: &tokio::runtime::Handle) {
        let project = Arc::downgrade(self);
        let stop = self.unwatched_sync.clone();
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                let Some(project_arc) = project.upgrade() else { break };
                if stop.is_cancelled() {
                    break;
                }
                if !project_arc
                    .documents
                    .has_unwatched_documents(|path| project_arc.is_covered_by_watchers_nonblocking(path))
                {
                    continue;
                }
                let stop_blocking = stop.clone();
                if tokio::task::spawn_blocking(move || {
                    if stop_blocking.is_cancelled() {
                        return false;
                    }
                    project_arc.documents.sync_unwatched_from_disk(|path| project_arc.is_covered_by_watchers(path));
                    true
                })
                .await
                .ok()
                    != Some(true)
                {
                    break;
                }
            }
        });
    }

    /// Bumps per-project scan singleflight epochs so subsequent calls do not join an older
    /// in-flight scan started before a settings, workspace, or repository change.
    pub(crate) fn invalidate_scans(&self) {
        self.exclusions_epoch.fetch_add(1, Ordering::AcqRel);
        self.vcs_status_flight.invalidate();
    }

    /// LightEdit: follow external changes to the files of `dir` (its own entries only).
    pub fn watch_light_dir(&self, dir: &Path) {
        if !self.light {
            return;
        }
        let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut watchers = self.content_watchers.lock();
        if dir == self.root || watchers.iter().any(|(p, _)| *p == dir) {
            return;
        }
        match light_watcher(&dir, &self.sink, &self.documents, &self.history) {
            Ok(w) => watchers.push((dir, w)),
            Err(e) => tracing::warn!("watching {}: {e}", dir.display()),
        }
    }
}

/// The documents of a project whose languages and UI modes `languages` detects,
/// looking for frameworks' root markers up to the root holding the file, as language
/// servers do: `root` or the deepest of `roots` (anywhere for loose files).
fn documents(
    sink: &SharedSink,
    languages: &Arc<LanguageRegistry>,
    root: Option<&Path>,
    roots: &FrameworkRoots,
) -> Arc<Documents> {
    let (detect, modes, root, roots) =
        (languages.clone(), languages.clone(), root.map(Path::to_path_buf), roots.clone());
    Arc::new(
        Documents::new(sink.clone(), Box::new(move |p: &Path, first: Option<&str>| detect.detect(p, first)))
            .with_ui_mode_detection(Box::new(move |p: &Path, lang: &LanguageId| {
                let root = root.as_deref().map(|root| framework_root(root, &roots.read(), p));
                modes.framework_ui_mode(lang, p, root.as_deref())
            })),
    )
}

type FrameworkRoots = Arc<RwLock<Vec<PathBuf>>>;

/// The root whose frameworks `path` belongs to: the project folder when it holds the file, else
/// the outermost of `roots` holding it (a workspace project beside the project folder), so the
/// marker search never stops below a marker it found before.
fn framework_root(root: &Path, roots: &[PathBuf], path: &Path) -> PathBuf {
    if path.starts_with(root) {
        return root.to_path_buf();
    }
    roots
        .iter()
        .filter(|r| path.starts_with(r))
        .min_by_key(|r| r.components().count())
        .map_or_else(|| root.to_path_buf(), PathBuf::clone)
}

fn light_watcher(
    dir: &Path,
    sink: &SharedSink,
    documents: &Arc<Documents>,
    history: &Arc<LocalHistory>,
) -> IdeResult<Watcher> {
    let (documents, history) = (documents.clone(), history.clone());
    Watcher::start_with(
        dir,
        Vec::new(),
        sink.clone(),
        Box::new(move |batch| {
            let changed: Vec<PathBuf> = batch.created.iter().chain(&batch.modified).cloned().collect();
            documents.on_disk_changed(&changed);
            if let Some(scope) = &batch.rescan {
                documents.on_events_dropped(|path| scope.covers_file(path));
            }
            record_external_changes(&history, &changed, &batch.removed);
        }),
        ide_vfs::WatchMode::Flat,
    )
}

/// Looks for repositories nested below the project (and the one containing it);
/// emits `VcsChanged` when the set of roots changed, or once after `retried` was set.
#[allow(clippy::too_many_arguments)]
fn scan_repositories(
    root: &Path,
    repos: &RwLock<Repos>,
    git_metadata: Option<&ide_vcs::MetadataWatch>,
    settings: &SettingsStore,
    sink: &SharedSink,
    trusted: bool,
    retried: &AtomicBool,
) {
    match discover_repositories(root, settings, trusted) {
        Ok(found) => {
            // A Retry dropped repositories without updating the metadata watches.
            let retried = retried.swap(false, Ordering::AcqRel);
            if retried || found.roots() != repos.read().roots() {
                if let Some(watch) = git_metadata {
                    // Restricted Mode decides which mailmaps the watch follows.
                    for repo in found.all() {
                        repo.set_execution_allowed(trusted);
                    }
                    watch.set_repos(found.all(), root);
                }
                *repos.write() = found;
                sink.emit(IdeEvent::VcsChanged { root: root.to_path_buf().into() });
            }
        }
        Err(e) => tracing::warn!("looking for git repositories: {e}"),
    }
}

/// The repository containing `root` and those nested below it or below a content root,
/// with the project's Directory Mappings applied.
/// The project-open scan and the watcher's rescan share these skip rules.
fn discover_repositories(root: &Path, settings: &SettingsStore, trusted: bool) -> IdeResult<Repos> {
    let settings = settings.effective();
    // Git integration off: the project has no repositories, so nothing runs git for it.
    if !settings.vcs.git.enabled {
        return Ok(Repos::default());
    }
    let found = detect_repositories(root, &settings, trusted)?;
    let mappings = &settings.vcs.mappings;
    if mappings.is_empty() {
        return Ok(found);
    }
    let resolve = |list: &[String]| -> Vec<PathBuf> { list.iter().map(|p| VcsMappings::resolve(root, p)).collect() };
    Ok(found.mapped(&resolve(&mappings.excluded), &resolve(&mappings.added), root))
}

fn detect_repositories(
    root: &Path,
    settings: &ide_core::settings::Settings,
    trusted: bool,
) -> IdeResult<Repos> {
    let mut roots = vec![root.to_path_buf()];
    roots.extend(content_roots(settings, root, trusted));
    Repos::discover_roots(&roots, &repository_scan_skips(root, settings))
}

/// Folders the search for nested repositories leaves out, besides hidden and dependency ones:
/// the ignored names and the folders marked Excluded in the project at `root`.
fn repository_scan_skips(root: &Path, settings: &ide_core::settings::Settings) -> impl Fn(&Path) -> bool {
    let ignored = settings.ignored_names();
    let excluded: Vec<PathBuf> = ProjectRoots::compute(Vec::new(), &settings.project_structure)
        .roots
        .into_iter()
        .filter(|r| r.kind == ide_workspace::RootKind::Excluded && !r.path.is_empty())
        .map(|r| root.join(r.path))
        .collect();
    move |p: &Path| {
        excluded.iter().any(|e| e == p)
            || p.file_name().is_some_and(|n| {
                let name = n.to_string_lossy();
                ignored.is_ignored_name(&name)
            })
    }
}

/// Whether a scan of the project at `root` would look for a repository at `dir` and keep it.
fn repository_searched(root: &Path, dir: &Path, settings: &ide_core::settings::Settings) -> bool {
    settings.vcs.git.enabled
        && !repository_excluded(root, dir, &settings.vcs.mappings)
        && Repos::searched(root, dir, &repository_scan_skips(root, settings))
}

fn repository_excluded(project_root: &Path, repo_root: &Path, mappings: &VcsMappings) -> bool {
    let repo_canon = dunce::canonicalize(repo_root).ok();
    mappings.excluded.iter().any(|entry| {
        let excluded = VcsMappings::resolve(project_root, entry);
        excluded == repo_root
            || dunce::canonicalize(&excluded)
                .ok()
                .is_some_and(|path| path == repo_root || repo_canon.as_deref() == Some(path.as_path()))
    })
}

/// When `dir`'s working-copy marker last changed.
fn marker_time(dir: &Path, markers: &[String]) -> Option<std::time::SystemTime> {
    markers.iter().find_map(|m| dir.join(m).metadata().and_then(|m| m.modified()).ok())
}

/// Asks `providers` in order about `folder`; the first to answer adds its working copy to
/// `found`, unless one with the same root is there already.
fn ask_providers<'a>(
    folder: &Path,
    providers: impl IntoIterator<Item = &'a Arc<dyn BackendProvider>>,
    found: &mut Vec<Arc<dyn Backend>>,
) {
    for provider in providers {
        match provider.discover(folder) {
            Ok(Some(backend)) => {
                if !found.iter().any(|b| b.root() == backend.root()) {
                    found.push(backend);
                }
                return;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("looking for a working copy in {}: {e}", folder.display()),
        }
    }
}

/// The working copy among `backends` that `path` belongs to ([`Project::backend_of`]): the
/// deepest one holding it, unless a Git repository at or below its root holds the path.
pub(crate) fn backend_for<'a>(
    backends: &'a [Arc<dyn Backend>],
    repos: &Repos,
    path: &Path,
) -> Option<&'a Arc<dyn Backend>> {
    let backend =
        backends.iter().filter(|b| path.starts_with(b.root())).max_by_key(|b| b.root().components().count())?;
    let nested_git = repos.for_path(path).is_some_and(|r| r.root().starts_with(backend.root()));
    (!nested_git).then_some(backend)
}

/// What a scan of the non-Git working copies works on: the list it replaces, the providers
/// asked, the lock that serialises scans and the project's trust, read under that lock.
struct BackendScan<'a> {
    backends: &'a RwLock<Vec<Arc<dyn Backend>>>,
    providers: &'a [Arc<dyn BackendProvider>],
    lock: &'a Mutex<()>,
    trusted: &'a AtomicBool,
}

impl BackendScan<'_> {
    /// Asks the providers for the working copies holding the project root and its content
    /// roots; emits `VcsChanged` when the set changed. An untrusted project gets none and runs
    /// nothing.
    fn run(&self, root: &Path, settings: &SettingsStore, sink: &SharedSink) {
        let _scan = self.lock.lock();
        let trusted = self.trusted.load(Ordering::Acquire);
        let mut found: Vec<Arc<dyn Backend>> = Vec::new();
        if trusted && !self.providers.is_empty() {
            let settings = settings.effective();
            let mut folders = vec![root.to_path_buf()];
            folders.extend(content_roots(&settings, root, trusted));
            let markers: Vec<&str> = self.providers.iter().filter_map(|p| p.marker()).collect();
            let skip = repository_scan_skips(root, &settings);
            for folder in &folders {
                if !found.iter().any(|b| folder.starts_with(b.root())) {
                    let before = found.len();
                    ask_providers(folder, self.providers, &mut found);
                    let above = found.get(before).is_some_and(|b| b.root() != folder && folder.starts_with(b.root()));
                    if above
                        && (folder.join(".git").exists()
                            || !ide_vcs::marked_folders(folder, &[".git"], &skip).is_empty())
                    {
                        found.truncate(before);
                    }
                }
                if markers.is_empty() {
                    continue;
                }
                for nested in ide_vcs::marked_folders(folder, &markers, &skip) {
                    if found.iter().any(|b| b.root() == nested) {
                        continue;
                    }
                    let marked = self.providers.iter().filter(|p| p.marker().is_some_and(|m| nested.join(m).exists()));
                    ask_providers(&nested, marked, &mut found);
                }
            }
            let mut i = 0;
            while i < found.len() {
                for nested in found[i].nested_roots() {
                    if nested.starts_with(root) && !found.iter().any(|b| b.root() == nested) {
                        ask_providers(&nested, self.providers, &mut found);
                    }
                }
                i += 1;
            }
        }
        let roots =
            |list: &[Arc<dyn Backend>]| list.iter().map(|b| (b.kind(), b.root().to_path_buf())).collect::<Vec<_>>();
        if roots(&found) != roots(&self.backends.read()) {
            *self.backends.write() = found;
            sink.emit(IdeEvent::VcsChanged { root: root.to_path_buf().into() });
        }
    }
}

impl Project {
    /// The repository roots detection finds, before Directory Mappings exclude or add any.
    pub fn detected_repository_roots(&self) -> IdeResult<Vec<PathBuf>> {
        let settings = self.settings.effective();
        Ok(detect_repositories(&self.root, &settings, self.is_trusted())?.roots())
    }

    pub fn refresh_repositories(&self) {
        scan_repositories(
            &self.root,
            &self.repos,
            self.git_metadata.as_deref(),
            &self.settings,
            &self.sink,
            self.is_trusted(),
            &self.repos_retried,
        );
        self.refresh_backends();
    }

    /// Retry for unavailable repositories: drops the linked worktrees Git removed and keeps every
    /// other known repository. The roots dropped.
    pub fn retry_repositories(&self) -> Vec<PathBuf> {
        let snapshot = self.repos.read().clone();
        let removed = snapshot.unregistered_worktrees();
        if removed.is_empty() {
            return Vec::new();
        }
        let mapped = !self.settings.effective().vcs.mappings.is_empty();
        let mut repos = self.repos.write();
        let Some(kept) = repos.without(&removed, mapped.then_some(self.root.as_path())) else {
            return Vec::new();
        };
        let roots = kept.roots();
        let dropped = repos.roots().into_iter().filter(|r| !roots.contains(r)).collect();
        *repos = kept;
        drop(repos);
        self.repos_retried.store(true, Ordering::Release);
        self.sink.emit(IdeEvent::VcsChanged { root: self.root.clone().into() });
        dropped
    }

    /// Looks for the non-Git working copies again: they are found in a trusted project only,
    /// so trusting it (or restricting it) changes the answer.
    pub fn refresh_backends(&self) {
        self.unresolved_markers.lock().clear();
        let scan = BackendScan {
            backends: &self.backends,
            providers: &self.vcs_providers,
            lock: &self.backend_scan,
            trusted: &self.trusted,
        };
        scan.run(&self.root, &self.settings, &self.sink);
    }

    /// Tells the UI that what version control reports changed without a file event.
    pub fn vcs_changed(&self) {
        self.sink.emit(IdeEvent::VcsChanged { root: self.root.clone().into() });
    }

    /// The project's non-Git working copies; none while it is in Restricted Mode.
    pub fn backends(&self) -> Vec<Arc<dyn Backend>> {
        if !self.is_trusted() {
            return Vec::new();
        }
        let repos = self.repos.read();
        self.backends.read().iter().filter(|b| repos.at_root(b.root()).is_none()).cloned().collect()
    }

    /// The non-Git working copy `path` belongs to: the deepest one holding it, unless a Git
    /// repository at or below that working copy's root holds the path.
    pub fn backend_of(&self, path: &Path) -> Option<Arc<dyn Backend>> {
        backend_for(&self.backends(), &self.repos.read(), path).cloned()
    }

    /// The non-Git working copy rooted at `at`; without `at`, the first one of a project that
    /// has no Git repository.
    pub fn backend_at(&self, at: Option<&Path>) -> Option<Arc<dyn Backend>> {
        match at {
            Some(root) => self.backends().into_iter().find(|b| b.root() == root),
            None if self.repos.read().is_empty() => self.backends().into_iter().next(),
            None => None,
        }
    }

    /// Settings › Version Control › Git › Enable Git integration (effective value).
    pub fn git_enabled(&self) -> bool {
        self.settings.read_effective(|s| s.vcs.git.enabled)
    }

    /// Settings › Version Control › Git › Path to Git executable, this project's value (its own
    /// layer over the global one); `None` when it is empty or the project is not trusted.
    pub fn git_executable(&self) -> Option<PathBuf> {
        let git = self.settings.read_effective(|s| s.vcs.git.executable.trim().to_owned());
        (self.is_trusted() && !git.is_empty()).then(|| PathBuf::from(git))
    }

    /// The project's git repositories.
    pub fn repos(&self) -> Repos {
        let repos = self.repos.read().clone();
        let trusted = self.is_trusted();
        let git = self.git_executable();
        for repo in repos.all() {
            repo.set_execution_allowed(trusted);
            repo.set_git_executable(git.as_deref());
        }
        repos
    }

    /// Runs `f` with the repository whose root is `at`, the project's primary repository
    /// when `None`; fails when there is none.
    pub fn with_repo_at<T>(&self, at: Option<&Path>, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        let repos = self.repos();
        match at {
            Some(root) => match repos.at_root(root) {
                Some(repo) => self.run_in(repo, f),
                None => {
                    Err(IdeError::unavailable(format!("{} is not a git repository of the project", root.display())))
                }
            },
            None => match repos.primary() {
                Some(repo) => self.run_in(repo, f),
                None => Err(IdeError::unavailable("project is not a git repository")),
            },
        }
    }

    pub fn open_external_log(&self, path: &Path) -> IdeResult<PathBuf> {
        let root = dunce::canonicalize(path)?;
        let repo = Repo::discover(&root)?.ok_or_else(|| IdeError::unavailable("folder is not a Git worktree"))?;
        let root = repo.root().to_path_buf();
        repo.set_execution_allowed(false);
        let mut external = self.external_log_repos.write();
        if !external.iter().any(|r| r.root() == root) {
            external.push(Arc::new(repo));
        }
        Ok(root)
    }

    /// Log read operations may also use an explicitly opened external worktree.
    pub fn with_log_repo_at<T>(&self, at: Option<&Path>, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        if let Some(path) = at
            && self.repos().at_root(path).is_none()
        {
            let repo = self
                .external_log_repos
                .read()
                .iter()
                .find(|r| r.root() == path)
                .cloned()
                .ok_or_else(|| IdeError::unavailable("external Git log is not open"))?;
            return f(&repo);
        }
        self.with_repo_at(at, f)
    }

    pub fn with_log_repo_of<T>(&self, path: &Path, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        if self.repos().for_path(path).is_some() {
            return self.with_repo_of(path, f);
        }
        let repo = self
            .external_log_repos
            .read()
            .iter()
            .filter(|r| path.starts_with(r.root()))
            .max_by_key(|r| r.root().components().count())
            .cloned()
            .ok_or_else(|| IdeError::unavailable("path is not in an open Git log"))?;
        f(&repo)
    }

    /// Runs `f` with the repository `path` (a file or folder) belongs to.
    pub fn with_repo_of<T>(&self, path: &Path, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        match self.repos().for_path(path) {
            Some(repo) => self.run_in(repo, f),
            None => Err(IdeError::unavailable(format!("{} is not in a git repository", path.display()))),
        }
    }

    /// Runs `f` with the backend `path` belongs to: its non-Git working copy, else its Git
    /// repository.
    pub fn with_backend_of<T>(&self, path: &Path, f: impl FnOnce(&dyn Backend) -> IdeResult<T>) -> IdeResult<T> {
        if let Some(backend) = self.backend_of(path) {
            return f(backend.as_ref());
        }
        self.with_repo_of(path, |r| f(r as &dyn Backend))
    }

    /// Read-only editor commands can use the worktree reached through a project symlink
    /// without registering it for status, staging or other repository operations.
    pub(crate) fn with_editor_backend_of<T>(
        &self,
        path: &Path,
        f: impl FnOnce(&dyn Backend, &Path) -> IdeResult<T>,
    ) -> IdeResult<T> {
        let Some(target) = self.linked_file_target(path) else {
            return self.with_backend_of(path, |backend| f(backend, path));
        };
        let unavailable = || IdeError::unavailable(format!("{} is not in a git repository", path.display()));
        if !self.git_enabled() {
            let backend = self.backend_of(path).ok_or_else(unavailable)?;
            return f(backend.as_ref(), path);
        }
        let Some(repo) = self.linked_editor_repo(path, &target)? else {
            return self.with_backend_of(path, |backend| f(backend, path));
        };
        f(repo.as_ref(), &target)
    }

    pub(crate) fn linked_file_has_history(&self, path: &Path) -> IdeResult<bool> {
        if !self.git_enabled() {
            return Ok(false);
        }
        let Some(target) = self.linked_file_target(path) else {
            return Ok(false);
        };
        let Some(repo) = self.linked_editor_repo(path, &target)? else {
            return Ok(false);
        };
        Ok(repo.file_mode_at(&target, None)?.is_some_and(|mode| mode.starts_with("100")))
    }

    fn linked_editor_repo(&self, path: &Path, target: &Path) -> IdeResult<Option<Arc<Repo>>> {
        let Some(repo) = Repo::discover(target)? else {
            return Ok(None);
        };
        let mappings = self.settings.read_effective(|settings| settings.vcs.mappings.clone());
        if repository_excluded(&self.root, repo.root(), &mappings) {
            return Err(IdeError::unavailable(format!("{} is not in a git repository", path.display())));
        }
        Ok(Some(self.repos().at_root(repo.root()).cloned().unwrap_or_else(|| Arc::new(repo))))
    }

    /// Resolves a file reached through a symlink that is not already directly owned by a
    /// registered Git repository under one of the workspace project folders.
    pub(crate) fn linked_file_target(&self, path: &Path) -> Option<PathBuf> {
        let project_root = self.root_of(path);
        let relative = path.strip_prefix(&project_root).ok()?;
        if relative.components().any(|component| !matches!(component, std::path::Component::Normal(_))) {
            return None;
        }
        let target = dunce::canonicalize(path).ok()?;
        if target == path || !target.is_file() {
            return None;
        }
        let stop = self
            .repos()
            .for_path(path)
            .filter(|repo| path.starts_with(repo.root()))
            .map(|repo| repo.root().to_path_buf())
            .unwrap_or(project_root);
        path.ancestors()
            .take_while(|ancestor| *ancestor != stop.as_path())
            .any(|ancestor| ancestor.symlink_metadata().is_ok_and(|metadata| metadata.is_symlink()))
            .then_some(target)
    }

    fn run_in<T>(&self, repo: &Repo, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        let settings = self.settings.effective();
        repo.set_ignored_names(settings.ignored_names());
        repo.set_cli_status(settings.vcs.git.cli_status);
        repo.set_automatic_shelf(
            (settings.vcs.git.save_changes_policy == ide_core::workflow_settings::GitSaveChangesPolicy::Shelve)
                .then(|| ide_core::project_dir::path(&self.root, "shelf")),
            (!settings.vcs.git.staging_area).then(|| self.root.clone()),
        );
        f(repo)
    }

    /// `with_repo_at` through the backend-agnostic Changes-view surface.
    pub fn with_backend_at<T>(&self, at: Option<&Path>, f: impl FnOnce(&dyn Backend) -> IdeResult<T>) -> IdeResult<T> {
        if let Some(backend) = self.backend_at(at) {
            return f(backend.as_ref());
        }
        self.with_repo_at(at, |r| f(r as &dyn Backend))
    }

    /// `with_log_repo_at` through the backend-agnostic Changes-view surface.
    pub fn with_log_backend_at<T>(
        &self,
        at: Option<&Path>,
        f: impl FnOnce(&dyn Backend) -> IdeResult<T>,
    ) -> IdeResult<T> {
        if let Some(backend) = self.backend_at(at) {
            return f(backend.as_ref());
        }
        self.with_log_repo_at(at, |r| f(r as &dyn Backend))
    }

    /// `with_log_repo_of` through the backend-agnostic Changes-view surface.
    pub fn with_log_backend_of<T>(&self, path: &Path, f: impl FnOnce(&dyn Backend) -> IdeResult<T>) -> IdeResult<T> {
        if let Some(backend) = self.backend_of(path) {
            return f(backend.as_ref());
        }
        self.with_log_repo_of(path, |r| f(r as &dyn Backend))
    }

    /// `with_repo_recorded` through the backend-agnostic Changes-view surface.
    pub fn with_backend_recorded<T>(
        &self,
        at: Option<&Path>,
        operation: Option<&str>,
        f: impl FnOnce(&dyn Backend) -> IdeResult<T>,
    ) -> IdeResult<T> {
        match self.backend_at(at) {
            Some(backend) => self.backend_recorded(backend.as_ref(), operation, f),
            None => self.with_repo_recorded(at, operation, |r| f(r as &dyn Backend)),
        }
    }

    /// [`Self::with_backend_recorded`] for a working copy already looked up.
    pub fn backend_recorded<T>(
        &self,
        backend: &dyn Backend,
        operation: Option<&str>,
        f: impl FnOnce(&dyn Backend) -> IdeResult<T>,
    ) -> IdeResult<T> {
        self.recorded(operation, || backend.status(), || f(backend))
    }

    /// Runs `f` with the project's primary git repository, or fails when the project is not under git.
    pub fn with_repo<T>(&self, f: impl FnOnce(&Repo) -> IdeResult<T>) -> IdeResult<T> {
        self.with_repo_at(None, f)
    }

    pub(crate) fn with_disk_sync<T>(&self, f: impl FnOnce() -> IdeResult<T>) -> IdeResult<T> {
        let result = f();
        // Failed operations can also leave changed files (for example merge conflicts).
        self.vcs_status_flight.invalidate();
        self.documents.sync_after_disk_change();
        result
    }

    /// Runs a VCS operation that rewrites the working tree (checkout, merge,
    /// rebase, pull, reset, stash, rollback): Local History gets a label and a
    /// snapshot of every locally changed file before, and a label after.
    pub fn with_repo_recorded<T>(
        &self,
        at: Option<&Path>,
        operation: Option<&str>,
        f: impl FnOnce(&Repo) -> IdeResult<T>,
    ) -> IdeResult<T> {
        self.recorded(operation, || self.with_repo_at(at, Backend::status), || self.with_repo_at(at, f))
    }

    /// Runs `run` with the Local History labels and snapshots of [`Self::with_repo_recorded`].
    fn recorded<T>(
        &self,
        operation: Option<&str>,
        changed: impl FnOnce() -> IdeResult<Vec<FileStatus>>,
        run: impl FnOnce() -> IdeResult<T>,
    ) -> IdeResult<T> {
        let Some(name) = operation else { return self.with_disk_sync(run) };
        self.history_label(&format!("Before {name}"));
        if let Ok(changed) = changed() {
            for file in changed.iter().take(HISTORY_BATCH_LIMIT) {
                if let Err(e) = self.history.record_file(&file.path, &format!("Before {name}"), false) {
                    tracing::debug!("local history: {e}");
                }
            }
        }
        let result = self.with_disk_sync(run);
        self.history_label(&format!("After {name}"));
        result
    }

    fn history_label(&self, label: &str) {
        if let Err(e) = self.history.put_label(&self.root, label) {
            tracing::warn!("local history: {e}");
        }
    }

    /// Effective source / test / resource / excluded roots (detected + Project Structure marks).
    pub fn roots(&self) -> ProjectRoots {
        let settings = self.settings.effective();
        let detected = self.detected_roots.read().clone();
        let mut roots = ProjectRoots::compute(detected, &settings.project_structure);
        roots
    }

    /// Cache directory for the project's per-project data.
    pub fn build_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("build")
    }

    /// File masks for Find in Files and inspections.
    pub fn search_excludes(&self) -> Vec<String> {
        self.search_excludes_in(&self.root)
    }

    /// [`Self::search_excludes`] for paths below `dir` (the project folder or a content root),
    /// relative to it: an attached project's own excluded folders apply there, not this project's.
    pub fn search_excludes_in(&self, dir: &Path) -> Vec<String> {
        self.search_excludes_for(dir, &ide_search::SearchScope::Project)
    }

    pub(crate) fn search_excludes_for(&self, dir: &Path, scope: &ide_search::SearchScope) -> Vec<String> {
        let own = self.member_excludes.read().get(dir).cloned();
        let mut out = if let Some(own) = own {
            scope.project_path_masks(dir, &own)
        } else {
            let mut scope = scope;
            if let ide_search::SearchScope::Directory { path } = scope {
                let selected = self.root.join(path);
                let members = self.member_excludes.read();
                if let Some(owner) =
                    members.keys().filter(|r| selected.starts_with(r)).max_by_key(|r| r.components().count())
                {
                    if !owner.starts_with(&self.root) {
                        return Vec::new();
                    }
                    if !dunce::canonicalize(&selected).is_ok_and(|target| target.starts_with(owner)) {
                        scope = &ide_search::SearchScope::Project;
                    }
                }
            }
            let mut folders = self.roots().excluded_globs();
            folders.extend(nested_member_globs(&self.root, &self.member_excludes.read()));
            scope.project_path_masks(&self.root, &folders)
        };
        let settings = self.settings.effective();
        let names =
            settings.files.ignored_names.iter().cloned().chain(settings.project_structure.exclude_file_patterns());
        for name in names {
            let name = name.trim();
            if !name.is_empty() && !name.contains(['/', ',']) {
                out.push(name.to_owned());
                out.push(format!("**/{name}/**"));
            }
        }
        out
    }

    /// `files.exclude`, the ignored names and the effective excluded roots (user-marked and detected).
    pub fn exclude_globs(&self) -> Vec<String> {
        let mut globs = exclude_globs(
            &self.root,
            &self.settings.effective(),
            &self.detected_roots.read(),
            &self.member_excludes.read(),
        );
        globs.extend(internal_exclude_globs(&self.root, &self.internal_dirs));
        globs
    }

    /// [`Self::excluded_dirs`] when nothing they come from has changed.
    pub(crate) fn cached_excluded_dirs(
        &self,
        settings: &ide_core::settings::Settings,
    ) -> Option<(u64, Arc<globset::GlobSet>)> {
        let epoch = self.exclusions_epoch.load(Ordering::Acquire);
        self.excluded_dirs_hit(&*self.excluded_dirs.try_lock()?, epoch, settings)
    }

    fn excluded_dirs_hit(
        &self,
        cached: &Option<ExcludedDirs>,
        epoch: u64,
        settings: &ide_core::settings::Settings,
    ) -> Option<(u64, Arc<globset::GlobSet>)> {
        let c = cached.as_ref()?;
        let current = c.epoch == epoch
            && c.exclude == settings.files.exclude
            && c.ignored == settings.files.ignored_names
            && c.structure == settings.project_structure
            && c.detected == *self.detected_roots.read()
            && c.members == *self.member_excludes.read();
        current.then(|| (c.generation, c.matcher.clone()))
    }

    /// The matcher of [`Self::exclude_globs`] under `settings` (the effective ones), with a
    /// generation that changes only with the globs.
    pub(crate) fn excluded_dirs(&self, settings: &ide_core::settings::Settings) -> (u64, Arc<globset::GlobSet>) {
        let epoch = self.exclusions_epoch.load(Ordering::Acquire);
        let mut cached = self.excluded_dirs.lock();
        if let Some(hit) = self.excluded_dirs_hit(&cached, epoch, settings) {
            return hit;
        }
        let detected = self.detected_roots.read().clone();
        let members = self.member_excludes.read().clone();
        let mut globs = exclude_globs(&self.root, settings, &detected, &members);
        globs.extend(internal_exclude_globs(&self.root, &self.internal_dirs));
        let (generation, matcher) = match cached.take() {
            Some(c) if c.globs == globs => (c.generation, c.matcher),
            c => (c.map_or(0, |c| c.generation + 1), Arc::new(dir_matcher(&globs))),
        };
        *cached = Some(ExcludedDirs {
            epoch,
            exclude: settings.files.exclude.clone(),
            ignored: settings.files.ignored_names.clone(),
            structure: settings.project_structure.clone(),
            detected,
            members,
            globs,
            generation,
            matcher: matcher.clone(),
        });
        (generation, matcher)
    }

    /// The exclude globs below `dir` (the project folder or a content root), relative to it.
    pub fn exclude_globs_in(&self, dir: &Path) -> Vec<String> {
        let mut globs = root_globs(&self.settings.effective(), &self.member_excludes.read(), dir)
            .unwrap_or_else(|| self.exclude_globs());
        for g in internal_exclude_globs(dir, &self.internal_dirs) {
            if !globs.contains(&g) {
                globs.push(g);
            }
        }
        globs
    }

    /// The workspace projects outside this one's folder, which have exclusions of their own.
    pub fn attached_roots(&self) -> Vec<PathBuf> {
        self.member_excludes.read().keys().filter(|r| !r.starts_with(&self.root)).cloned().collect()
    }

    /// Where `path`'s exclusions are matched from: the workspace project outside this one holding
    /// it, else the project folder.
    pub fn root_of(&self, path: &Path) -> PathBuf {
        let members = self.member_excludes.read();
        let outside = members.keys().filter(|r| !r.starts_with(&self.root) && path.starts_with(r));
        let member = outside.max_by_key(|r| r.components().count());
        member.cloned().unwrap_or_else(|| self.root.clone())
    }

    /// Project Structure content roots besides the project folder (existing directories).
    pub fn content_roots(&self) -> Vec<PathBuf> {
        content_roots(&self.settings.effective(), &self.root, self.is_trusted())
    }

    /// Applies Settings › File Types; open documents whose language changed are
    /// re-detected.
    pub fn apply_file_types(&self, settings: &ide_core::settings::Settings) {
        if self.languages.set_file_types(FileTypes::from_settings(&settings.files, Some(&self.root))) {
            self.documents.redetect_languages();
        }
    }

    /// Re-detects project roots and refreshes watcher scopes when they changed.
    pub fn refresh_detected_roots(&self) {
        if self.light {
            return;
        }
        let fresh = ide_workspace::roots::detect(&self.root);
        if *self.detected_roots.read() == fresh {
            return;
        }
        *self.detected_roots.write() = fresh;
        self.refresh_index_scope();
        self.sink.emit(IdeEvent::ProjectRootsChanged { root: self.root.clone().into() });
    }

    /// Applies changed content roots and exclude settings to the file watchers,
    /// without reopening the project.
    pub fn refresh_index_scope(&self) {
        if self.light {
            return;
        }
        *self.member_excludes.write() = member_excludes(&self.settings, &self.root);
        let (roots, excludes) = (self.content_roots(), self.exclude_globs());
        let server_roots = language_server_roots(&self.root, roots.clone());
        if *self.framework_roots.read() != server_roots {
            *self.framework_roots.write() = server_roots;
            self.documents.redetect_languages();
        }
        self.watcher.set_excludes(&excludes);
        let mut watchers = self.content_watchers.lock();
        watchers.retain(|(p, _)| roots.contains(p));
        for (p, w) in watchers.iter() {
            w.set_excludes(&self.exclude_globs_in(p));
        }
        for r in roots {
            if watchers.iter().any(|(p, _)| *p == r) {
                continue;
            }
            if let Some(w) = content_root_watcher(
                &r,
                &self.exclude_globs_in(&r),
                &self.sink,
                &self.documents,
                &self.history,
                &self.repos,
            ) {
                watchers.push((r, w));
            }
        }
    }

    /// Use the open document's selected encoding, or the same detection/settings as opening it.
    pub fn vcs_encoding(&self, path: &Path, rev: Option<&str>) -> IdeResult<ide_vcs::TextEncoding> {
        let charset = self.file_encoding(path, rev)?;
        Ok(self.vcs_text_encoding(path, charset))
    }

    pub fn staged_file_encoding(&self, path: &Path, bytes: &[u8]) -> ide_vcs::TextEncoding {
        let charset = self.documents.detect_encoding(path, bytes);
        self.vcs_text_encoding(path, charset)
    }

    fn vcs_text_encoding(&self, path: &Path, charset: &'static encoding_rs::Encoding) -> ide_vcs::TextEncoding {
        let encoding = ide_vcs::TextEncoding::from(charset);
        if self.documents.native_to_ascii_for(path) {
            encoding.with_ascii_conversion(ide_vfs::decode_properties_escapes, ide_vfs::encode_properties_ascii)
        } else {
            encoding
        }
    }

    fn file_encoding(&self, path: &Path, rev: Option<&str>) -> IdeResult<&'static encoding_rs::Encoding> {
        if let Some(id) = self.documents.by_path(path) {
            let info = self.documents.snapshot(id)?;
            return encoding_rs::Encoding::for_label(info.encoding.as_bytes())
                .ok_or_else(|| ide_core::IdeError::invalid("unknown document encoding"));
        }
        // The working file only when it is a regular file.
        if path.is_file() {
            let loaded = self.documents.load_file(path)?;
            return encoding_rs::Encoding::for_label(loaded.encoding.as_bytes())
                .ok_or_else(|| ide_core::IdeError::invalid("unknown file encoding"));
        }
        let bytes = self.with_log_backend_of(path, |b| b.file_bytes_at(path, rev))?.unwrap_or_default();
        Ok(self.documents.detect_encoding(path, &bytes))
    }

    /// Current text of `path`: the open buffer when available, else the file on disk.
    pub fn text_of(&self, path: &Path) -> IdeResult<String> {
        match self.documents.text_of(path) {
            Some(text) => Ok(text),
            None => Ok(ide_text::normalize_line_endings(&self.documents.load_file(path)?.text).into_owned()),
        }
    }
}

/// Files the watcher reports per batch that Local History snapshots.
const HISTORY_BATCH_LIMIT: usize = 500;

/// Local History for changes made outside the IDE (other tools, VCS, deletions).
/// The batch's ignored files (`.env`), split into those still on disk and those removed.
fn ignored_changes(batch: &ide_vfs::FsBatch) -> (Vec<PathBuf>, Vec<PathBuf>) {
    batch.ignored.iter().cloned().partition(|p| p.symlink_metadata().is_ok())
}

fn record_external_changes(history: &LocalHistory, changed: &[PathBuf], removed: &[PathBuf]) {
    for path in changed.iter().take(HISTORY_BATCH_LIMIT) {
        if let Err(e) = history.record_external(path) {
            tracing::debug!("local history: {e}");
        }
    }
    if !removed.is_empty()
        && let Err(e) = history.note_removed(removed)
    {
        tracing::debug!("local history: {e}");
    }
}

pub fn history_retention(settings: &ide_core::settings::Settings) -> ide_workspace::Retention {
    ide_workspace::Retention {
        working_days: settings.files.local_history_days,
        max_bytes: u64::from(settings.files.local_history_max_mb.max(1)) * 1024 * 1024,
    }
}

/// The excluded folders of the workspace's projects besides `root`.
fn member_excludes(settings: &SettingsStore, root: &Path) -> BTreeMap<PathBuf, Vec<String>> {
    let Ok(Some(workspace)) = ide_workspace::workspace::Workspace::load(root) else { return BTreeMap::new() };
    // A workspace folder is no project of its own: its excluded folders apply in every member.
    let shared = match workspace.is_container(root) {
        true => ProjectRoots::compute(Vec::new(), &settings.effective().project_structure).excluded_globs(),
        false => Vec::new(),
    };
    let mut reader = settings.reader();
    workspace
        .projects
        .into_iter()
        .filter(|p| p != root && p.is_dir())
        .map(|p| {
            let own = reader.effective(&p);
            let mut globs = shared.clone();
            globs.extend(ProjectRoots::compute(ide_workspace::roots::detect(&p), &own.project_structure).excluded_globs());
            (p, globs)
        })
        .collect()
}

/// The exclude globs below the workspace project `dir`.
fn root_globs(
    settings: &ide_core::settings::Settings,
    members: &BTreeMap<PathBuf, Vec<String>>,
    dir: &Path,
) -> Option<Vec<String>> {
    let own = members.get(dir)?;
    let mut globs = settings.file_excludes();
    globs.extend(own.iter().cloned());
    Some(globs)
}

/// The excluded folders of an attached workspace project `dir`, anchored at the folder.


/// Whether an ignore-aware content walk of `root` leaves out `dir` or an ancestor.
fn walk_skips(root: &Path, dir: &Path) -> bool {
    if dir == root || !dir.starts_with(root) || !dir.is_dir() {
        return false;
    }
    let target = dir.to_path_buf();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .parents(true)
        .ignore(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(ide_core::ignored::inside_git_repo(root))
        .follow_links(false)
        .filter_entry(move |e| target.starts_with(e.path()))
        .build();
    !walker.flatten().any(|e| e.path() == dir)
}

/// The excluded folders of the workspace projects inside `root` (those its walk covers),
/// anchored at `root`.
fn nested_member_globs(root: &Path, members: &BTreeMap<PathBuf, Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    for (dir, own) in members {
        if let Ok(rel) = dir.strip_prefix(root) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            out.extend(own.iter().map(|g| format!("/{rel}{g}")));
        }
    }
    out
}

/// Workspace members in manifest order, or the attached projects outside the project and
/// those inside it that its walk skips as ignored, plus Project Structure content roots.
fn content_roots(settings: &ide_core::settings::Settings, root: &Path, trusted: bool) -> Vec<PathBuf> {
    if let Ok(Some(workspace)) = ide_workspace::workspace::Workspace::load(root) {
        if workspace.is_container(root) {
            return workspace.projects;
        }
        let mut roots = workspace
            .projects
            .into_iter()
            .filter(|p| !p.starts_with(root) || walk_skips(root, p))
            .collect::<Vec<_>>();
        for path in extra_content_roots(settings, root, trusted) {
            if !roots.contains(&path) {
                roots.push(path);
            }
        }
        return roots;
    }
    extra_content_roots(settings, root, trusted)
}

/// The projects of the workspace window at `root`, whether it is a container or the opened
/// project with others attached; none for a single project.

fn language_server_roots(root: &Path, mut roots: Vec<PathBuf>) -> Vec<PathBuf> {
    if let Ok(Some(workspace)) = ide_workspace::workspace::Workspace::load(root)
        && !workspace.is_container(root)
    {
        for path in workspace.projects {
            if path != root && path.starts_with(root) && !roots.contains(&path) {
                roots.push(path);
            }
        }
    }
    roots
}

fn extra_content_roots(settings: &ide_core::settings::Settings, root: &Path, _trusted: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let user = settings
        .project_structure
        .content_roots
        .iter()
        .chain(settings.project_structure.dependencies.iter())
        .map(|r| PathBuf::from(r.trim()));
    for p in user {
        if p.is_absolute() && p.is_dir() && !p.starts_with(root) && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn content_root_watcher(
    dir: &Path,
    excludes: &[String],
    sink: &SharedSink,
    documents: &Arc<Documents>,
    history: &Arc<LocalHistory>,
    repos: &Arc<RwLock<Repos>>,
) -> Option<Watcher> {
    let repos = Arc::downgrade(repos);
    let (documents, history) = (documents.clone(), history.clone());
    let (root, events) = (dir.to_path_buf(), sink.clone());
    Watcher::start(
        dir,
        excludes.to_vec(),
        sink.clone(),
        Box::new(move |batch| {
            let changed: Vec<PathBuf> = batch.created.iter().chain(&batch.modified).cloned().collect();
            let (ignored, _ignored_gone) = ignored_changes(batch);
            documents.on_disk_changed(&[&changed[..], &ignored].concat());
            if let Some(scope) = &batch.rescan {
                documents.on_events_dropped(|path| scope.covers_file(path));
            }
            record_external_changes(&history, &changed, &batch.removed);
            let vcs: Vec<PathBuf> = batch.vcs.iter().filter(|p| vcs_path_changed(p)).cloned().collect();
            if let Some(repos) = repos.upgrade() {
                forget_blames(repos.read().all(), &[&changed[..], &batch.removed, &batch.ignored, &vcs].concat());
            }
            if !vcs.is_empty() {
                events.emit(IdeEvent::VcsChanged { root: root.clone().into() });
            }
        }),
    )
    .map_err(|e| tracing::warn!("content root watcher {}: {e}", dir.display()))
    .ok()
}

fn exclude_globs(
    root: &Path,
    settings: &ide_core::settings::Settings,
    detected: &[SourceFolder],
    members: &BTreeMap<PathBuf, Vec<String>>,
) -> Vec<String> {
    let mut globs = settings.file_excludes();
    globs.extend(ProjectRoots::compute(detected.to_vec(), &settings.project_structure).excluded_globs());
    globs.extend(nested_member_globs(root, members));
    globs
}

fn canonicalize_existing(path: &Path) -> PathBuf {
    if let Ok(canon) = dunce::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut canon) = dunce::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cur = parent;
    }
    path.to_path_buf()
}

fn escape_glob_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '*' | '?' | '[' | ']' | '{' | '}' => {
                out.push('[');
                out.push(ch);
                out.push(']');
            }
            _ => out.push(ch),
        }
    }
    out
}

fn host_internal_dirs(config_dir: &Path, data_dir: &Path, local_data_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![data_dir.to_path_buf(), local_data_dir.to_path_buf()];
    if data_dir.file_name().is_some_and(|n| n == "data")
        && config_dir.file_name().is_some_and(|n| n == "config")
        && let (Some(dp), Some(cp)) = (data_dir.parent(), config_dir.parent())
        && dp == cp
    {
        for name in ["logs", "run", "server"] {
            dirs.push(dp.join(name));
        }
    }
    let mut out = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let canonical = canonicalize_existing(&dir);
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

fn internal_exclude_globs(root: &Path, internal_dirs: &[PathBuf]) -> Vec<String> {
    let canonical_root = canonicalize_existing(root);
    let mut globs = Vec::new();
    for dir in internal_dirs {
        let rel = dir.strip_prefix(&canonical_root).or_else(|_| dir.strip_prefix(root));
        if let Ok(rel) = rel
            && !rel.as_os_str().is_empty()
        {
            let text = rel.to_string_lossy().replace('\\', "/");
            globs.push(format!("/{}", escape_glob_literal(&text)));
        }
    }
    globs
}

pub(crate) fn excluded_dir_matcher(root: &Path, settings: &ide_core::settings::Settings) -> globset::GlobSet {
    let detected = ide_workspace::roots::detect(root);
    dir_matcher(&exclude_globs(root, settings, &detected, &BTreeMap::new()))
}

pub(crate) fn dir_matcher(globs: &[String]) -> globset::GlobSet {
    let mut set = globset::GlobSetBuilder::new();
    for raw in globs {
        let p = raw.trim().trim_end_matches('/');
        let anchored = p.starts_with('/');
        let p = p.trim_start_matches("./").trim_start_matches('/');
        if p.is_empty() {
            continue;
        }
        let mut patterns = vec![p.to_owned()];
        if !anchored && !p.contains('/') {
            patterns.push(format!("**/{p}"));
        }
        for pat in patterns {
            if let Ok(g) = globset::GlobBuilder::new(&pat).literal_separator(true).build() {
                set.add(g);
            }
        }
    }
    set.build().unwrap_or_else(|_| globset::GlobSet::empty())
}

pub(crate) fn is_excluded_dir(root: &Path, excludes: &globset::GlobSet, dir: &Path) -> bool {
    dir.strip_prefix(root).is_ok_and(|rel| !rel.as_os_str().is_empty() && excludes.is_match(rel))
}

pub(crate) fn project_key(root: &Path) -> String {
    let s = root.to_string_lossy();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

struct HistoryObserver {
    history: Arc<LocalHistory>,
    edited: Mutex<HashSet<ide_core::DocId>>,
}

impl HistoryObserver {
    fn new(history: Arc<LocalHistory>) -> Self {
        Self { history, edited: Mutex::default() }
    }
}

impl DocumentObserver for HistoryObserver {
    fn changed(
        &self,
        doc: ide_core::DocId,
        path: &Path,
        _version: u32,
        _changes: &[AppliedChange],
        _full_text: &dyn Fn() -> String,
    ) {
        if self.edited.lock().insert(doc)
            && let Err(e) = self.history.record_original(path)
        {
            tracing::warn!("local history: {e}");
        }
    }
    fn saved(&self, _doc: ide_core::DocId, path: &Path, text: &str, bytes: &[u8]) {
        if let Err(e) = self.history.record_saved(path, text, "Saved", bytes) {
            tracing::warn!("local history: {e}");
        }
    }
    fn closed(&self, doc: ide_core::DocId, _path: &Path) {
        self.edited.lock().remove(&doc);
    }
}

fn git_metadata_watch(
    root: &Path,
    sink: &SharedSink,
    repos: &Arc<RwLock<Repos>>,
) -> Option<Arc<ide_vcs::MetadataWatch>> {
    let (root, sink, repos) = (root.to_path_buf(), sink.clone(), Arc::downgrade(repos));
    let this = Arc::new(std::sync::OnceLock::<std::sync::Weak<ide_vcs::MetadataWatch>>::new());
    let watch = {
        let this = this.clone();
        ide_vcs::MetadataWatch::new(move |paths| {
            let changed: Vec<PathBuf> = paths.iter().filter(|p| vcs_path_changed(p)).cloned().collect();
            if changed.is_empty() {
                return;
            }
            if let Some(repos) = repos.upgrade() {
                let guard = repos.read();
                forget_blames(guard.all(), &changed);
                let watch = this.get().and_then(std::sync::Weak::upgrade);
                emit_mailmap_changed(&sink, guard.all(), &changed, watch.as_deref(), &root);
                emit_vcs_changed(&sink, &root, guard.all(), &changed);
            } else {
                sink.emit(IdeEvent::VcsChanged { root: root.clone().into() });
            }
        })
        .map(Arc::new)
        .map_err(|e| tracing::warn!("{}", e.message))
        .ok()?
    };
    let _ = this.set(Arc::downgrade(&watch));
    Some(watch)
}

fn emit_vcs_changed(sink: &SharedSink, project_root: &Path, repos: &[Arc<Repo>], paths: &[PathBuf]) {
    match affected_repo_roots(repos, paths) {
        Some(roots) if !roots.is_empty() => {
            for repo_root in roots {
                sink.emit(IdeEvent::VcsChanged { root: repo_root.into() });
            }
        }
        _ => sink.emit(IdeEvent::VcsChanged { root: project_root.to_path_buf().into() }),
    }
}

fn affected_repo_roots(repos: &[Arc<Repo>], paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if repos.is_empty() || paths.is_empty() {
        return None;
    }
    let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let matches_dir = |path: &Path, raw: &Path, canon: &Path| {
        path.starts_with(raw)
            .then_some(raw.as_os_str().len())
            .or_else(|| path.starts_with(canon).then_some(canon.as_os_str().len()))
    };
    let meta: Vec<_> = repos
        .iter()
        .map(|r| {
            let dirs = r.metadata_dirs().ok().map(|[git_dir, common_dir]| {
                let canon = [canonical(&git_dir), canonical(&common_dir)];
                ([git_dir, common_dir], canon)
            });
            (r.root(), dirs)
        })
        .collect();
    let mut matched: Vec<PathBuf> = Vec::new();
    let mut push_unique = |root: &Path| {
        if !matched.iter().any(|r| r == root) {
            matched.push(root.to_path_buf());
        }
    };
    for path in paths {
        let best_git_dir = meta
            .iter()
            .filter_map(|(root, dirs)| {
                let (raw, canon) = dirs.as_ref()?;
                matches_dir(path, &raw[0], &canon[0]).map(|len| (*root, len))
            })
            .max_by_key(|(_, len)| *len);
        let specific_worktree = meta.iter().any(|(_, dirs)| {
            let Some((raw, canon)) = dirs else { return false };
            canon[0] != canon[1] && matches_dir(path, &raw[0], &canon[0]).is_some()
        });
        let mut hit = false;
        if specific_worktree {
            if let Some((root, _)) = best_git_dir {
                push_unique(root);
                hit = true;
            }
        } else {
            let common_len = meta
                .iter()
                .filter_map(|(_, dirs)| {
                    let (raw, canon) = dirs.as_ref()?;
                    matches_dir(path, &raw[1], &canon[1])
                })
                .max();
            if let Some(best_len) = common_len {
                let local_only = matches!(
                    path.file_name().and_then(|n| n.to_str()),
                    Some(
                        "index"
                            | "HEAD"
                            | "MERGE_HEAD"
                            | "CHERRY_PICK_HEAD"
                            | "REVERT_HEAD"
                            | "ORIG_HEAD"
                            | "FETCH_HEAD"
                    )
                );
                if local_only {
                    if let Some((root, _)) = best_git_dir {
                        push_unique(root);
                        hit = true;
                    }
                } else {
                    for (root, dirs) in &meta {
                        if let Some((raw, canon)) = dirs
                            && matches_dir(path, &raw[1], &canon[1]) == Some(best_len)
                        {
                            push_unique(root);
                            hit = true;
                        }
                    }
                }
            } else if let Some((root, _)) = best_git_dir {
                push_unique(root);
                hit = true;
            }
        }
        if !hit {
            let innermost =
                repos.iter().map(|r| r.root()).filter(|r| path.starts_with(r)).max_by_key(|r| r.as_os_str().len());
            push_unique(innermost?);
        }
    }
    Some(matched)
}

fn forget_blames(repos: &[Arc<Repo>], changed: &[PathBuf]) {
    if changed.is_empty() {
        return;
    }
    for repo in repos {
        repo.forget_blames_on_change(changed);
    }
}

fn emit_mailmap_changed(
    sink: &SharedSink,
    repos: &[Arc<Repo>],
    changed: &[PathBuf],
    watch: Option<&ide_vcs::MetadataWatch>,
    covered: &Path,
) {
    let roots: Vec<_> = repos.iter().filter(|repo| repo.mailmap_changed(changed)).map(|repo| repo.root()).collect();
    if roots.is_empty() {
        return;
    }
    if let Some(watch) = watch {
        watch.set_repos(repos, covered);
    }
    for root in roots {
        sink.emit(IdeEvent::MailmapChanged { root: root.to_path_buf().into() });
    }
}

fn vcs_path_changed(path: &Path) -> bool {
    path.file_name().is_none_or(|n| n != "index") || !ide_vcs::is_own_index_write(path)
}
