use crate::events::{TauriSink, coalescing_sink};
use ide_core::{EventSink, IdeResult, SharedSink};
use ide_host::OpenedProject;
use ide_language::LanguageRegistry;
use ide_workspace::RecentProjects;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Manager};

pub use ide_host::{Host, Project};

/// Process-wide state shared by all windows: the backend [`Host`] (reachable
/// through `Deref`) plus what only the desktop shell has.
pub struct AppState {
    pub app: AppHandle,
    pub host: Arc<Host>,
    pub startup: Startup,
    pub updates: crate::updates::Updates,
    pub recent: RecentProjects,
    /// Credential prompts of `ssh` / `git` child processes (`None` if it failed to start).
    pub askpass: Option<ide_ssh::askpass::AskpassServer>,
    /// Broadcasts to every window.
    pub sink: SharedSink,
}

impl std::ops::Deref for AppState {
    type Target = Host;
    fn deref(&self) -> &Host {
        &self.host
    }
}

/// Start-up timings (`app_metrics`).
#[derive(Debug)]
pub struct Startup {
    /// Process start → `main` (exec, code-signature scan, dynamic loading).
    pub process_to_main: Option<Duration>,
    /// Process start → `AppState::new` (Tauri / WebView boot before our code).
    pub process_to_setup: Option<Duration>,
    /// Time spent in `AppState::new`.
    pub setup: Duration,
    /// Process start → first IPC call that reached [`AppState::note_ipc`].
    pub first_ipc: OnceLock<Duration>,
}

impl AppState {
    pub fn new(app: AppHandle, local_data_dir: std::path::PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        ide_workspace::process::mark_start();
        let process_to_main = ide_workspace::process::before_main();
        let process_to_setup = ide_workspace::process::process_age();
        let started = std::time::Instant::now();
        // `OPENIDEA_CONFIG_DIR` / `OPENIDEA_DATA_DIR` move these; an unusable value fails the start.
        let config_dir = ide_host::data_dirs::config_dir(&app.config().identifier)?;
        let data_dir = ide_host::data_dirs::data_dir(&app.config().identifier)?;
        std::fs::create_dir_all(&config_dir)?;
        std::fs::create_dir_all(&data_dir)?;
        if let Err(error) = std::fs::create_dir_all(&local_data_dir) {
            tracing::warn!(?local_data_dir, %error, "cannot create local data directory");
        }
        tracing::info!(?data_dir, ?local_data_dir, "application data directories");
        // Saved git HTTPS credentials (askpass answers them silently).
        ide_ssh::git_creds::init(data_dir.join("git-credentials.json"));
        // A newly chosen local-data directory from Settings › System Settings ›
        // Caches: the previous tree moves first, so a pending invalidation still
        // wipes what was just moved.
        let identifier = app.config().identifier.clone();
        // Windows: the WebView2 profile follows the local data directory too, and must be in
        // place before the first window opens (the scheduled move below runs before them too).
        #[cfg(windows)]
        ide_host::data_dirs::adopt_webview_profile(&identifier, &local_data_dir);
        ide_host::data_dirs::apply_custom_migration(&identifier, &local_data_dir);
        // File › Invalidate Caches… requested at the last run.
        let removed = ide_workspace::caches::apply_pending(&data_dir, &local_data_dir);
        if !removed.is_empty() {
            tracing::info!("invalidated caches: {removed:?}");
        }
        ide_host::data_dirs::migrate(&data_dir, &local_data_dir);
        if let Err(error) = ide_workspace::settings::initialize_global_locale(&config_dir, system_ui_language) {
            tracing::warn!(%error, "cannot initialize the UI language");
        }
        let runtime = tauri::async_runtime::handle().inner().clone();
        let global_sink =
            coalescing_sink(Arc::new(TauriSink { app: app.clone(), window: None }), runtime.clone());
        let languages = Arc::new(LanguageRegistry::load(Some(&config_dir.join("languages")))?);
        let sink_app = app.clone();
        let sink_runtime = runtime.clone();
        let host = Host::new(ide_host::HostConfig {
            config_dir: config_dir.clone(),
            data_dir: data_dir.clone(),
            local_data_dir,
            languages: languages.clone(),
            sink_for: Box::new(move |window| {
                coalescing_sink(
                    Arc::new(TauriSink { app: sink_app.clone(), window: Some(window.to_owned()) }),
                    sink_runtime.clone(),
                )
            }),
            owner: Self::owner_window,
            runtime,
            project_environment: false,
        })
        .with_global_sink(global_sink.clone())
        .shared();
        let askpass = start_askpass(&app);
        if let Some(server) = &askpass {
            // An encrypted SSH key's passphrase is asked for in the same dialog as `ssh`'s.
            host.ssh.set_auth_prompt(server.prompter());
        }
        Ok(Self {
            recent: RecentProjects::load(&config_dir),
            updates: Default::default(),
            askpass,
            sink: global_sink,
            host,
            startup: Startup {
                process_to_main,
                process_to_setup,
                setup: started.elapsed(),
                first_ipc: OnceLock::new(),
            },
            app,
        })
    }

    /// Records the first IPC call for the start-up metric.
    pub fn note_ipc(&self) {
        self.startup.first_ipc.get_or_init(|| {
            let age = ide_workspace::process::process_age().unwrap_or_else(ide_workspace::process::uptime);
            let ms = |d: Option<Duration>| d.map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0);
            tracing::info!(
                "startup: first IPC {:.0} ms after process start (main {:.0} ms, setup at {:.0} ms, took {:.1} ms)",
                age.as_secs_f64() * 1000.0,
                ms(self.startup.process_to_main),
                ms(self.startup.process_to_setup),
                self.startup.setup.as_secs_f64() * 1000.0
            );
            age
        });
    }

    /// The window that owns what `window` starts: a settings window's parent, else `window`.
    pub fn owner_window(window: &str) -> &str {
        crate::windows::auxiliary_parent(window).unwrap_or(window)
    }

    /// Opens `root` in `window` and records it in the recent projects.
    pub fn open_project(&self, window: &str, root: &Path) -> IdeResult<OpenedProject> {
        let opened = self.host.open_project_with_untitled(window, root)?;
        if let Err(error) = self.record_project(&opened.project) {
            tracing::warn!(%error, "cannot record the opened project in recent projects");
        }
        Ok(opened)
    }

    pub fn record_project(&self, project: &Project) -> IdeResult<()> {
        ide_host::ops::project::record_recent(&self.recent, project)?;
        crate::jump_list::refresh(&self.app, self.recent.list());
        Ok(())
    }

    /// Opens `window` in LightEdit, optionally with a loose file.
    pub fn open_light(&self, window: &str, file: Option<&Path>) -> IdeResult<OpenedProject> {
        self.host.open_light_with_untitled(window, file)
    }

    /// Called on the event-loop thread (window destruction, the `close_project`
    /// command), so it must not wait for the project's workers to shut down.
    pub fn close_project(&self, window: &str) {
        crate::system_notifications::clear_window(window);
        self.host.close_project_detached(window);
    }
}

/// The OS's preferred UI language as a BCP 47 / POSIX locale tag.
#[cfg(windows)]
fn system_ui_language() -> Option<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let mut count = 0;
    let mut length = 0;
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut length) } == 0
        || length == 0
    {
        return None;
    }
    let mut languages = vec![0; length as usize];
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, languages.as_mut_ptr(), &mut length) } == 0 {
        return None;
    }
    String::from_utf16(languages.split(|&unit| unit == 0).next()?).ok()
}

#[cfg(target_os = "macos")]
fn system_ui_language() -> Option<String> {
    objc2_foundation::NSLocale::preferredLanguages().firstObject().map(|language| language.to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn system_ui_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.is_empty())
}

/// The window that shows a credential prompt asked while `focused` has focus. Settings (Test
/// Connection asks for a key's passphrase) and Get from VCS (a clone asks for a password) show it
/// themselves: they stay above their project window, which would hide the prompt. Other
/// auxiliary windows hand it to their project window.
fn askpass_window(focused: &str) -> String {
    use crate::windows::AuxKind;
    match crate::windows::auxiliary(focused) {
        Some((AuxKind::Settings | AuxKind::Clone, _)) => focused.to_owned(),
        _ => AppState::owner_window(focused).to_owned(),
    }
}

/// Serves askpass prompts to the focused window and routes `git`'s prompts there.
fn start_askpass(app: &AppHandle) -> Option<ide_ssh::askpass::AskpassServer> {
    let exe = std::env::current_exe().ok()?;
    let handle = app.clone();
    let on_prompt = Arc::new(move |p: ide_ssh::askpass::AskpassPrompt| {
        let window = crate::windows::target_window(&handle).map(|w| askpass_window(w.label()));
        TauriSink { app: handle.clone(), window }.emit(ide_core::IdeEvent::Askpass {
            id: p.id,
            prompt: p.prompt,
            kind: p.kind,
            remember: p.remember,
        });
    });
    match ide_ssh::askpass::AskpassServer::start(exe, on_prompt) {
        Ok(server) => {
            ide_vcs::set_git_command_observer(
                ide_ssh::askpass::COMMAND_ENV,
                Arc::new(|id, success, stderr| {
                    if let Some(store) = ide_ssh::git_creds::get() {
                        store.command_finished(id, success, stderr);
                    }
                }),
            );
            ide_vcs::set_askpass_env(server.env());
            Some(server)
        }
        Err(e) => {
            tracing::warn!("askpass unavailable: {}", e.message);
            None
        }
    }
}

