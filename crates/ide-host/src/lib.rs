//! The IDE backend without a UI toolkit: open projects per window, settings and the
//! services the data dirs, trust store and remote server share. The desktop shell
//! (`src-tauri`) wraps one [`Host`] and adds windows and menus; `openidea-server`
//! serves one over JSON-RPC ([`rpc`]).

pub mod catalogue;
pub mod clients;
pub(crate) mod clone;
pub mod data_dirs;
pub mod diagnostics_store;
mod direnv;
pub mod environment;
pub mod github_auth;
pub mod menu;
pub mod ops;
pub mod project;
mod proxy;
pub mod relay;
mod requests;
pub mod rpc;
pub mod settings_webdav;
pub mod shell_env;
pub(crate) mod singleflight;
pub mod trust;
mod views;

pub use project::{OpenedProject, Project, history_retention};
pub use views::ProjectViews;

use ide_core::{CancellationToken, IdeError, IdeResult, RequestId, SharedSink};
use ide_language::LanguageRegistry;
use ide_workspace::SettingsStore;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Event sink for one window (by label).
pub type SinkFactory = Box<dyn Fn(&str) -> SharedSink + Send + Sync>;

pub struct HostConfig {
    pub config_dir: PathBuf,
    /// Persistent user state, including credentials and recovery history.
    pub data_dir: PathBuf,
    /// Machine-local tools and rebuildable caches.
    pub local_data_dir: PathBuf,
    pub languages: Arc<LanguageRegistry>,
    pub sink_for: SinkFactory,
    /// The window that owns what `window` starts (e.g. a settings window's parent).
    pub owner: fn(&str) -> &str,
    pub runtime: tokio::runtime::Handle,
    /// Kept for API compatibility; the host no longer applies devcontainer environments.
    pub project_environment: bool,
}


pub struct Host {
    /// Finders of non-Git working copies ([`Host::with_vcs_provider`]); Git is built in.
    pub(crate) vcs_providers: Vec<Arc<dyn ide_vcs::BackendProvider>>,
    /// This host, when it was made [`shared`](Self::shared): what project watchers reach it through.
    pub(crate) this: std::sync::Weak<Host>,
    /// Every `Diagnostics` event the host ever emitted, per file and producer.
    pub diagnostics: Arc<diagnostics_store::DiagnosticsStore>,
    pub trust: std::sync::Arc<trust::TrustStore>,
    pub config_dir: PathBuf,
    /// Persistent user state, including credentials and recovery history.
    pub data_dir: PathBuf,
    /// Machine-local tools and rebuildable caches.
    pub local_data_dir: PathBuf,
    home_dir: Option<PathBuf>,
    pub languages: Arc<LanguageRegistry>,
    pub global_settings: SettingsStore,
    warned_settings_files: Mutex<HashSet<ide_core::IpcPath>>,
    pub dependency_versions: Arc<ide_workspace::dependencies::VersionCache>,
    pub pypi_names: Arc<ide_workspace::dependencies::pypi::NameCache>,
    pub(crate) rebase_editors: Arc<ops::vcs::RebaseEditors>,
    /// SSH connections of Settings › SSH Configurations.
    pub ssh: Arc<ide_ssh::SshManager>,
    /// What child processes get beyond this process's environment (Reload Environment, direnv).
    pub environment: environment::Environment,
    /// The HTTP proxy's saved password (see `proxy.rs`).
    proxy_password: ide_ssh::secrets::SecretFile,
    /// Settings Sync's WebDAV password (see `ops::settings_sync`).
    settings_sync_password: ide_ssh::secrets::SecretFile,
    /// The WebDAV password when it could not be saved (no credential store).
    settings_sync_session_password: Mutex<Option<String>>,
    /// The proxy password when it could not be saved (no credential store).
    proxy_session_password: Mutex<Option<String>>,
    pub(crate) sink_for: SinkFactory,
    /// A window's own sink, without the diagnostics recording [`Self::sink_for`] adds: a project
    /// records once for all its windows ([`ProjectViews`]).
    window_sink_for: Arc<dyn Fn(&str) -> SharedSink + Send + Sync>,
    owner: fn(&str) -> &str,
    pub runtime: tokio::runtime::Handle,
    /// The project of each window, keyed by window label. Windows that opened the same folder
    /// share one project ([`Project::views`]).
    projects: RwLock<HashMap<String, Arc<Project>>>,
    pub(crate) external_logs: RwLock<HashMap<String, Vec<Arc<ide_vcs::Repo>>>>,
    pub(crate) requests: Arc<requests::Requests>,
    pub(crate) clone_tasks: Arc<clone::CloneTasks>,
    project_requests: RwLock<HashMap<String, Vec<RequestId>>>,
    /// Shutdowns of projects closed with [`Host::close_project_detached`].
    closing: parking_lot::Mutex<Vec<DetachedClose>>,
    /// One open at a time per window (see [`Host::opening`]).
    open_locks: parking_lot::Mutex<HashMap<String, Arc<parking_lot::Mutex<()>>>>,
}

struct DetachedClose {
    root: Option<std::path::PathBuf>,
    handle: std::thread::JoinHandle<()>,
}

/// `projects` without the repeats of a project shown in several windows.
pub(crate) fn unique(projects: impl Iterator<Item = Arc<Project>>) -> Vec<Arc<Project>> {
    let mut out: Vec<Arc<Project>> = Vec::new();
    for project in projects {
        if !out.iter().any(|p| Arc::ptr_eq(p, &project)) {
            out.push(project);
        }
    }
    out
}

fn roots_overlap(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// How long exit waits for project shutdown before giving up.
const EXIT_SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl Host {
    const RETAINED_PREFIX: &str = "phone-held-";

    pub fn is_retained(key: &str) -> bool {
        key.starts_with(Self::RETAINED_PREFIX)
    }

    fn is_project_window(key: &str) -> bool {
        !Self::is_retained(key)
    }

    /// Windows whose current project has this root.
    pub(crate) fn windows_for_root(&self, root: &std::path::Path) -> Vec<String> {
        let mut windows: Vec<_> = self
            .projects
            .read()
            .iter()
            .filter(|(w, p)| p.root == root && Self::is_project_window(w))
            .map(|(w, _)| w.clone())
            .collect();
        windows.sort();
        windows
    }

    /// The host, shared. Its projects apply their settings file when it changes on disk
    /// (`ops::project::apply_project_settings_file`), which needs the host they belong to.
    pub fn shared(mut self) -> Arc<Self> {
        Arc::new_cyclic(|this| {
            self.this = this.clone();
            self
        })
    }

    /// Adds a version control system besides Git: projects opened afterwards look for its
    /// working copies (when trusted) and route the Changes view, status and log to them.
    pub fn with_vcs_provider(mut self, provider: Arc<dyn ide_vcs::BackendProvider>) -> Self {
        self.vcs_providers.push(provider);
        self
    }

    /// Sets the global event sink used for app-wide background task updates.
    pub fn with_global_sink(self, sink: SharedSink) -> Self {
        self.clone_tasks.set_sink(sink);
        self
    }

    /// Snapshot of currently running host-level background tasks (clone / checkout).
    pub fn active_tasks(&self) -> Vec<clone::ActiveTask> {
        self.clone_tasks.active_tasks()
    }

    /// User home directory.
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.clone()
    }

    pub fn new(config: HostConfig) -> Self {
        let HostConfig {
            config_dir,
            data_dir,
            local_data_dir,
            languages,
            sink_for,
            owner,
            runtime,
            project_environment: _,
        } = config;
        // Every sink the host hands out records diagnostics into the shared store first.
        let diagnostics: Arc<diagnostics_store::DiagnosticsStore> = Arc::default();
        let window_sink_for: Arc<dyn Fn(&str) -> SharedSink + Send + Sync> = Arc::from(sink_for);
        let sink_for: SinkFactory = diagnostics_store::recording_sink_factory(diagnostics.clone(), {
            let window_sink_for = window_sink_for.clone();
            Box::new(move |window| window_sink_for(window))
        });
        let global_settings = SettingsStore::load(&config_dir, None);
        let ssh = Arc::new(ide_ssh::SshManager::new(data_dir.join("ssh-passwords.json")));
        let migration = ssh.clone();
        runtime.spawn_blocking(move || migration.start_password_migration());
        ssh.set_configs(global_settings.effective().ssh.configs);
        let global_sink = (sink_for)("main");
        let host = Self {
            this: std::sync::Weak::new(),
            vcs_providers: Vec::new(),
            diagnostics,
            trust: std::sync::Arc::new(trust::TrustStore::load(&config_dir, &data_dir)),
            proxy_password: ide_ssh::secrets::SecretFile::new(data_dir.join("proxy-password.json")),
            settings_sync_password: ide_ssh::secrets::SecretFile::new(data_dir.join("settings-sync-password.json")),
            settings_sync_session_password: Mutex::default(),
            proxy_session_password: Mutex::default(),
            ssh,
            environment: environment::Environment::new(local_data_dir.clone()),
            global_settings,
            warned_settings_files: Mutex::default(),
            dependency_versions: Arc::new(ide_workspace::dependencies::VersionCache::new(
                data_dir.join("cache/dependency-versions"),
            )),
            pypi_names: Arc::new(ide_workspace::dependencies::pypi::NameCache::new(data_dir.join("cache"))),
            rebase_editors: Default::default(),
            languages,
            config_dir,
            data_dir,
            local_data_dir,
            home_dir: dirs::home_dir(),
            sink_for,
            window_sink_for,
            owner,
            runtime,
            projects: RwLock::default(),
            external_logs: RwLock::default(),
            requests: Arc::default(),
            clone_tasks: Arc::new(clone::CloneTasks::new(global_sink)),
            project_requests: RwLock::default(),
            closing: Default::default(),
            open_locks: Default::default(),
        };
        host.apply_proxy();
        host.apply_git_executable();
        host
    }

    /// Every open project (all windows), once each.
    pub fn projects(&self) -> Vec<Arc<Project>> {
        unique(self.projects.read().values().cloned())
    }

    /// The windows that have a project open.
    pub fn windows(&self) -> Vec<String> {
        self.projects.read().keys().cloned().collect()
    }

    /// Keep the existing project alive without forwarding events to an inactive view.
    /// Like a window, the holder is released with `close_project_detached`.
    pub fn retain_project(&self, project: &Arc<Project>) -> String {
        let holder = format!("{}{}", Self::RETAINED_PREFIX, project.views.key());
        let mut projects = self.projects.write();
        if !projects.contains_key(&holder) && project.views.attach(&holder, Arc::new(ide_core::NullSink)) {
            projects.insert(holder.clone(), project.clone());
        }
        holder
    }

    /// A disconnected client can leave dirty documents behind without an editor to save them.
    /// Keep the view alive if autosave fails or would overwrite a change on disk.
    pub async fn close_retained_project(&self, holder: &str) -> IdeResult<()> {
        if !Self::is_retained(holder) {
            return Err(IdeError::invalid("expected a retained project"));
        }
        let Ok(project) = self.project(holder) else { return Ok(()) };
        self.blocking(move || {
            for doc in project.documents.open_documents() {
                if project.documents.is_dirty(doc)? {
                    project.documents.autosave(doc)?;
                }
            }
            if project.documents.has_unsaved_changes() {
                return Err(IdeError::unavailable(format!("{} has unsaved changes", project.root.display())));
            }
            Ok(())
        })
        .await?;
        self.close_project_detached(holder);
        Ok(())
    }

    /// The project of `window` (or of the window owning it).
    pub fn project(&self, window: &str) -> IdeResult<Arc<Project>> {
        self.projects
            .read()
            .get((self.owner)(window))
            .cloned()
            .ok_or_else(|| IdeError::not_found("no project is open in this window"))
    }

    pub fn require_trust(&self, window: &str) -> IdeResult<()> {
        self.project(window)?.require_trust()
    }

    /// [`Self::require_trust`] for IDE-wide work that also runs from a window without a
    /// project, such as Settings opened from the Welcome screen.
    pub fn require_trust_if_project(&self, window: &str) -> IdeResult<()> {
        match self.project(window) {
            Ok(project) => project.require_trust(),
            Err(_) => Ok(()),
        }
    }

    /// The window that owns what `window` starts.
    pub fn owner_window<'a>(&self, window: &'a str) -> &'a str {
        (self.owner)(window)
    }

    /// What `window`'s project views are filed under: its project, which its other windows
    /// list too, or the window itself without one.
    pub fn terminal_key(&self, window: &str) -> String {
        match self.project(window) {
            Ok(p) => p.views.key().to_owned(),
            Err(_) => self.owner_window(window).to_owned(),
        }
    }

    /// Event sink for what `window` starts: its project's window-scoped sink, or a sink for
    /// that window when no project is open.
    pub fn window_sink(&self, window: &str) -> SharedSink {
        match self.project(window) {
            Ok(p) => p.sink.clone(),
            Err(_) => (self.sink_for)((self.owner)(window)),
        }
    }

    /// Closes `window`'s project and waits until its background shutdown has finished.
    pub fn close_project(&self, window: &str) {
        if let Some(shutdown) = self.begin_close(window, None) {
            self.wait_blocking(shutdown.handle);
        }
    }

    /// Like [`Self::close_project`], but returns once the project is detached from
    /// the window; its workers finish shutting down in the background, and
    /// [`Self::shutdown_on_exit`] waits for them before the process exits.
    pub fn close_project_detached(&self, window: &str) {
        self.close_project_in_background(window, None);
    }

    fn close_project_for_switch(&self, window: &str, carried: &mut project::UntitledBuffers) {
        self.close_project_in_background(window, Some(carried));
    }

    fn close_project_in_background(&self, window: &str, carried: Option<&mut project::UntitledBuffers>) {
        if let Some(shutdown) = self.begin_close(window, carried) {
            let mut closing = self.closing.lock();
            closing.retain(|entry| !entry.handle.is_finished());
            closing.push(shutdown);
        }
    }

    /// Detaches the project from `window` synchronously so the caller (including the UI
    /// event-loop thread) never blocks on disk I/O or process shutdown, and returns the
    /// background handle that stops its workers.
    fn begin_close(&self, window: &str, carried: Option<&mut project::UntitledBuffers>) -> Option<DetachedClose> {
        self.external_logs.write().remove(self.owner_window(window));
        let owner = self.owner_window(window);
        let (project, requests) = {
            // A request registering after the drain must not resolve the old project.
            let mut project_requests = self.project_requests.write();
            let mut projects = self.projects.write();
            (projects.remove(window), project_requests.remove(owner).unwrap_or_default())
        };
        for request in requests {
            self.cancel_request(request);
        }
        let project = project?;
        if project.views.detach(window) {
            self.leave_project(window, &project);
            return None;
        }
        // Only the last view carries drafts out of this registry. Determine that
        // at detach, so simultaneous departures cannot both skip the transfer.
        if let Some(carried) = carried {
            *carried = project.documents.untitled_buffers();
        }
        project.closed.cancel();
        project.files_events_active.store(false, std::sync::atomic::Ordering::Release);
        // The producers will re-report when a project reopens; until then the snapshot
        // must not answer for files whose project is gone.
        self.diagnostics.forget_root(&project.root);
        if !project.light && self.windows_for_root(&project.root).is_empty() {
            self.environment.direnv_closed(&project.root);
            crate::github_auth::clear_project_env(&project);
        }
        project.documents.clear_workspace_edit_history();
        let root = (!project.light).then(|| project.root.clone());
        let handle = self.spawn_project_shutdown(Some(project));
        Some(DetachedClose { root, handle })
    }

    /// `window` stops showing `project`, which stays open in its other windows: what the window
    /// watched stops reaching it, what it started keeps running.
    fn leave_project(&self, window: &str, project: &Project) {
        tracing::info!(window, root = %project.root.display(), "window left a project open elsewhere");
    }

    /// Project destruction must finish its watcher shutdown before exit: the returned
    /// thread is joined by the closer or, for a detached close, before exit.
    fn spawn_project_shutdown(&self, retired: Option<Arc<Project>>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            // Dropping the project stops its file watcher, which first finishes the
            // batch it is applying (many file events while a build writes its output), so it
            // isn't done on the closing caller's thread (the UI thread for a window close).
            drop(retired);
            // The project's buffers and caches are dropped: hand their pages back.
            ide_core::memory::release_free_pages_soon();
        })
    }

    /// Waits only for detached closes whose root overlaps `root`, so opening an unrelated project
    /// never blocks on another project's background shutdown.
    pub(crate) fn wait_detached_closes_for(&self, root: &std::path::Path) {
        let matching = {
            let mut closing = self.closing.lock();
            closing.retain(|entry| !entry.handle.is_finished());
            let mut wait = Vec::new();
            let mut keep = Vec::new();
            for entry in closing.drain(..) {
                if entry.root.as_deref().is_some_and(|other| roots_overlap(other, root)) {
                    wait.push(entry.handle);
                } else {
                    keep.push(entry);
                }
            }
            *closing = keep;
            wait
        };
        for handle in matching {
            self.wait_blocking(handle);
        }
    }

    fn wait_blocking(&self, shutdown: std::thread::JoinHandle<()>) {
        Self::in_place(move || {
            if let Err(error) = shutdown.join() {
                tracing::error!("project shutdown thread failed: {error:?}");
            }
        });
    }

    /// Runs blocking work on this thread. On a worker of a multi-thread runtime the
    /// runtime is told first, so the worker's other tasks move to another thread.
    pub(crate) fn in_place<T>(work: impl FnOnce() -> T) -> T {
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(work)
        } else {
            work()
        }
    }

    /// Projects keep their watcher and document state until exit; drop them cleanly for the
    /// headless server, which exits without dropping the host.
    pub async fn shutdown(&self) {
        self.environment.shutdown();
        let projects = unique(self.projects.write().drain().map(|(_, p)| p));
        for project in &projects {
            project.closed.cancel();
            project.files_events_active.store(false, std::sync::atomic::Ordering::Release);
            project.documents.clear_workspace_edit_history();
        }
    }

    /// Restores `.vscode` / project settings file changes without reopening the project.
    pub fn clear_workspace_edit_history_on_exit(&self) {
        for project in self.projects() {
            project.documents.clear_workspace_edit_history();
        }
    }

    pub fn begin_request(&self, id: RequestId) -> CancellationToken {
        self.requests.begin(id)
    }

    pub fn begin_project_request(&self, window: &str, id: RequestId) -> CancellationToken {
        let token = self.begin_project_read_request(window, id);
        if self.project(window).is_ok_and(|p| !p.is_trusted()) {
            token.cancel();
        }
        token
    }

    /// Read-only work remains cancellable/disposed with its window in restricted projects.
    pub fn begin_project_read_request(&self, window: &str, id: RequestId) -> CancellationToken {
        let token = self.begin_request(id);
        self.project_requests.write().entry(self.owner_window(window).to_owned()).or_default().push(id);
        token
    }

    pub fn end_request(&self, id: RequestId) {
        for ids in self.project_requests.write().values_mut() {
            ids.retain(|entry| *entry != id);
        }
        self.requests.end(id);
    }

    pub fn cancel_request(&self, id: RequestId) {
        self.requests.cancel(id);
    }

    pub(crate) fn opening(&self, window: &str) -> Arc<parking_lot::Mutex<()>> {
        self.open_locks.lock().entry(window.to_owned()).or_default().clone()
    }

    pub(crate) fn insert_project(&self, window: &str, project: Arc<Project>) {
        self.projects.write().insert(window.to_owned(), project);
    }

    /// Global Settings › Version Control › Git › Path to Git executable.
    pub fn apply_git_executable(&self) {
        let exe = self.global_settings.read_effective(|s| s.vcs.git.executable.trim().to_owned());
        ide_vcs::set_default_git_executable((!exe.is_empty()).then(|| Path::new(&exe)));
    }

    /// Settings › Version Control › Git › Enable Git integration, as it applies to `window`.
    pub fn git_enabled(&self, window: &str) -> bool {
        match self.project(window) {
            Ok(project) => project.git_enabled(),
            Err(_) => self.global_settings.read_effective(|s| s.vcs.git.enabled),
        }
    }

    /// Fails while Git integration is switched off for `window`.
    pub fn ensure_git_enabled(&self, window: &str) -> IdeResult<()> {
        if self.git_enabled(window) {
            Ok(())
        } else {
            Err(IdeError::invalid("Git integration is disabled in Settings › Version Control › Git"))
        }
    }

    /// Persistent-server clients left: drop per-window request hooks and release clean documents
    /// no connected client shows.
    pub fn clients_left(&self, gone: &dyn Fn(&str) -> bool, connected: &dyn Fn(&str) -> bool, last: bool) {
        let _ = last;
        let windows: Vec<(String, Arc<Project>)> = self
            .projects
            .read()
            .iter()
            .filter(|(w, _)| gone(w) && !connected(w))
            .map(|(w, p)| (w.clone(), p.clone()))
            .collect();
        for (window, _project) in &windows {
            for request in self.project_requests.write().remove(self.owner_window(window)).unwrap_or_default() {
                self.cancel_request(request);
            }
        }
        for project in self.projects() {
            if !project.views.windows().iter().any(|w| connected(w)) {
                project.documents.release_client_refs();
            }
        }
    }

    /// Called before the desktop runtime exits, on the event-loop thread: waits for
    /// detached closes and the open projects' watchers, but no longer than
    /// [`EXIT_SHUTDOWN_WAIT`].
    pub fn shutdown_on_exit(&self) {
        let projects = self.projects();
        let mut pending: Vec<_> = self.closing.lock().drain(..).map(|entry| entry.handle).collect();
        if !projects.is_empty() {
            pending.push(self.spawn_project_shutdown(None));
        }
        let deadline = std::time::Instant::now() + EXIT_SHUTDOWN_WAIT;
        while pending.iter().any(|handle| !handle.is_finished()) {
            if std::time::Instant::now() >= deadline {
                tracing::warn!("project shutdown did not finish within {EXIT_SHUTDOWN_WAIT:?}; exiting anyway");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for handle in pending {
            if let Err(error) = handle.join() {
                tracing::error!("project shutdown thread failed: {error:?}");
            }
        }
    }
}
