//! Project windows: one project per window, labelled `main` or `project-<n>`.
//!
//! A new window is built from the `main` window config (overlay title bar,
//! traffic lights, min size, background colour). What it should open is kept
//! here as a pending [`Launch`] that its frontend takes on startup
//! (`window_take_launch`), and re-taken whenever [`LAUNCH_EVENT`] fires (a
//! second app instance asking an already-loaded window to open a path).
//!
//! Auxiliary windows ([`AuxKind`]: Settings, Compare with Local, Diff, Sync with Deployed, New Project, Get from VCS) belong to a project window and share its project (see
//! [`AppState::project`]). Their labels name the kind and the parent
//! (`settings-main`, `comparison-project-2-3`, `diff-main-0`); their [`Launch`] says what to show.

mod cli;
#[cfg(windows)]
mod single_instance;
#[cfg(windows)]
pub use single_instance::allow_external_launches;

use crate::state::AppState;
use crate::theme_frame::builtin_frame;
use ide_core::settings::AppearanceSettings;
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tauri::utils::config::{Color, WindowConfig};
use tauri::{AppHandle, Emitter, Manager, Theme, WebviewWindow, WebviewWindowBuilder};

/// Tells a window that a pending launch is waiting for it.
pub const LAUNCH_EVENT: &str = "openidea://launch";
const MAIN: &str = "main";
const PREFIX: &str = "project-";
const CASCADE: f64 = 28.0;
const SETTINGS_SIZE: (f64, f64) = (980.0, 720.0);
const SETTINGS_MIN_SIZE: (f64, f64) = (900.0, 700.0);
const COMPARISON_SIZE: (f64, f64) = (1100.0, 720.0);
const COMPARISON_MIN_SIZE: (f64, f64) = (640.0, 360.0);
const DIFF_SIZE: (f64, f64) = (1100.0, 720.0);
const DIFF_MIN_SIZE: (f64, f64) = (640.0, 360.0);
const EDITOR_SIZE: (f64, f64) = (1100.0, 720.0);
const EDITOR_MIN_SIZE: (f64, f64) = (640.0, 360.0);
const DEPLOYMENT_SIZE: (f64, f64) = (1400.0, 900.0);
const DEPLOYMENT_MIN_SIZE: (f64, f64) = (800.0, 500.0);
const NEW_PROJECT_SIZE: (f64, f64) = (860.0, 620.0);
const NEW_PROJECT_MIN_SIZE: (f64, f64) = (720.0, 480.0);
const CLONE_SIZE: (f64, f64) = (920.0, 620.0);
const CLONE_MIN_SIZE: (f64, f64) = (640.0, 420.0);

/// What a freshly opened window should do once its frontend is up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    /// Project folder to open.
    pub project: Option<ide_core::IpcPath>,
    /// Files to open in the editor: in `project` once it is open, else in this
    /// window's project or (without one) in LightEdit.
    pub files: Vec<ide_core::IpcPath>,
    /// Settings windows: the page to show.
    pub settings_page: Option<String>,
    /// Settings windows: edit the global layer only ("Settings for New Projects").
    pub new_projects: bool,
    /// Where to place the caret in some of `files` (`openidea --line 12 --column 5 <file>`).
    #[serde(default)]
    pub positions: Vec<FilePosition>,
    /// Comparison windows: the revisions to compare (boxed: most launches have none).
    #[serde(default)]
    pub comparison: Option<Box<ComparisonLaunch>>,
    /// Diff windows: the diff to show (boxed: most launches have none).
    #[serde(default)]
    pub diff_window: Option<Box<DiffLaunch>>,
    /// `openidea diff a.txt b.txt`: the two files to open in the diff viewer (boxed: most launches have none).
    #[serde(default)]
    pub diff: Option<Box<DiffFilesLaunch>>,
    /// Files requested after the pending diff take focus after it opens.
    #[serde(default)]
    pub diff_before_files: bool,
    /// Deployment windows: the server and local selection to compare.
    #[serde(default)]
    pub deployment: Option<DeploymentLaunch>,
    /// Editor windows: the file to show (Open in New Window → lightweight aux editor).
    #[serde(default)]
    pub editor: Option<Box<EditorLaunch>>,
    /// Get from VCS windows: the repository URL to fill in.
    #[serde(default)]
    pub clone_url: Option<String>,
}

/// What a lightweight editor window shows: a file, with optional caret / selection (0-based), or
/// the tab of another editor kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditorLaunch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<ide_core::IpcPath>,
    /// The tab's editor input, as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
    /// Echoed in the window's ready report, so the opener ignores a report of an earlier request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

/// Local files to compare with a deployment server (Sync with Deployed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DeploymentLaunch {
    /// Deployment server id.
    pub server: String,
    pub paths: Vec<ide_core::IpcPath>,
}

/// A Git revision and how the comparison window names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ComparisonRevision {
    pub rev: String,
    pub label: String,
}

/// Limits a comparison to some paths (Compare with Branch on a selection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ComparisonScope {
    pub paths: Vec<ide_core::IpcPath>,
    pub repositories: Option<Vec<ide_core::IpcPath>>,
}

/// Files that differ between `from` and `to` (the working tree when `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ComparisonLaunch {
    pub from: ComparisonRevision,
    pub to: Option<ComparisonRevision>,
    pub scope: Option<ComparisonScope>,
    pub repo: Option<ide_core::IpcPath>,
}

/// One side of a diff window's comparison (the UI's `DiffSide`, `diffInput.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DiffSide {
    /// File content at a Git revision (`HEAD`, `:0` = index, a commit id).
    Rev {
        rev: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// The working file (unsaved editor buffer included).
    Worktree {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label_detail: Option<String>,
    },
    /// Another file (Compare With…, Compare Files).
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Literal text, such as clipboard contents or an editor selection.
    Text {
        text: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label_detail: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        editable: bool,
    },
    /// A Local History revision.
    History { id: String, label: String },
}

/// The diff a diff window shows (IDEA's "Show Diff in New Window"), from the UI's `DiffData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DiffLaunch {
    /// Absolute path of the file (the right side's path).
    pub path: String,
    pub left: DiffSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middle: Option<DiffSide>,
    pub right: DiffSide,
    /// 0-based line to reveal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_side: Option<DiffLineSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<Vec<DiffLaunch>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DiffLineSide {
    Left,
    Middle,
    Right,
}

/// The files of a command-line diff (`openidea diff a.txt b.txt [base.txt]`), both sides editable;
/// with `base`, left and right are compared against it in three panes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DiffFilesLaunch {
    pub left: ide_core::IpcPath,
    pub right: ide_core::IpcPath,
    #[serde(default)]
    pub base: Option<ide_core::IpcPath>,
}

/// A caret position for a file opened from the command line: 0-based line and column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FilePosition {
    pub path: ide_core::IpcPath,
    pub line: u32,
    pub column: u32,
}

impl Launch {
    fn add_positions(&mut self, positions: &[FilePosition]) {
        for position in positions.iter().filter(|p| self.files.contains(&p.path)) {
            self.positions.retain(|p| p.path != position.path);
            self.positions.push(position.clone());
        }
    }
}

/// What reopening `path` should launch: a local folder as a project, else nothing.
pub(crate) fn saved_project_launch(path: &Path) -> Option<Launch> {
    path.is_dir().then(|| Launch { project: Some(path.to_path_buf().into()), ..Default::default() })
}

/// The same saved project. Local folders compare as exact paths.
pub(crate) fn same_saved_project(a: &Path, b: &Path) -> bool {
    a == b
}

/// The project `label` has open: its local root.
pub(crate) fn window_project_path(app: &AppHandle, label: &str) -> Option<PathBuf> {
    let state = app.try_state::<AppState>()?;
    state.project(label).ok().filter(|p| !p.light).map(|p| p.root.clone())
}

/// Reopens a project saved at quit. A missing local folder is skipped and an already open
/// project window is focused instead of duplicated.
pub(crate) fn reopen_saved_window(app: &AppHandle, path: &Path) -> IdeResult<Option<WebviewWindow>> {
    reopen_saved_window_with(app, path, false)
}

/// Wakes a dormant tab's project window, optionally hidden so it can join a tab group without flashing.
pub(crate) fn wake_dormant_window(app: &AppHandle, path: &Path, hidden: bool) -> IdeResult<Option<WebviewWindow>> {
    reopen_saved_window_with(app, path, hidden)
}

fn reopen_saved_window_with(app: &AppHandle, path: &Path, hidden: bool) -> IdeResult<Option<WebviewWindow>> {
    let Some(launch) = saved_project_launch(path) else {
        return Ok(None);
    };
    let placement = if hidden { TabPlacement::RestoreHidden } else { TabPlacement::Restore };
    if let Some(w) = find_project_window(app, path) {
        return Ok(Some(w));
    }
    if hidden {
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned());
        Ok(Some(create_window_for(app, title, launch, placement)?))
    } else {
        Ok(Some(create_restored_window(app, path.to_path_buf())?))
    }
}

/// A project tab of a window group whose window is not open: it is woken in place when selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DormantTab {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Default)]
pub struct WindowsState {
    pub groups: Mutex<ide_workspace::window_groups::WindowGroups>,
    pub groups_restored: AtomicBool,
    /// Serialises writes of the saved session. Holds the previous run's session once read: it is
    /// read before this run first overwrites the file, so restoring still sees it.
    pub groups_persist: tokio::sync::Mutex<Option<Vec<ide_workspace::window_groups::SavedWindows>>>,
    dormant_tabs: Mutex<HashMap<String, DormantTab>>,
    dormant_serial: AtomicU64,
    /// Windows woken as the successor of a closing tab skip auto-merge into another window.
    skip_auto_merge: Mutex<HashSet<String>>,
    /// Windows closed via single-tab actions (`Close Tab`); whole-window closes are not marked.
    single_tab_closes: Mutex<HashSet<String>>,
    /// Successor wakes currently in progress; keeps the app alive until the replacement window exists.
    waking_successor: AtomicUsize,
    /// Live project windows being closed for hibernation: their destruction leaves the tab dormant.
    hibernating: Mutex<HashSet<String>>,
    /// When each background tab of a group was last left, for idle hibernation.
    backgrounded_at: Mutex<HashMap<String, std::time::Instant>>,
    /// Windows whose frontend has state a hibernated tab could not restore (page state, an open dialog).
    hibernation_blocked: Mutex<HashSet<String>>,
    launches: Mutex<HashMap<String, Launch>>,
    /// A taken launch still owns its window until the frontend finishes opening it.
    opening: Mutex<HashMap<String, Launch>>,
    cli: Mutex<cli::Queue>,
    /// Most recently focused window label (menu events go there).
    last_focused: Mutex<Option<String>>,
    /// Set by Quit while windows close in parallel.
    quitting: AtomicBool,
    /// Keep the app alive in the background after the last window closes (`closeWithoutWelcome`).
    pub keep_alive: AtomicBool,
    /// Coordinates parallel window/tab-group closes so clean tabs hide together in one frame
    /// and interactive prompts still run one at a time.
    close: Mutex<CloseState>,
    pub close_notify: Arc<tokio::sync::Notify>,
    /// Project tabs closing in parallel (Close Other Tabs and friends).
    pub tab_closes: Mutex<Option<crate::window_groups::TabCloses>>,
    /// Relaunch once the quit completes (after installing an update).
    restart: AtomicBool,
    /// Numbers windows of kinds that can open several times per project window.
    aux_serial: AtomicU64,
    /// Auxiliary windows being built: commands run in parallel, so a burst of the same request
    /// (Settings pressed repeatedly) would otherwise pass the already-open check together.
    creating: Mutex<HashSet<String>>,
    /// Logical sizes remembered per [`AuxKind`] on macOS (`auxiliary-windows.json`), avoiding
    /// `tauri-plugin-window-state`'s physical-pixel scale-factor drift across mixed-DPI displays.
    #[cfg(target_os = "macos")]
    aux_geometry: Mutex<Option<HashMap<String, AuxGeometry>>>,
}

#[cfg(target_os = "macos")]
const AUX_STATE_FILE: &str = "auxiliary-windows.json";
/// How long an auxiliary window waits for the main thread to fit it over its parent.
#[cfg(target_os = "macos")]
const FIT_ON_MAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AuxGeometry {
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Default)]
struct CloseState {
    /// Windows asked to close whose guards have not finished. AppKit closes a whole tab group at
    /// once, so its members ask together; Quit and Close Other Tabs also close members in parallel.
    pending: Vec<String>,
    /// Members that passed their close guard and are waiting at the batch barrier before destroying.
    ready: HashSet<String>,
    /// Members whose batch was cancelled while they waited; they stay open.
    aborted: HashSet<String>,
    /// Windows already hidden as part of their closing cohort so hiding only runs once per batch.
    hidden: HashSet<String>,
    /// Window currently showing an interactive close dialog (at most one across a batch).
    prompt_holder: Option<String>,
}

impl WindowsState {
    pub fn close_requested(&self, label: &str) {
        let mut close = self.close.lock();
        close.aborted.remove(label);
        close.ready.remove(label);
        close.hidden.remove(label);
        if !close.pending.iter().any(|l| l == label) {
            close.pending.push(label.to_owned());
        }
    }

    pub fn close_settled(&self, label: &str) {
        {
            let mut close = self.close.lock();
            close.pending.retain(|l| l != label);
            close.ready.remove(label);
            close.aborted.remove(label);
            close.hidden.remove(label);
            if close.prompt_holder.as_deref() == Some(label) {
                close.prompt_holder = None;
            }
        }
        self.single_tab_closes.lock().remove(label);
        self.close_notify.notify_waiters();
    }

    pub fn pending_closes(&self) -> Vec<String> {
        self.close.lock().pending.clone()
    }

    pub fn is_closing(&self, label: &str) -> bool {
        let in_close = {
            let close = self.close.lock();
            close.pending.iter().any(|l| l == label) || close.ready.contains(label)
        };
        in_close || self.in_tab_close_batch(label)
    }

    pub fn has_other_pending_closes(&self, exclude: &str) -> bool {
        let other_pending = self.close.lock().pending.iter().any(|l| l != exclude);
        other_pending || self.tab_closes.lock().as_ref().is_some_and(|b| b.has_other(exclude))
    }

    pub fn in_tab_close_batch(&self, label: &str) -> bool {
        self.tab_closes.lock().as_ref().is_some_and(|b| b.contains(label))
    }

    /// Marks `label` ready to destroy. Returns `false` if its batch was already cancelled.
    pub fn mark_ready(&self, label: &str) -> bool {
        let ok = {
            let mut close = self.close.lock();
            if close.aborted.remove(label) {
                close.pending.retain(|l| l != label);
                close.ready.remove(label);
                close.hidden.remove(label);
                if close.prompt_holder.as_deref() == Some(label) {
                    close.prompt_holder = None;
                }
                false
            } else {
                if close.prompt_holder.as_deref() == Some(label) {
                    close.prompt_holder = None;
                }
                close.ready.insert(label.to_owned());
                true
            }
        };
        self.close_notify.notify_waiters();
        ok
    }

    pub fn is_ready(&self, label: &str) -> bool {
        self.close.lock().ready.contains(label)
    }

    pub fn take_aborted(&self, label: &str) -> bool {
        let mut close = self.close.lock();
        if close.aborted.remove(label) {
            close.pending.retain(|l| l != label);
            close.ready.remove(label);
            close.hidden.remove(label);
            true
        } else {
            false
        }
    }

    /// Marks `labels` as hidden once and returns those newly claimed for hiding.
    pub fn claim_hide(&self, labels: &[String]) -> Vec<String> {
        let mut close = self.close.lock();
        labels.iter().filter(|l| close.hidden.insert((*l).clone())).cloned().collect()
    }

    /// Marks `labels` as aborted so peers waiting at the close barrier or prompt turn stay open.
    pub fn abort_batch(&self, labels: impl IntoIterator<Item = String>) {
        {
            let mut close = self.close.lock();
            for label in labels {
                close.ready.remove(&label);
                close.hidden.remove(&label);
                close.pending.retain(|l| l != &label);
                close.aborted.insert(label);
            }
            close.prompt_holder = None;
        }
        self.close_notify.notify_waiters();
    }

    /// Aborts every in-flight close except `initiator` (used when cancelling Quit).
    pub fn abort_all_closing(&self, initiator: Option<&str>) {
        {
            let mut close = self.close.lock();
            let mut targets: Vec<String> = std::mem::take(&mut close.pending);
            for label in close.ready.drain() {
                if !targets.iter().any(|l| l == &label) {
                    targets.push(label);
                }
            }
            close.hidden.clear();
            close.prompt_holder = None;
            for label in targets {
                if initiator != Some(label.as_str()) {
                    close.aborted.insert(label);
                }
            }
        }
        self.close_notify.notify_waiters();
    }

    /// Tries to acquire the interactive prompt turn. `Err(())` means this close was aborted.
    pub fn try_acquire_prompt(&self, label: &str) -> Result<bool, ()> {
        let mut close = self.close.lock();
        if close.aborted.contains(label) {
            return Err(());
        }
        if close.prompt_holder.is_none() || close.prompt_holder.as_deref() == Some(label) {
            close.prompt_holder = Some(label.to_owned());
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn release_prompt(&self, label: &str) {
        let released = {
            let mut close = self.close.lock();
            if close.prompt_holder.as_deref() == Some(label) {
                close.prompt_holder = None;
                true
            } else {
                false
            }
        };
        if released {
            self.close_notify.notify_waiters();
        }
    }

    pub fn has_prompt_holder(&self) -> bool {
        self.close.lock().prompt_holder.is_some()
    }

    pub fn set_launch(&self, label: &str, launch: Launch) {
        self.launches.lock().insert(label.to_owned(), launch);
    }

    /// Whether the window `label` is created to open a project.
    #[cfg(target_os = "macos")]
    pub fn opens_project(&self, label: &str) -> bool {
        self.pending(label).is_some_and(|l| l.project.is_some())
    }

    pub fn take_launch(&self, label: &str) -> Option<Launch> {
        let mut launches = self.launches.lock();
        // Lightweight windows need their launch again when their webview reloads.
        if let Some(launch) = launches.get(label)
            && launch.editor.is_some()
        {
            return Some(launch.clone());
        }
        let launch = launches.remove(label)?;
        if launch.project.is_some() || !launch.files.is_empty() || launch.diff.is_some() {
            self.opening.lock().insert(label.to_owned(), launch.clone());
        }
        Some(launch)
    }

    pub fn complete_launch(&self, label: &str) {
        self.opening.lock().remove(label);
    }

    /// Adds `files` to `label`'s pending launch, so files sent before its frontend took the last batch aren't lost.
    fn add_files_at(&self, label: &str, files: Vec<PathBuf>, positions: &[FilePosition]) {
        let mut launches = self.launches.lock();
        let launch = launches.entry(label.to_owned()).or_default();
        if !files.is_empty() && launch.diff.is_some() {
            launch.diff_before_files = true;
        }
        launch.files.extend(files.into_iter().map(Into::into));
        launch.add_positions(positions);
    }

    fn add_diff(&self, label: &str, diff: DiffFilesLaunch) {
        let mut launches = self.launches.lock();
        let launch = launches.entry(label.to_owned()).or_default();
        launch.diff = Some(Box::new(diff));
        launch.diff_before_files = false;
    }

    pub(crate) fn pending(&self, label: &str) -> Option<Launch> {
        let launches = self.launches.lock();
        let opening = self.opening.lock();
        opening.get(label).or_else(|| launches.get(label)).cloned()
    }

    pub fn focused(&self, label: &str) {
        *self.last_focused.lock() = Some(label.to_owned());
    }

    /// Claims the creation of window `label`; `None` while another request is already building it.
    fn begin_creating(&self, label: &str) -> Option<CreatingWindow<'_>> {
        self.creating.lock().insert(label.to_owned()).then(|| CreatingWindow { state: self, label: label.to_owned() })
    }

    pub fn forget(&self, label: &str) {
        self.close_settled(label);
        self.clear_backgrounded(label);
        self.hibernating.lock().remove(label);
        self.hibernation_blocked.lock().remove(label);
        {
            let mut launches = self.launches.lock();
            let mut opening = self.opening.lock();
            launches.remove(label);
            opening.remove(label);
        }
        self.skip_auto_merge.lock().remove(label);
        let mut last = self.last_focused.lock();
        if last.as_deref() == Some(label) {
            *last = None;
        }
    }

    pub fn mark_skip_auto_merge(&self, label: &str) {
        self.skip_auto_merge.lock().insert(label.to_owned());
    }

    pub fn take_skip_auto_merge(&self, label: &str) -> bool {
        self.skip_auto_merge.lock().remove(label)
    }

    pub fn mark_single_tab_close(&self, label: &str) {
        self.single_tab_closes.lock().insert(label.to_owned());
    }

    pub fn is_single_tab_close(&self, label: &str) -> bool {
        self.single_tab_closes.lock().contains(label)
    }

    /// Whether `label` is closing as a whole window (OS close button) rather than a single/batch tab close.
    pub fn is_whole_window_close(&self, label: &str) -> bool {
        self.is_closing(label) && !self.is_single_tab_close(label) && !self.in_tab_close_batch(label)
    }

    /// Number of dormant tabs belonging to groups other than `label`'s own group.
    pub fn dormant_count_outside_group(&self, label: &str) -> usize {
        let same_group: HashSet<String> =
            self.groups.lock().group(label).map(|g| g.members.iter().cloned().collect()).unwrap_or_default();
        self.dormant_tabs.lock().keys().filter(|k| !same_group.contains(*k)).count()
    }

    pub fn begin_successor_wake(&self) {
        self.waking_successor.fetch_add(1, Ordering::SeqCst);
    }

    pub fn end_successor_wake(&self) {
        self.waking_successor.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn is_waking_successor(&self) -> bool {
        self.waking_successor.load(Ordering::SeqCst) > 0
    }

    pub fn last_focused(&self) -> Option<String> {
        self.last_focused.lock().clone()
    }

    pub fn set_quitting(&self, on: bool) {
        self.quitting.store(on, Ordering::SeqCst);
        if on {
            *self.tab_closes.lock() = None;
        } else {
            self.restart.store(false, Ordering::SeqCst);
        }
    }

    pub fn set_restart(&self) {
        self.restart.store(true, Ordering::SeqCst);
    }

    pub fn restart_requested(&self) -> bool {
        self.restart.load(Ordering::SeqCst)
    }

    pub fn quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn insert_dormant(&self, tab: DormantTab) -> String {
        let id = self.dormant_serial.fetch_add(1, Ordering::Relaxed) + 1;
        let label = format!("dormant-{id}");
        self.dormant_tabs.lock().insert(label.clone(), tab);
        label
    }

    pub fn dormant(&self, label: &str) -> Option<DormantTab> {
        self.dormant_tabs.lock().get(label).cloned()
    }

    pub fn take_dormant(&self, label: &str) -> Option<DormantTab> {
        self.dormant_tabs.lock().remove(label)
    }

    pub fn is_dormant(&self, label: &str) -> bool {
        self.dormant_tabs.lock().contains_key(label)
    }

    pub fn dormant_count(&self) -> usize {
        self.dormant_tabs.lock().len()
    }

    pub fn dormant_entries(&self) -> Vec<(String, DormantTab)> {
        self.dormant_tabs.lock().iter().map(|(label, tab)| (label.clone(), tab.clone())).collect()
    }

    pub fn find_dormant_by_path(&self, path: &Path) -> Option<String> {
        self.dormant_tabs
            .lock()
            .iter()
            .find_map(|(label, tab)| same_saved_project(&tab.path, path).then(|| label.clone()))
    }

    pub fn mark_hibernating(&self, label: &str) {
        self.hibernating.lock().insert(label.to_owned());
    }

    /// A hibernated window was destroyed; `false` for any other destruction.
    pub fn take_hibernating(&self, label: &str) -> bool {
        self.hibernating.lock().remove(label)
    }

    /// Notes that `label` became a background tab, keeping the time it first went to the back.
    pub fn mark_backgrounded(&self, label: &str) {
        self.backgrounded_at.lock().entry(label.to_owned()).or_insert_with(std::time::Instant::now);
    }

    pub fn clear_backgrounded(&self, label: &str) {
        self.backgrounded_at.lock().remove(label);
    }

    /// Background tabs left untouched for at least `min_idle`.
    pub fn stale_background_tabs(&self, min_idle: std::time::Duration) -> Vec<String> {
        let now = std::time::Instant::now();
        self.backgrounded_at
            .lock()
            .iter()
            .filter(|(_, since)| now.saturating_duration_since(**since) >= min_idle)
            .map(|(label, _)| label.clone())
            .collect()
    }

    pub fn set_hibernation_blocked(&self, label: &str, blocked: bool) {
        let mut blocked_labels = self.hibernation_blocked.lock();
        if blocked {
            blocked_labels.insert(label.to_owned());
        } else {
            blocked_labels.remove(label);
        }
    }

    pub fn is_hibernation_blocked(&self, label: &str) -> bool {
        self.hibernation_blocked.lock().contains(label)
    }
}

/// A window that belongs to a project window (its parent) and shares its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxKind {
    Settings,
    Comparison,
    Diff,
    Editor,
    Deployment,
    ToolWindow,
    NewProject,
    Clone,
}

impl AuxKind {
    const ALL: [AuxKind; 8] = [
        AuxKind::Settings,
        AuxKind::Comparison,
        AuxKind::Diff,
        AuxKind::Editor,
        AuxKind::Deployment,
        AuxKind::ToolWindow,
        AuxKind::NewProject,
        AuxKind::Clone,
    ];

    /// Label prefix, and the key of the one remembered geometry shared by every window of the kind.
    pub fn name(self) -> &'static str {
        match self {
            AuxKind::Settings => "settings",
            AuxKind::Comparison => "comparison",
            AuxKind::Diff => "diff",
            AuxKind::Editor => "editor",
            AuxKind::Deployment => "deployment",
            AuxKind::ToolWindow => "toolwindow",
            AuxKind::NewProject => "new-project",
            AuxKind::Clone => "clone",
        }
    }

    /// Several per project window (`<kind>-<parent>-<n>`), else one (`<kind>-<parent>`).
    fn multiple(self) -> bool {
        matches!(self, AuxKind::Comparison | AuxKind::Diff | AuxKind::Editor | AuxKind::ToolWindow)
    }

    /// Shows the project's documents: gets its parent's events and edits made in sibling windows,
    /// and asks about its own unsaved changes before the parent closes it.
    pub fn shares_documents(self) -> bool {
        !self.dialog() && self != Self::ToolWindow
    }

    /// Has no actions of its own: menu items run in its project window, which owns the menu.
    pub fn runs_menu_in_parent(self) -> bool {
        self.dialog() || self == Self::ToolWindow
    }

    /// Needs its parent to have a project open.
    fn needs_project(self) -> bool {
        !self.dialog()
    }

    /// A dialog in its own window (Settings, New Project, Get from VCS):
    /// works without the parent's project or documents, and leaves the menu to the parent.
    fn dialog(self) -> bool {
        matches!(self, AuxKind::Settings | AuxKind::NewProject | AuxKind::Clone)
    }

    pub fn min_size(self) -> (f64, f64) {
        match self {
            AuxKind::Settings => SETTINGS_MIN_SIZE,
            AuxKind::Comparison => COMPARISON_MIN_SIZE,
            AuxKind::Diff => DIFF_MIN_SIZE,
            AuxKind::Editor => EDITOR_MIN_SIZE,
            AuxKind::Deployment => DEPLOYMENT_MIN_SIZE,
            AuxKind::ToolWindow => (200.0, 120.0),
            AuxKind::NewProject => NEW_PROJECT_MIN_SIZE,
            AuxKind::Clone => CLONE_MIN_SIZE,
        }
    }

    pub fn default_size(self) -> (f64, f64) {
        match self {
            AuxKind::Settings => SETTINGS_SIZE,
            AuxKind::Comparison => COMPARISON_SIZE,
            AuxKind::Diff => DIFF_SIZE,
            AuxKind::Editor => EDITOR_SIZE,
            AuxKind::Deployment => DEPLOYMENT_SIZE,
            AuxKind::ToolWindow => (560.0, 420.0),
            AuxKind::NewProject => NEW_PROJECT_SIZE,
            AuxKind::Clone => CLONE_SIZE,
        }
    }
}

/// The kind and parent of an auxiliary window (`comparison-project-2-3` → `Comparison`, `project-2`).
pub fn auxiliary(label: &str) -> Option<(AuxKind, &str)> {
    AuxKind::ALL.into_iter().find_map(|kind| {
        let rest = label.strip_prefix(kind.name())?.strip_prefix('-')?;
        let parent = if kind.multiple() {
            let (parent, n) = rest.rsplit_once('-')?;
            n.parse::<u64>().ok()?;
            parent
        } else {
            rest
        };
        (!parent.is_empty()).then_some((kind, parent))
    })
}

/// Where a menu item chosen while window `label` is focused runs.
#[derive(Debug, PartialEq, Eq)]
pub enum MenuDestination<'a> {
    /// The window's own frontend.
    Own,
    /// The project window `label`; `raise` brings it to the front so what the action shows is seen.
    Parent { label: &'a str, raise: bool },
    /// The window itself is the tab: Close Tab closes it.
    Close,
    /// Next / Previous Window ([`cycle`]), run here from whichever window is focused: an auxiliary
    /// window's page may not have the action, and a dialog's parent would cycle from itself.
    CycleWindows { forward: bool },
}

/// Actions an auxiliary window always leaves to its project window, which stays where it is: they
/// open their own window or change every window.
const PARENT_ACTIONS: [&str; 6] = [
    "app.quit",
    "file.settings",
    "file.projectStructure",
    "file.newProjectsSettings",
    "view.toggleTheme",
    "file.togglePowerSave",
];

/// Application actions no auxiliary window's page registers. Chosen there they run in the project
/// window, brought to the front to show what they open (About, a file chooser, a popup).
const APP_ACTIONS: [&str; 30] = [
    "app.about",
    "app.checkForUpdates",
    "app.installCli",
    "app.uninstallCli",
    "file.newProject",
    "file.newUntitled",
    "file.openProject",
    "file.openFile",
    "file.openInNewWindow",
    crate::menu::OPEN_RECENT_ACTION,
    "file.renameProject",
    "file.exportSettings",
    "file.importSettings",
    "file.importJetBrainsSettings",
    "file.importJetBrainsRecentProjects",
    "file.syncSettings",
    "file.invalidateCaches",
    "help.keymapReference",
    "help.showLog",
    "project.attach",
    "vcs.clone",
    "vcs.cloneProject",
    "view.quickSwitchScheme",
    "view.notifications",
    "welcome.recentProjects",
    "window.new",
    "window.mergeAllWindows",
    "workspace.create",
    "workspace.manage",
    "workspace.open",
];

/// Where menu item `action` runs while window `label` is focused. As in IDEA, the menu stays usable
/// with Settings open: it runs in the project window, whose enablement (no focused editor) the menu shows.
pub fn menu_destination<'a>(label: &'a str, action: &str) -> MenuDestination<'a> {
    match auxiliary(label) {
        None => MenuDestination::Own,
        Some((_, parent)) if PARENT_ACTIONS.contains(&action) => {
            MenuDestination::Parent { label: parent, raise: false }
        }
        Some(_) if action == "window.toggleFullScreen" => MenuDestination::Own,
        Some(_) if action == "window.next" => MenuDestination::CycleWindows { forward: true },
        Some(_) if action == "window.previous" => MenuDestination::CycleWindows { forward: false },
        Some((kind, parent)) if kind.runs_menu_in_parent() || APP_ACTIONS.contains(&action) => {
            MenuDestination::Parent { label: parent, raise: true }
        }
        Some(_) if action == "editor.closeTab" => MenuDestination::Close,
        Some(_) => MenuDestination::Own,
    }
}

/// The disabled action ids the shared menu should show while `label` is focused. Items routed to
/// a parent window follow that destination window's enablement, not the focused auxiliary page's.
pub fn effective_menu_disabled(
    label: &str,
    by_window: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> std::collections::HashSet<String> {
    let all: std::collections::HashSet<String> = by_window.values().flatten().cloned().collect();
    all.into_iter()
        .filter(|action| {
            let source = match menu_destination(label, action) {
                MenuDestination::Own => label,
                MenuDestination::Parent { label: parent, .. } => parent,
                MenuDestination::Close | MenuDestination::CycleWindows { .. } => return false,
            };
            by_window.get(source).is_some_and(|disabled| disabled.contains(action))
        })
        .collect()
}

/// Whether the key equivalent of menu item `action`, pressed in window `label`, runs the item. A
/// page declines the keys it has no action for, and for an item that runs in that page the keymap
/// has spoken; items that never run there (window cycling, application actions from an auxiliary
/// window) still need the key. Only the macOS menu fires key equivalents (`on_menu_event`).
#[cfg(any(target_os = "macos", test))]
pub fn key_equivalent_runs(label: &str, action: &str) -> bool {
    match menu_destination(label, action) {
        MenuDestination::CycleWindows { .. } => true,
        MenuDestination::Parent { .. } => PARENT_ACTIONS.contains(&action) || APP_ACTIONS.contains(&action),
        MenuDestination::Own | MenuDestination::Close => false,
    }
}

/// The project window an auxiliary window belongs to (`settings-main` → `main`).
pub fn auxiliary_parent(label: &str) -> Option<&str> {
    auxiliary(label).map(|(_, parent)| parent)
}

pub fn settings_label(parent: &str) -> String {
    format!("{}-{parent}", AuxKind::Settings.name())
}

/// Held from choosing a project window's label until the window exists.
static CREATING: Mutex<()> = Mutex::new(());

/// Windows being built to join a window group, which takes their frame from the group.
#[cfg(target_os = "macos")]
static JOINING_GROUP: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether the window-state plugin restores and tracks `label`'s geometry. A window joining a
/// group takes the group's frame instead; auxiliary windows store logical sizes in
/// `auxiliary-windows.json` and place themselves over their parent, avoiding physical-pixel
/// scale drift and async restore races across mixed-DPI displays.
#[cfg(any(target_os = "macos", test))]
pub fn keeps_window_state(label: &str) -> bool {
    #[cfg(target_os = "macos")]
    if JOINING_GROUP.lock().iter().any(|l| l == label) {
        return false;
    }
    auxiliary_parent(label).is_none() && !AuxKind::ALL.iter().any(|k| k.name() == label)
}

/// The window state key: one geometry per auxiliary kind, else the label itself.
pub fn state_key(label: &str) -> &str {
    auxiliary(label).map_or(label, |(kind, _)| kind.name())
}

/// Whether `label` is a main/project window rather than an auxiliary dialog or tool window.
pub fn is_main_window(label: &str) -> bool {
    auxiliary_parent(label).is_none() && !AuxKind::ALL.iter().any(|k| k.name() == label)
}

/// A live main/project window to receive app-wide completion notices (last-focused main window, else any).
pub fn primary_main_window(app: &AppHandle) -> Option<String> {
    let windows = app.webview_windows();
    if let Some(focused) = app.try_state::<WindowsState>().and_then(|s| s.last_focused())
        && is_main_window(&focused)
        && windows.contains_key(&focused)
    {
        return Some(focused);
    }
    let mut main: Vec<String> = windows.into_keys().filter(|l| is_main_window(l)).collect();
    main.sort();
    main.into_iter().next()
}

/// `parent`'s auxiliary windows that show its project's documents.
pub fn document_windows(app: &AppHandle, parent: &str) -> Vec<String> {
    app.webview_windows()
        .into_keys()
        .filter(|label| auxiliary(label).is_some_and(|(kind, p)| kind.shares_documents() && p == parent))
        .collect()
}

/// Closes `parent`'s auxiliary windows: they show (and would apply to) the project it is leaving.
/// Windows with documents are destroyed: the parent's leave guard has already settled their
/// unsaved changes (`closeAuxiliaryWindows` in the UI).
pub fn close_auxiliary_windows(app: &AppHandle, parent: &str) {
    for (label, window) in app.webview_windows() {
        match auxiliary(&label) {
            Some((kind, p)) if p == parent && kind.shares_documents() => {
                tracing::debug!(label, parent, kind = kind.name(), "destroying auxiliary window");
                drop(window.destroy());
            }
            Some((kind, p)) if p == parent => {
                tracing::debug!(label, parent, kind = kind.name(), "closing auxiliary window");
                drop(window.close());
            }
            _ => {}
        }
    }
}

/// Project windows, excluding auxiliary windows, for counting and cycling.
pub fn project_window_labels(app: &AppHandle) -> Vec<String> {
    sorted_labels(app.webview_windows().keys().map(String::as_str).filter(|l| auxiliary_parent(l).is_none()))
}

/// Sort key: `main` first, then `project-<n>` by n, then anything else.
fn order_key(label: &str) -> (u8, u64, String) {
    if label == MAIN {
        (0, 0, String::new())
    } else if let Some(n) = label.strip_prefix(PREFIX).and_then(|n| n.parse().ok()) {
        (1, n, String::new())
    } else {
        (2, 0, label.to_owned())
    }
}

pub fn sorted_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut v: Vec<String> = labels.into_iter().map(str::to_owned).collect();
    v.sort_by_key(|l| order_key(l));
    v
}

/// Lowest free `project-<n>` label.
pub fn next_label<'a>(existing: impl IntoIterator<Item = &'a str>) -> String {
    let used: std::collections::HashSet<&str> = existing.into_iter().collect();
    (1..).map(|n| format!("{PREFIX}{n}")).find(|l| !used.contains(l.as_str())).expect("unbounded")
}

/// The window after (or before) `current` in label order, wrapping around.
pub fn cycle_target(sorted: &[String], current: &str, forward: bool) -> Option<String> {
    if sorted.len() < 2 {
        return None;
    }
    let i = sorted.iter().position(|l| l == current).unwrap_or(0);
    let n = sorted.len();
    let j = if forward { (i + 1) % n } else { (i + n - 1) % n };
    Some(sorted[j].clone())
}

/// The first path, for ordinary opening and the Windows recent-project shortcut.
pub fn cli_path(args: &[String], cwd: &Path) -> Option<PathBuf> {
    cli::parse(args, cwd).ok().and_then(|r| r.path.or(r.file))
}

/// A positional folder plus `--file` opens that file in its project. Without a folder,
/// ordinary files retain LightEdit behavior; an existing project window can claim them.
pub fn cli_launch(args: &[String], cwd: &Path) -> IdeResult<Option<Launch>> {
    if let Some(paths) = cli::diff_paths(args, cwd) {
        return Ok(match paths.as_slice() {
            [left, right, rest @ ..] => Some(Launch {
                diff: Some(Box::new(DiffFilesLaunch {
                    left: left.clone().into(),
                    right: right.clone().into(),
                    base: rest.first().cloned().map(Into::into),
                })),
                ..Default::default()
            }),
            [one] => {
                let mut file_args = args.to_vec();
                file_args.remove(1);
                let position = cli::parse(&file_args, cwd).map_err(IdeError::invalid)?.position;
                Some(position_launch(path_launch(one.clone()), position))
            }
            [] => None,
        });
    }
    let request = cli::parse(args, cwd).map_err(IdeError::invalid)?;
    let canonical = |path: &Path| {
        dunce::canonicalize(path).map_err(|e| IdeError::invalid(format!("Cannot open {}: {e}", path.display())))
    };
    let launch = if let Some(file) = request.file {
        let file = canonical(&file)?;
        if !file.is_file() {
            return Err(IdeError::invalid("--file must name an existing file"));
        }
        let project = request.path.map(|p| canonical(&p)).transpose()?;
        if project.as_ref().is_some_and(|p| !p.is_dir()) {
            return Err(IdeError::invalid("The positional path before --file must be a project folder"));
        }
        path_launch_of(project, vec![file])
    } else if let Some(path) = request.path {
        path_launch(canonical(&path)?)
    } else {
        return Ok(None);
    };
    Ok(Some(position_launch(launch, request.position)))
}

fn position_launch(mut launch: Launch, position: Option<(u32, u32)>) -> Launch {
    if let (Some((line, column)), Some(file)) = (position, launch.files.first()) {
        launch.positions.push(FilePosition { path: file.clone(), line, column });
    }
    launch
}

/// CLI failures also need to be visible before the webview has subscribed to notifications.
pub fn report_cli_error(app: &AppHandle, error: IdeError) {
    use tauri_plugin_dialog::DialogExt;
    tracing::warn!("external open failed: {}", error.message);
    app.dialog()
        .message(error.message)
        .title("Rebasing")
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

pub fn focus(window: &WebviewWindow) {
    if crate::window_groups::select(window.app_handle(), window.label(), window.label()).is_ok() {
        return;
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    #[cfg(target_os = "macos")]
    crate::macos::focus_webview(window);
}

pub fn hide_windows(windows: Vec<WebviewWindow>) {
    #[cfg(target_os = "macos")]
    crate::macos::hide_windows(windows);
    #[cfg(not(target_os = "macos"))]
    for window in windows {
        let _ = window.hide();
    }
}

/// Closes every project window in parallel without flipping focus across clean tabs.
/// Windows that need user confirmation acquire the prompt turn one at a time via `begin_prompt`.
pub fn start_quit(app: &AppHandle) {
    let state = app.state::<WindowsState>();
    let labels = project_window_labels(app);
    if labels.is_empty() {
        app.exit(0);
        return;
    }
    for label in &labels {
        state.close_requested(label);
    }
    let mut any_sent = false;
    for label in labels {
        if let Some(window) = app.get_webview_window(&label)
            && window.close().is_ok()
        {
            any_sent = true;
            continue;
        }
        state.close_settled(&label);
    }
    if !any_sent {
        if project_window_labels(app).is_empty() {
            app.exit(0);
        } else {
            state.set_quitting(false);
        }
    }
}

/// Exits once every project window has finished closing during Quit.
pub fn continue_quit(app: &AppHandle, closed: Option<&str>) {
    let state = app.state::<WindowsState>();
    if !state.quitting() {
        return;
    }
    let remaining: Vec<String> =
        project_window_labels(app).into_iter().filter(|label| Some(label.as_str()) != closed).collect();
    if remaining.is_empty() {
        app.exit(0);
        return;
    }
    // Close any window that appeared after Quit began and was not yet asked to close.
    for label in remaining {
        if !state.is_closing(&label)
            && let Some(window) = app.get_webview_window(&label)
        {
            state.close_requested(&label);
            if window.close().is_err() {
                state.close_settled(&label);
            }
        }
    }
}

/// The window whose open project is `root` (already canonical).
pub fn find_project_window(app: &AppHandle, root: &Path) -> Option<WebviewWindow> {
    let state = app.try_state::<AppState>()?;
    app.webview_windows().into_iter().filter(|(label, _)| auxiliary_parent(label).is_none()).find_map(|(label, w)| {
        let project = state.project(&label).ok()?;
        (project.root == root && !project.light).then_some(w)
    })
}

/// Hands `files` to the already loaded `window` (its frontend takes them on [`LAUNCH_EVENT`]) and focuses it.
pub(crate) fn send_files(app: &AppHandle, window: &WebviewWindow, files: Vec<PathBuf>) {
    send_files_at(app, window, files, &[]);
}

fn send_files_at(app: &AppHandle, window: &WebviewWindow, files: Vec<PathBuf>, positions: &[FilePosition]) {
    app.state::<WindowsState>().add_files_at(window.label(), files, positions);
    let _ = app.emit_to(window.label(), LAUNCH_EVENT, ());
    focus(window);
}

/// The focused window, else the last focused, else any.
pub fn target_window(app: &AppHandle) -> Option<WebviewWindow> {
    let windows = app.webview_windows();
    if let Some(w) = windows.values().find(|w| w.is_focused().unwrap_or(false)) {
        return Some(w.clone());
    }
    let last = app.state::<WindowsState>().last_focused();
    if let Some(w) = last.and_then(|l| windows.get(&l)) {
        return Some(w.clone());
    }
    sorted_labels(windows.keys().map(String::as_str)).first().and_then(|l| windows.get(l)).cloned()
}

fn window_config(app: &AppHandle) -> IdeResult<WindowConfig> {
    app.config()
        .app
        .windows
        .iter()
        .find(|w| w.label == MAIN)
        .or_else(|| app.config().app.windows.first())
        .cloned()
        .ok_or_else(|| IdeError::internal("no window configuration"))
}

/// The theme's `--bg-frame` (tokens.css), mirroring `resolveThemeId` in theme.ts.
pub fn frame_color(appearance: &AppearanceSettings, os_dark: bool) -> Color {
    let sync = appearance.sync_with_os || appearance.theme == "system";
    let theme = match (sync, os_dark) {
        (false, _) => &appearance.theme,
        (true, true) => &appearance.preferred_dark_theme,
        (true, false) => &appearance.preferred_light_theme,
    };
    builtin_frame(theme)
        .or_else(|| builtin_frame(if sync && os_dark { "dark" } else { "light" }))
        .unwrap_or(Color(0xe9, 0xea, 0xee, 0xff))
}

/// Whether the OS is in dark mode, known before a window exists: on Windows WebView2's default
/// background colour is set when the controller is created, so with Sync with OS it must already
/// match the OS theme. Elsewhere the window is shown after the build has applied the window's own
/// theme.
#[cfg(windows)]
fn os_prefers_dark() -> bool {
    windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_u32("AppsUseLightTheme"))
        .is_ok_and(|light| light == 0)
}

#[cfg(not(windows))]
fn os_prefers_dark() -> bool {
    false
}

/// A `#rgb` / `#rrggbb` / `#rrggbbaa` colour sent by the UI (Tauri's own parser).
fn hex_color(hex: &str) -> Option<Color> {
    serde_json::from_value(serde_json::Value::String(hex.to_owned())).ok()
}

/// Fallback delay before showing a Windows project window if WebView2's initial
/// `PageLoadEvent::Finished` does not arrive (e.g. an unreachable dev server).
#[cfg(any(windows, test))]
const WINDOWS_REVEAL_FALLBACK: std::time::Duration = std::time::Duration::from_secs(2);

/// One-shot gate for revealing a hidden Windows project window once WebView2 has
/// finished its initial page load (or after the fallback timeout), avoiding a
/// white flash before the first frame is drawn.
#[cfg(any(windows, test))]
#[derive(Clone)]
struct DeferredReveal {
    pending: Arc<AtomicBool>,
    focused: bool,
}

#[cfg(any(windows, test))]
impl DeferredReveal {
    fn new(focused: bool) -> Self {
        Self { pending: Arc::new(AtomicBool::new(true)), focused }
    }

    /// Claims the reveal once on `PageLoadEvent::Finished`.
    fn on_page_load(&self, event: tauri::webview::PageLoadEvent) -> bool {
        event == tauri::webview::PageLoadEvent::Finished && self.claim()
    }

    /// Claims the reveal once (shared by the page-load handler and fallback timer).
    fn claim(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    fn focused(&self) -> bool {
        self.focused
    }
}

#[cfg(windows)]
fn reveal_deferred_window(window: &WebviewWindow, focused: bool) {
    if !window.is_visible().unwrap_or(false) {
        let _ = window.show();
        if focused {
            let _ = window.set_focus();
        }
    }
}

/// Builds a project window painted in the saved theme's frame colour, so it
/// doesn't flash the light default before its page (and splash) loads.
fn build_project_window(app: &AppHandle, mut config: WindowConfig) -> IdeResult<WebviewWindow> {
    let visible = cfg!(target_os = "macos") && config.visible;
    let focused = config.focus;
    // On Windows, keep the Win32 window hidden until WebView2 finishes loading the initial page
    // (with a fallback timer) so it doesn't flash white before the first frame is painted (#9254).
    #[cfg(windows)]
    let deferred_reveal = config.visible.then(|| DeferredReveal::new(focused));
    #[cfg(windows)]
    if deferred_reveal.is_some() {
        config.visible = false;
    }
    if visible {
        config.visible = false;
    }
    let state = app.try_state::<AppState>();
    let appearance = state.as_ref().map(|s| s.global_settings.effective().appearance);
    if let Some(a) = &appearance {
        config.background_color = Some(frame_color(a, os_prefers_dark()));
    }
    #[cfg(target_os = "linux")]
    let show_after_build = crate::linux_window_state::prepare(app, &mut config);
    // Windows opens a project window at the configured size (window-state restores only the
    // maximized flag there), which Restore Down returns to, on the display last worked on.
    #[cfg(windows)]
    if let Some(monitor) = crate::window_display::place(app, &mut config) {
        let area = monitor.work_area().size.to_logical::<f64>(monitor.scale_factor());
        let min = (config.min_width.unwrap_or(0.0), config.min_height.unwrap_or(0.0));
        let (size, min) = fit_new_window((config.width, config.height), min, (area.width, area.height));
        (config.width, config.height) = size;
        (config.min_width, config.min_height) = (Some(min.0), Some(min.1));
    }
    let owner = config.label.clone();
    let handle = app.clone();
    let dev_origin = dev_url_origin(app);
    #[cfg(windows)]
    let reveal_on_load = deferred_reveal.clone();
    let window = WebviewWindowBuilder::from_config(app, &config)
        .and_then(|b| {
            let b = macos_webview_configuration(app, webview_profile(app, b))
                .on_navigation(move |next| workbench_navigation(dev_origin.as_deref(), next))
                .on_new_window(move |url, features| project_popup(&handle, &owner, url, features));
            #[cfg(windows)]
            let b = if let Some(reveal) = reveal_on_load {
                b.on_page_load(move |window, payload| {
                    if reveal.on_page_load(payload.event()) {
                        reveal_deferred_window(&window, reveal.focused());
                    }
                })
            } else {
                b
            };
            b.build()
        })
        .map_err(|e| IdeError::internal(format!("cannot create window: {e}")))?;
    #[cfg(target_os = "linux")]
    decorate_csd(&window);
    #[cfg(target_os = "macos")]
    {
        suppress_window_writing_tools_affordance(&window);
        crate::macos::install_webview_key_handlers(&window);
        crate::page_swipe::install(&window);
    }
    apply_zoom(app, &window);
    #[cfg(target_os = "macos")]
    align_titlebar(app, &window, app.try_state::<WindowsState>().is_some_and(|w| w.opens_project(window.label())));
    // "Sync with OS" needs the OS mode, known once the window exists.
    if let Some(a) = appearance.filter(|a| a.sync_with_os || a.theme == "system")
        && window.theme().is_ok_and(|t| t == Theme::Dark)
    {
        let _ = window.set_background_color(Some(frame_color(&a, true)));
    }
    #[cfg(target_os = "linux")]
    if show_after_build {
        window.show().map_err(|e| IdeError::internal(format!("cannot show window: {e}")))?;
    }
    if visible {
        window.show().map_err(|e| IdeError::internal(format!("cannot show window: {e}")))?;
        if focused {
            let _ = window.set_focus();
            #[cfg(target_os = "macos")]
            crate::macos::focus_webview(&window);
        }
    }
    #[cfg(windows)]
    if let Some(reveal) = deferred_reveal {
        let fallback_app = app.clone();
        let fallback_label = window.label().to_owned();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(WINDOWS_REVEAL_FALLBACK).await;
            if reveal.claim()
                && let Some(window) = fallback_app.get_webview_window(&fallback_label)
            {
                reveal_deferred_window(&window, reveal.focused());
            }
        });
    }
    Ok(window)
}

/// Wayland: tao already makes frameless windows client-side decorated (an empty GTK title bar, so
/// the compositor adds no frame), but undecorated GTK windows get no shadow or resize margin.
/// Decorating keeps that empty title bar, so GTK adds the theme's shadow and resize edges and
/// nothing else. X11 has no such title bar: decorating there would bring back the WM frame.
#[cfg(target_os = "linux")]
fn decorate_csd(window: &WebviewWindow) {
    if crate::linux_window_state::is_wayland() {
        let _ = window.set_decorations(true);
    }
}

/// Sets the saved IDE zoom before the page loads; applied later by the frontend,
/// it would visibly scale up the splash.
fn apply_zoom(app: &AppHandle, window: &WebviewWindow) {
    let Some(zoom) = app.try_state::<AppState>().map(|s| s.global_settings.effective().appearance.zoom) else {
        return;
    };
    if zoom != 100 {
        let _ = window.set_zoom(f64::from(zoom) / 100.0);
    }
}

/// Aligns the native window buttons before the page reports its title bar height,
/// so they don't visibly move once it loads.
#[cfg(target_os = "macos")]
fn align_titlebar(app: &AppHandle, window: &WebviewWindow, opens_project: bool) {
    let Some(a) = app.try_state::<AppState>().map(|s| s.global_settings.effective().appearance) else {
        return;
    };
    let _ = crate::titlebar::set_height(window, initial_titlebar_height(&a, opens_project));
}

/// The title bar height (AppKit points) the page will draw. Only a project window hides its
/// toolbar for View › Appearance › Toolbar, and it is known to be one when it opens a project.
#[cfg(any(target_os = "macos", test))]
fn initial_titlebar_height(a: &AppearanceSettings, opens_project: bool) -> f64 {
    // `--h-titlebar` and `--h-compact-header` in tokens.css.
    const HEIGHT: f64 = 40.0;
    const COMPACT_HEIGHT: f64 = 32.0;
    const COMPACT_HEADER_HEIGHT: f64 = 30.0;
    let height = if opens_project && !a.show_main_toolbar {
        COMPACT_HEADER_HEIGHT
    } else if a.compact_mode {
        COMPACT_HEIGHT
    } else {
        HEIGHT
    };
    height * f64::from(a.zoom.clamp(50, 300)) / 100.0
}

/// The first window (`create: false` in tauri.conf.json so it can take the theme's colour).
pub fn create_main_window(app: &AppHandle) -> IdeResult<WebviewWindow> {
    build_project_window(app, window_config(app)?)
}

/// How a newly created window joins an existing tab group.
#[derive(Clone, Copy)]
enum TabPlacement<'a> {
    /// Restoring a saved session: `window_groups::restore` groups them after creation.
    Restore,
    /// Waking a dormant tab hidden until the caller merges and selects it.
    RestoreHidden,
    /// Join this specific window's tab group.
    Anchor(&'a str),
    /// Normal new project window: follow `general.openProjectIn == "tab"` and macOS tabbing preference.
    Auto,
    /// Explicitly standalone (for example, detaching an editor tab into its own window).
    Standalone,
}

/// Creates a new project window; `project` is opened by its frontend on load.
pub fn create_window(app: &AppHandle, project: Option<PathBuf>) -> IdeResult<WebviewWindow> {
    create_window_with(app, project, Vec::new(), TabPlacement::Auto)
}

/// [`create_window`] that also opens `files` (without `project`: in LightEdit).
fn create_window_with(
    app: &AppHandle,
    project: Option<PathBuf>,
    files: Vec<PathBuf>,
    placement: TabPlacement<'_>,
) -> IdeResult<WebviewWindow> {
    let title = project.as_deref().or(files.first().map(PathBuf::as_path)).and_then(Path::file_name);
    let title = title.map(|n| n.to_string_lossy().into_owned());
    let files = files.into_iter().map(Into::into).collect();
    create_window_for(app, title, Launch { project: project.map(Into::into), files, ..Default::default() }, placement)
}

/// Restoring a saved group preserves its membership and selected tab.
pub fn create_restored_window(app: &AppHandle, project: PathBuf) -> IdeResult<WebviewWindow> {
    create_window_with(app, Some(project), Vec::new(), TabPlacement::Restore)
}

fn create_window_for(
    app: &AppHandle,
    title: Option<String>,
    launch: Launch,
    placement: TabPlacement<'_>,
) -> IdeResult<WebviewWindow> {
    let explicit_anchor = matches!(placement, TabPlacement::Anchor(_));
    let opens_project = launch.project.is_some();
    let hidden_restore = matches!(placement, TabPlacement::RestoreHidden);
    let tab_target = match placement {
        TabPlacement::Restore | TabPlacement::RestoreHidden | TabPlacement::Standalone => None,
        TabPlacement::Anchor(label) => app.get_webview_window(label),
        TabPlacement::Auto if opens_project && crate::window_groups::open_in_tab_enabled(app) => {
            crate::window_groups::merge_anchor(app, None)
        }
        TabPlacement::Auto => {
            #[cfg(target_os = "macos")]
            {
                crate::macos::new_project_tab_target(app, &launch)?
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        }
    };
    // The label is free only until the window exists, so concurrent opens take turns.
    let creating = CREATING.lock();
    let windows = app.webview_windows();
    let label = next_label(windows.keys().map(String::as_str));
    let mut config = window_config(app)?;
    config.label = label.clone();
    if let Some(title) = title {
        config.title = title;
    }
    // Cascade from the window the user is looking at; window-state overrides
    // this with the remembered geometry when it has one for the label.
    if let Some(anchor) = target_window(app)
        && let (Ok(pos), Ok(scale)) = (anchor.outer_position(), anchor.scale_factor())
    {
        let pos = pos.to_logical::<f64>(scale);
        config.x = Some(pos.x + CASCADE);
        config.y = Some(pos.y + CASCADE);
        config.center = false;
    }
    app.state::<WindowsState>().set_launch(&label, launch);
    if tab_target.is_some() || hidden_restore {
        #[cfg(target_os = "macos")]
        JOINING_GROUP.lock().push(label.clone());
        // Selecting it in the group shows it; shown before, a window opened over a fullscreen
        // group lands on the desktop and takes the screen there, and an explicit New Tab would
        // briefly flash as a standalone window before joining the group.
        config.visible = false;
    }
    let deferred_show = cfg!(windows) && config.visible;
    let window = build_project_window(app, config);
    drop(creating);
    #[cfg(target_os = "macos")]
    if tab_target.is_some() || hidden_restore {
        let joined = label.clone();
        let _ = app.run_on_main_thread(move || JOINING_GROUP.lock().retain(|l| *l != joined));
    }
    let window = window?;
    if hidden_restore {
        crate::tray::sync(app);
        return Ok(window);
    }
    if let Some(target) = tab_target {
        match crate::window_groups::join(app, target.label(), window.label()) {
            Ok(()) => {
                tracing::debug!(target = target.label(), label = window.label(), "joined window group");
                crate::tray::sync(app);
                return Ok(window);
            }
            Err(error) => {
                tracing::debug!(
                    target = target.label(),
                    label = window.label(),
                    error = %error.message,
                    "cannot join window group"
                );
                // The window was created hidden for tabbing; show it standalone unless it is gone too.
                if window.show().is_err() {
                    return Err(error);
                }
                if explicit_anchor {
                    focus(&window);
                    return Err(error);
                }
            }
        }
    }
    if !deferred_show {
        focus(&window);
    }
    crate::tray::sync(app);
    Ok(window)
}

/// `create_window` off the event-loop thread (building a window from a
/// main-thread callback can deadlock on Windows).
pub fn spawn_window(app: &AppHandle, project: Option<PathBuf>) {
    spawn_window_with(app, project, Vec::new());
}

fn spawn_window_with(app: &AppHandle, project: Option<PathBuf>, files: Vec<PathBuf>) {
    let title = project.as_deref().or(files.first().map(PathBuf::as_path)).and_then(Path::file_name);
    let title = title.map(|n| n.to_string_lossy().into_owned());
    let _ = open_launch_window(app, title, path_launch_of(project, files), false);
}

fn open_launch_window(app: &AppHandle, title: Option<String>, launch: Launch, wait: bool) -> IdeResult<()> {
    if wait {
        return create_window_for(app, title, launch, TabPlacement::Auto).map(|_| ());
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = create_window_for(&app, title, launch, TabPlacement::Auto) {
            tracing::warn!("cannot open window: {}", e.message);
        }
    });
    Ok(())
}

/// How `open_project_window` satisfied the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum OpenOutcome {
    /// Already open in `label`; that window was focused.
    Focused { label: String },
    /// A new window `label` was created and opens the project itself.
    Opened { label: String },
    /// The caller should open the project in its own window.
    Current,
}

/// Opens folder `path` as a project and then `files` in its editor; see [`OpenOutcome`]
/// (`Current`: the caller opens both itself). When `tab_anchor` is set, the opened or
/// already-open project window joins that window's tab group before it is shown.
pub fn open_project_window(
    app: &AppHandle,
    path: &Path,
    new_window: bool,
    files: Vec<PathBuf>,
    tab_anchor: Option<&str>,
) -> IdeResult<OpenOutcome> {
    let root = dunce::canonicalize(path).map_err(|e| IdeError::not_found(format!("{}: {e}", path.display())))?;
    tracing::info!("open_project_window {} new_window={new_window} tab_anchor={tab_anchor:?}", root.display());
    if let Some(w) = find_project_window(app, &root) {
        let anchor = tab_anchor.map(str::to_owned).or_else(|| {
            crate::window_groups::open_in_tab_enabled(app)
                .then(|| crate::window_groups::merge_anchor(app, Some(w.label())).map(|a| a.label().to_owned()))
                .flatten()
        });
        if let Some(anchor) = anchor
            && w.label() != anchor
            && !crate::window_groups::in_same_group(app, &anchor, w.label())
        {
            crate::window_groups::join(app, &anchor, w.label())?;
            if !files.is_empty() {
                send_files(app, &w, files);
            }
        } else if files.is_empty() {
            focus(&w);
        } else {
            send_files(app, &w, files);
        }
        return Ok(OpenOutcome::Focused { label: w.label().to_owned() });
    }
    if let Some(label) = crate::window_groups::wake_dormant_by_path(app, &root, &files, tab_anchor)? {
        return Ok(OpenOutcome::Focused { label });
    }
    if !new_window {
        return Ok(OpenOutcome::Current);
    }
    let placement = tab_anchor.map_or(TabPlacement::Auto, TabPlacement::Anchor);
    let window = create_window_with(app, Some(root), files, placement)?;
    Ok(OpenOutcome::Opened { label: window.label().to_owned() })
}

/// Opens `file` in a forced new window: `project` (None: LightEdit) plus the
/// single file, always creating a window even when the project is already open
/// in another one (unlike [`open_project_window`], which focuses it). Used to
/// detach an editor tab out of its window.
pub fn open_file_in_new_window(app: &AppHandle, project: Option<PathBuf>, file: PathBuf) -> IdeResult<OpenOutcome> {
    tracing::info!("open_file_in_new_window {} project={:?}", file.display(), project);
    let window = create_window_with(app, project, vec![file], TabPlacement::Standalone)?;
    Ok(OpenOutcome::Opened { label: window.label().to_owned() })
}

/// Loose local `files` asked for by window `caller` (File | Open File, a drop on the Welcome
/// screen), routed by [`plan_open`]; returns the files `caller` opens itself.
pub fn open_files_window(app: &AppHandle, caller: &str, files: Vec<PathBuf>) -> Vec<ide_core::IpcPath> {
    let files = files.into_iter().map(|f| dunce::canonicalize(&f).unwrap_or(f)).collect();
    let (steps, here) = plan_open_files(caller, files, &window_holds_with_dormant(app, Some(caller)));
    run_open(app, steps);
    here.into_iter().map(Into::into).collect()
}

/// What a window holds, for routing paths opened from outside (command line, Finder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holds {
    /// Nothing yet (Welcome screen): free to take a launch.
    Nothing,
    LightEdit,
    Project(PathBuf),
    /// A window not holding a local project.
    Other,
}

/// What window `label` holds: its open project, else what its pending launch is about to open.
fn holds(app: &AppHandle, label: &str) -> Holds {
    let state = app.try_state::<AppState>();
    if let Some(project) = state.as_ref().and_then(|s| s.project(label).ok()) {
        return if project.light { Holds::LightEdit } else { Holds::Project(project.root.clone()) };
    }
    pending_holds(app.state::<WindowsState>().pending(label).as_ref())
}

fn pending_holds(launch: Option<&Launch>) -> Holds {
    match launch {
        Some(Launch { project: Some(root), .. }) => Holds::Project(root.to_path_buf()),
        Some(l) if !l.files.is_empty() || l.diff.is_some() => Holds::LightEdit,
        _ => Holds::Nothing,
    }
}

/// One step of opening paths from outside; see [`plan_open`].
#[derive(Debug, PartialEq, Eq)]
pub enum OpenStep {
    /// The window already has the folder open.
    Focus(String),
    /// Files open in this window: in its project, or join its LightEdit session.
    Files(String, Vec<PathBuf>),
    /// A free window opens this (boxed: the enum stays small).
    Launch(String, Box<Launch>),
    /// A new window opens the project folder or (without one) the files in LightEdit.
    New(Option<PathBuf>, Vec<PathBuf>),
}

/// Where a file inside a project goes: a window with it open, or the step opening it.
enum ProjectTarget {
    Window(String),
    Step(usize),
}

/// Routes canonical `paths` (with whether each is a folder) over `windows` (the preferred
/// one first). A folder focuses the window that has it open, else takes a free window,
/// else a new one. A file inside a local project being opened (the deepest root if nested)
/// opens in that project's window; the others join the preferred window when it holds a local
/// project or LightEdit, else the LightEdit window, else a free window or a new one switches to
/// LightEdit for them.
pub fn plan_open(paths: Vec<(PathBuf, bool)>, windows: &[(String, Holds)]) -> Vec<OpenStep> {
    let mut free = windows.iter().filter(|(_, h)| *h == Holds::Nothing).map(|(l, _)| l.clone());
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for (path, is_dir) in paths {
        let list = if is_dir { &mut dirs } else { &mut files };
        if !list.contains(&path) {
            list.push(path);
        }
    }
    let mut steps = Vec::new();
    let mut roots: Vec<(PathBuf, ProjectTarget)> = windows
        .iter()
        .filter_map(|(label, h)| match h {
            Holds::Project(root) => Some((root.clone(), ProjectTarget::Window(label.clone()))),
            _ => None,
        })
        .collect();
    for dir in dirs {
        if let Some((label, _)) = windows.iter().find(|(_, h)| matches!(h, Holds::Project(root) if *root == dir)) {
            steps.push(OpenStep::Focus(label.clone()));
            continue;
        }
        roots.push((dir.clone(), ProjectTarget::Step(steps.len())));
        steps.push(match free.next() {
            Some(label) => OpenStep::Launch(label, Box::new(path_launch_of(Some(dir), Vec::new()))),
            None => OpenStep::New(Some(dir), Vec::new()),
        });
    }
    let mut in_windows: Vec<(String, Vec<PathBuf>)> = Vec::new();
    let mut loose = Vec::new();
    for file in files {
        let deepest =
            roots.iter().filter(|(root, _)| file.starts_with(root)).max_by_key(|(root, _)| root.components().count());
        match deepest.map(|(_, target)| target) {
            Some(ProjectTarget::Window(label)) => match in_windows.iter_mut().find(|(l, _)| l == label) {
                Some((_, list)) => list.push(file),
                None => in_windows.push((label.clone(), vec![file])),
            },
            Some(ProjectTarget::Step(i)) => match &mut steps[*i] {
                OpenStep::Launch(_, launch) => launch.files.push(file.into()),
                OpenStep::New(_, list) => list.push(file),
                OpenStep::Focus(_) | OpenStep::Files(..) => {
                    unreachable!("folders opened by the plan launch or open")
                }
            },
            None => loose.push(file),
        }
    }
    let preferred = windows.first().filter(|(_, h)| matches!(h, Holds::Project(_) | Holds::LightEdit));
    let light = windows.iter().find(|(_, h)| *h == Holds::LightEdit);
    match preferred.or(light) {
        Some((label, _)) if !loose.is_empty() => {
            let files = std::mem::take(&mut loose);
            match in_windows.iter_mut().find(|(l, _)| l == label) {
                Some((_, list)) => list.extend(files),
                None => in_windows.push((label.clone(), files)),
            }
        }
        _ => {}
    }
    steps.extend(in_windows.into_iter().map(|(label, files)| OpenStep::Files(label, files)));
    if !loose.is_empty() {
        steps.push(match free.next() {
            Some(label) => OpenStep::Launch(label, Box::new(path_launch_of(None, loose))),
            None => OpenStep::New(None, loose),
        });
    }
    steps
}

fn path_launch_of(project: Option<PathBuf>, files: Vec<PathBuf>) -> Launch {
    Launch {
        project: project.map(Into::into),
        files: files.into_iter().map(Into::into).collect(),
        ..Default::default()
    }
}

/// [`plan_open`] for loose `files` asked for by window `caller` (listed first in `windows`):
/// no other free window takes them. Returns the steps for other windows and the files
/// `caller` opens itself (in its LightEdit session, or turning into one).
pub fn plan_open_files(
    caller: &str,
    files: Vec<PathBuf>,
    windows: &[(String, Holds)],
) -> (Vec<OpenStep>, Vec<PathBuf>) {
    let windows: Vec<_> = windows.iter().filter(|(l, h)| l == caller || *h != Holds::Nothing).cloned().collect();
    let mut here = Vec::new();
    let mut steps = Vec::new();
    for step in plan_open(files.into_iter().map(|f| (f, false)).collect(), &windows) {
        match step {
            OpenStep::Files(label, files) if label == caller => here.extend(files),
            OpenStep::Launch(label, launch) if label == caller => here.extend(launch.files.into_iter().map(|f| f.0)),
            step => steps.push(step),
        }
    }
    (steps, here)
}

/// Canonical existing `paths` with whether each is a folder; the others are logged and dropped.
fn resolve(paths: Vec<PathBuf>) -> Vec<(PathBuf, bool)> {
    paths
        .into_iter()
        .filter_map(|path| match dunce::canonicalize(&path) {
            Ok(p) => {
                let is_dir = p.is_dir();
                Some((p, is_dir))
            }
            Err(e) => {
                tracing::warn!("cannot open {}: {e}", path.display());
                None
            }
        })
        .collect()
}

/// Opens paths from Finder's Open With or the Dock:
/// see [`plan_open`]; the focused window is the preferred free one.
#[cfg(target_os = "macos")]
pub fn open_paths(app: &AppHandle, paths: Vec<PathBuf>) {
    open_paths_at(app, paths, &[]);
}

fn open_paths_at(app: &AppHandle, paths: Vec<PathBuf>, positions: &[FilePosition]) {
    let (existing, missing): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.exists());
    if !missing.is_empty() {
        let paths = missing.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join("\n");
        app.state::<AppState>().sink.emit(ide_core::IdeEvent::Notify {
            level: ide_core::event::NotifyLevel::Warning,
            title: "Cannot open path".into(),
            body: Some(format!("The path does not exist:\n{paths}")),
        });
    }
    let preferred = target_window(app).map(|w| w.label().to_owned());
    if let Err(error) = run_open_at(
        app,
        plan_open(resolve(existing), &window_holds_with_dormant(app, preferred.as_deref())),
        positions,
        false,
    ) {
        tracing::warn!("cannot open window: {}", error.message);
    }
}

/// Local project roots currently open in desktop windows, focused window first.
pub(crate) fn open_project_roots(app: &AppHandle) -> Vec<PathBuf> {
    let preferred = target_window(app).map(|w| w.label().to_owned());
    let mut roots = Vec::new();
    for (_, held) in window_holds(app, preferred.as_deref()) {
        if let Holds::Project(root) = held
            && !roots.contains(&root)
        {
            roots.push(root);
        }
    }
    roots
}

/// Label of the open window holding `project_root`, preferring the focused window.
pub(crate) fn project_window_label(app: &AppHandle, project_root: &Path) -> Option<String> {
    let preferred = target_window(app).map(|w| w.label().to_owned());
    window_holds(app, preferred.as_deref()).into_iter().find_map(|(label, held)| match held {
        Holds::Project(root) if root == project_root => Some(label),
        _ => None,
    })
}

/// Brings the window `label` to the foreground (runs on the main thread).
pub(crate) fn focus_window(app: &AppHandle, label: &str) {
    let handle = app.clone();
    let label = label.to_owned();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = handle.get_webview_window(&label) {
            focus(&w);
        }
    });
}

/// Focuses the window holding `project_root` and opens `file` at 1-based `line` / `column`.
pub(crate) fn open_file_in_project_window(
    app: &AppHandle,
    project_root: &Path,
    file: PathBuf,
    line: Option<u32>,
    column: Option<u32>,
) -> IdeResult<()> {
    let label = project_window_label(app, project_root)
        .ok_or_else(|| ide_core::IdeError::not_found("Project window is no longer open"))?;
    let positions = line.map(|l| FilePosition {
        path: ide_core::IpcPath::from(file.clone()),
        line: l.saturating_sub(1),
        column: column.unwrap_or(1).saturating_sub(1),
    });
    let slice = positions.as_slice();
    match app.get_webview_window(&label) {
        Some(w) => send_files_at(app, &w, vec![file], slice),
        None => app.state::<WindowsState>().add_files_at(&label, vec![file], slice),
    }
    Ok(())
}

/// What each window holds, `preferred` first.
fn window_holds(app: &AppHandle, preferred: Option<&str>) -> Vec<(String, Holds)> {
    let mut labels = project_window_labels(app);
    if let Some(i) = preferred.and_then(|p| labels.iter().position(|l| l == p)) {
        let first = labels.remove(i);
        labels.insert(0, first);
    }
    labels.into_iter().map(|l| (l.clone(), holds(app, &l))).collect()
}

/// Like [`window_holds`], plus dormant tabs so CLI/Finder/File routing wakes a dormant project
/// instead of loading it into a free Welcome window or opening its files in another project.
fn window_holds_with_dormant(app: &AppHandle, preferred: Option<&str>) -> Vec<(String, Holds)> {
    let mut out = window_holds(app, preferred);
    if let Some(state) = app.try_state::<WindowsState>() {
        for (label, dormant) in state.dormant_entries() {
            let root = dunce::canonicalize(&dormant.path).unwrap_or(dormant.path);
            out.push((label, Holds::Project(root)));
        }
    }
    out
}

/// Opens external paths while the app is starting, before `main` exists: it takes them as its launch.
pub fn open_paths_at_launch(app: &AppHandle, paths: Vec<PathBuf>) {
    let main = pending_holds(app.state::<WindowsState>().pending(MAIN).as_ref());
    run_open(app, plan_open(resolve(paths), &[(MAIN.to_owned(), main)]));
}

fn run_open(app: &AppHandle, steps: Vec<OpenStep>) {
    if let Err(error) = run_open_at(app, steps, &[], false) {
        tracing::warn!("cannot open window: {}", error.message);
    }
}

/// CLI workers wait for new windows so the next request can route to them.
pub(crate) fn run_open_at(
    app: &AppHandle,
    steps: Vec<OpenStep>,
    positions: &[FilePosition],
    wait_for_window: bool,
) -> IdeResult<()> {
    let windows = app.state::<WindowsState>();
    for step in steps {
        match step {
            OpenStep::Focus(label) => {
                if let Some(dormant) = windows.dormant(&label) {
                    crate::window_groups::wake_dormant_by_path(app, &dormant.path, &[], None)?;
                } else if let Some(w) = app.get_webview_window(&label) {
                    focus(&w);
                }
            }
            OpenStep::Files(label, files) => {
                if let Some(dormant) = windows.dormant(&label) {
                    let wake_files: &[PathBuf] = if positions.is_empty() { &files } else { &[] };
                    if let Some(live_label) =
                        crate::window_groups::wake_dormant_by_path(app, &dormant.path, wake_files, None)?
                        && !positions.is_empty()
                    {
                        match app.get_webview_window(&live_label) {
                            Some(w) => send_files_at(app, &w, files, positions),
                            None => windows.add_files_at(&live_label, files, positions),
                        }
                    }
                } else {
                    match app.get_webview_window(&label) {
                        Some(w) => send_files_at(app, &w, files, positions),
                        None => windows.add_files_at(&label, files, positions),
                    }
                }
            }
            OpenStep::Launch(label, mut launch) => {
                if let Some(root) = launch.project.as_deref() {
                    let canonical = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                    let files: Vec<PathBuf> = launch.files.iter().map(|p| PathBuf::from(p.as_os_str())).collect();
                    let wake_files: &[PathBuf] = if positions.is_empty() { &files } else { &[] };
                    if let Some(live_label) =
                        crate::window_groups::wake_dormant_by_path(app, &canonical, wake_files, None)?
                    {
                        if !positions.is_empty() && !files.is_empty() {
                            match app.get_webview_window(&live_label) {
                                Some(w) => send_files_at(app, &w, files, positions),
                                None => windows.add_files_at(&live_label, files, positions),
                            }
                        }
                        continue;
                    }
                }
                launch.add_positions(positions);
                windows.set_launch(&label, *launch);
                if let Some(w) = app.get_webview_window(&label) {
                    let _ = app.emit_to(&label, LAUNCH_EVENT, ());
                    focus(&w);
                }
            }
            OpenStep::New(project, files) => {
                if let Some(root) = project.as_deref() {
                    let canonical = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                    let wake_files: &[PathBuf] = if positions.is_empty() { &files } else { &[] };
                    if let Some(label) = crate::window_groups::wake_dormant_by_path(app, &canonical, wake_files, None)?
                    {
                        if !positions.is_empty() {
                            match app.get_webview_window(&label) {
                                Some(w) => send_files_at(app, &w, files, positions),
                                None => windows.add_files_at(&label, files, positions),
                            }
                        }
                        continue;
                    }
                }
                let title = project.as_deref().or(files.first().map(PathBuf::as_path)).and_then(Path::file_name);
                let title = title.map(|n| n.to_string_lossy().into_owned());
                let mut launch = path_launch_of(project, files);
                launch.add_positions(positions);
                open_launch_window(app, title, launch, wait_for_window)?;
            }
        }
    }
    Ok(())
}

/// Local files and folders of the URLs macOS asks the app to open (Finder's Open With, the Dock).
#[cfg(target_os = "macos")]
pub fn opened_paths(urls: &[tauri::Url]) -> Vec<PathBuf> {
    urls.iter().filter_map(|u| u.to_file_path().ok()).collect()
}

/// What a window opens for a command-line path: a folder as its project, a file in LightEdit.
pub fn path_launch(path: PathBuf) -> Launch {
    let is_dir = path.is_dir();
    launch_for(path, is_dir)
}

/// [`path_launch`] once the path is known to be a folder or not.
fn launch_for(path: PathBuf, is_dir: bool) -> Launch {
    if !is_dir {
        Launch { files: vec![path.into()], ..Default::default() }
    } else {
        Launch { project: Some(path.into()), ..Default::default() }
    }
}

/// Route a second instance's launch request through the running app.
pub fn on_second_instance(app: &AppHandle, args: Vec<String>, cwd: String) {
    if app.state::<WindowsState>().cli.lock().push(args, cwd) {
        drain_cli(app);
    }
}

fn dispatch_cli(app: &AppHandle, args: Vec<String>, cwd: String) {
    if cli::requests_new_window(&args) {
        if let Err(error) = create_window(app, None) {
            report_cli_error(app, error);
        }
        return;
    }
    if args.iter().any(|arg| arg == crate::jump_list::OPEN_RECENT_ARG)
        && let Some(path) = cli_path(&args, Path::new(&cwd)).filter(|path| path.exists())
    {
        let target = target_window(app)
            .filter(|window| auxiliary_parent(window.label()).is_none())
            .or_else(|| project_window_labels(app).into_iter().find_map(|label| app.get_webview_window(&label)));
        if let Some(window) = target {
            let _ = app.emit_to(
                window.label(),
                crate::menu::MENU_EVENT,
                crate::menu::MenuRoute {
                    action: crate::menu::OPEN_RECENT_ACTION.into(),
                    arg: Some(ide_core::ipc_path::to_ipc(&path)),
                },
            );
            focus(&window);
            return;
        }
    }
    match cli_launch(&args, Path::new(&cwd)) {
        Ok(Some(Launch { diff: Some(diff), .. })) => {
            if let Err(error) = open_diff_files_at(app, *diff, true) {
                report_cli_error(app, error);
            }
        }
        Ok(Some(launch)) => {
            let preferred = target_window(app).map(|w| w.label().to_owned());
            let positions = launch.positions.clone();
            let plan = plan_cli_launch(launch, &window_holds_with_dormant(app, preferred.as_deref()));
            if let Err(error) = run_open_at(app, plan, &positions, true) {
                report_cli_error(app, error);
            }
        }
        Ok(None) => focus_any(app),
        Err(error) => report_cli_error(app, error),
    }
}

/// Focuses the window the user last looked at, else opens a new one.
fn focus_any(app: &AppHandle) {
    if let Some(w) = target_window(app) {
        focus(&w);
    } else {
        spawn_window(app, None);
    }
}

/// Opens the installed command's targets, carrying each file's position with its launch.
pub fn open_targets(app: &AppHandle, targets: Vec<ide_cli::Target>) {
    if targets.is_empty() {
        return focus_any(app);
    }
    let positions = target_positions(&targets);
    open_paths_at(app, targets.into_iter().map(|t| t.path).collect(), &positions);
}

fn target_positions(targets: &[ide_cli::Target]) -> Vec<FilePosition> {
    targets
        .iter()
        .filter_map(|t| {
            let line = t.line?;
            if t.path.is_dir() {
                return None;
            }
            let path = dunce::canonicalize(&t.path).unwrap_or_else(|_| t.path.clone());
            Some(FilePosition {
                path: path.into(),
                line: line.saturating_sub(1),
                column: t.column.map_or(0, |c| c.saturating_sub(1)),
            })
        })
        .collect()
}

/// Opens the command's local diff pair in a local project window, never an auxiliary window.
pub(crate) fn open_diff_files(app: &AppHandle, diff: DiffFilesLaunch) {
    if let Err(error) = open_diff_files_at(app, diff, false) {
        tracing::warn!("cannot open window: {}", error.message);
    }
}

fn open_diff_files_at(app: &AppHandle, diff: DiffFilesLaunch, wait_for_window: bool) -> IdeResult<()> {
    let local = |window: &WebviewWindow| {
        auxiliary_parent(window.label()).is_none()
            && matches!(holds(app, window.label()), Holds::Nothing | Holds::Project(_) | Holds::LightEdit)
    };
    let target = target_window(app).filter(local).or_else(|| {
        project_window_labels(app).into_iter().filter_map(|label| app.get_webview_window(&label)).find(local)
    });
    if let Some(window) = target {
        app.state::<WindowsState>().add_diff(window.label(), diff);
        let _ = app.emit_to(window.label(), LAUNCH_EVENT, ());
        focus(&window);
        Ok(())
    } else {
        let launch = Launch { diff: Some(Box::new(diff)), ..Default::default() };
        open_launch_window(app, None, launch, wait_for_window)
    }
}

/// An explicit project owns the requested files, including sources outside its root.
fn plan_cli_launch(launch: Launch, windows: &[(String, Holds)]) -> Vec<OpenStep> {
    let files: Vec<_> = launch.files.into_iter().map(|f| f.0).collect();
    let Some(project) = launch.project else {
        return plan_open(files.into_iter().map(|f| (f, false)).collect(), windows);
    };
    plan_open(vec![(project.0, true)], windows)
        .into_iter()
        .map(|step| match step {
            OpenStep::Focus(label) if !files.is_empty() => OpenStep::Files(label, files.clone()),
            OpenStep::Launch(label, mut pending) => {
                pending.files.extend(files.iter().cloned().map(Into::into));
                OpenStep::Launch(label, pending)
            }
            OpenStep::New(root, _) => OpenStep::New(root, files.clone()),
            step => step,
        })
        .collect()
}

/// Drain requests received while the first window was being initialized.
pub fn ready_for_cli(app: &AppHandle) {
    if app.state::<WindowsState>().cli.lock().ready() {
        drain_cli(app);
    }
}

fn drain_cli(app: &AppHandle) {
    let app = app.clone();
    // Creating a webview must not block the event-loop thread. Finish each creation
    // before routing the next request so a not-yet-visible window can be reused.
    tauri::async_runtime::spawn_blocking(move || {
        loop {
            let request = app.state::<WindowsState>().cli.lock().next();
            let Some((args, cwd)) = request else { break };
            dispatch_cli(&app, args, cwd);
        }
    });
}

/// Next / Previous Window (⌘` / ⇧⌘` on macOS) on every OS: steps through every window, not just
/// project windows, so a diff opened in a new window can be reached. Project windows count even
/// when hidden (a background tab of a window group: [`focus`] selects it); any other window only
/// while it is shown.
pub fn cycle(app: &AppHandle, current: &str, forward: bool) {
    let windows = app.webview_windows();
    let order = window_cycle_order(
        windows
            .iter()
            .filter(|(label, w)| auxiliary_parent(label).is_none() || w.is_visible().unwrap_or(false))
            .map(|(label, _)| label.as_str()),
    );
    if let Some(w) = cycle_target(&order, current, forward).and_then(|l| windows.get(&l)) {
        focus(w);
    }
}

/// The order window cycling steps through: each project window followed by its auxiliary windows
/// (diff, editor, Settings, …). Built from every label it is given and drops none, so a new kind
/// of window is reachable without being listed anywhere: an auxiliary window sorts under its
/// parent's label, anything else as a project window.
pub fn window_cycle_order<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut order: Vec<String> = labels.into_iter().map(str::to_owned).collect();
    order.sort_by_key(|label| {
        let parent = auxiliary_parent(label);
        (order_key(parent.unwrap_or(label)), parent.is_some(), order_key(label))
    });
    order
}

/// An auxiliary window to open over its parent.
pub struct AuxWindow {
    pub kind: AuxKind,
    pub title: &'static str,
    pub size: (f64, f64),
    pub min_size: (f64, f64),
    pub launch: Launch,
    /// `#rrggbb` painted until the page has loaded (the theme's frame colour).
    pub background: Option<String>,
}

/// Opens an auxiliary window of `caller`'s project window, centred over it. A matching window
/// receives the new launch ([`LAUNCH_EVENT`]) and is focused.
/// Releases a [`WindowsState::begin_creating`] claim once the window exists (or failed to).
struct CreatingWindow<'a> {
    state: &'a WindowsState,
    label: String,
}

impl Drop for CreatingWindow<'_> {
    fn drop(&mut self) {
        self.state.creating.lock().remove(&self.label);
    }
}

pub fn open_auxiliary_window(app: &AppHandle, caller: &WebviewWindow, aux: AuxWindow) -> IdeResult<()> {
    // Asked from an auxiliary window itself: open it for that window's parent.
    let parent_label = auxiliary_parent(caller.label()).unwrap_or(caller.label()).to_owned();
    if aux.kind.needs_project() {
        let state = app.state::<AppState>();
        if state.project(&parent_label).is_err() {
            return Err(IdeError::not_found("no project is open"));
        }
    }
    let windows = app.state::<WindowsState>();
    let label = if let Some(diff) = aux.launch.diff_window.as_deref() {
        format!("diff-{parent_label}-{}", diff_window_id(diff))
    } else if aux.kind.multiple() {
        format!("{}-{parent_label}-{}", aux.kind.name(), windows.aux_serial.fetch_add(1, Ordering::Relaxed))
    } else {
        format!("{}-{parent_label}", aux.kind.name())
    };
    // Already being built for an earlier request: that window shows and focuses itself. Claimed
    // before the check below, so a request arriving as the build finishes finds the window.
    let Some(_creating) = windows.begin_creating(&label) else {
        if aux.launch != Launch::default() {
            windows.set_launch(&label, aux.launch);
        }
        return Ok(());
    };
    if let Some(existing) = app.get_webview_window(&label) {
        if aux.launch != Launch::default() {
            windows.set_launch(&label, aux.launch);
            let _ = app.emit_to(label.as_str(), LAUNCH_EVENT, ());
        }
        focus(&existing);
        return Ok(());
    }
    let parent = app.get_webview_window(&parent_label).ok_or_else(|| IdeError::not_found("no parent window"))?;
    let mut config = window_config(app)?;
    config.label = label.clone();
    config.title = aux.title.into();
    // Frameless on Windows and Linux like project windows (tauri.<os>.conf.json): the page draws
    // the title bar in the app theme instead of a system caption that follows the OS theme.
    #[cfg(target_os = "macos")]
    let macos_geom = aux_geometry_for(app, &windows, aux.kind, aux.size, aux.min_size);
    #[cfg(target_os = "macos")]
    {
        (config.width, config.height) = (macos_geom.width, macos_geom.height);
    }
    #[cfg(not(target_os = "macos"))]
    {
        (config.width, config.height) = aux.size;
    }
    (config.min_width, config.min_height) = (Some(aux.min_size.0), Some(aux.min_size.1));
    config.center = false;
    config.visible = false;
    config.maximized = false;
    config.fullscreen = false;
    config.drag_drop_enabled = false;
    // Paint the theme's frame colour before the page loads.
    if let Some(color) =
        aux.background.as_deref().and_then(hex_color).or_else(|| default_aux_frame_color(app, &parent, &parent_label))
    {
        config.background_color = Some(color);
    }
    windows.set_launch(&label, aux.launch);
    #[cfg(target_os = "linux")]
    crate::linux_window_state::prepare(app, &mut config);
    let builder = WebviewWindowBuilder::from_config(app, &config);
    // Windows: an owned child (WS_POPUP) of a borderless parent gets no DWM
    // shadow, leaving the frameless window flat against its parent.
    // Ownership is tracked by the `<kind>-<parent>` label instead
    // (parent-close cleanup, menu modality), so only Linux keeps the native
    // parent link. AppKit child windows can disappear when dragged to another
    // display's Space, so macOS keeps it too. Linux links only dialogs: the
    // window manager keeps a child above its parent, so a diff, comparison,
    // editor or deployment window would cover the project window that Jump to
    // Source raises and focuses (IDEA's diff windows are independent frames).
    #[cfg(target_os = "linux")]
    let builder = builder.and_then(|b| if aux.kind.dialog() { b.parent(&parent) } else { Ok(b) });
    let dev_origin = dev_url_origin(app);
    let window = builder
        .and_then(|b| {
            macos_webview_configuration(app, webview_profile(app, b))
                .on_navigation(move |next| workbench_navigation(dev_origin.as_deref(), next))
                .on_new_window(open_popup_in_browser)
                .build()
        })
        .map_err(|e| {
            windows.forget(&label);
            IdeError::internal(format!("cannot create {} window: {e}", aux.kind.name()))
        })?;
    #[cfg(target_os = "linux")]
    decorate_csd(&window);
    #[cfg(target_os = "macos")]
    {
        suppress_window_writing_tools_affordance(&window);
        crate::macos::install_webview_key_handlers(&window);
        crate::page_swipe::install(&window);
    }
    apply_zoom(app, &window);
    #[cfg(target_os = "macos")]
    align_titlebar(app, &window, false);
    // Fit size and position to the parent's current display before showing.
    #[cfg(target_os = "macos")]
    {
        if let Err(e) =
            fit_over_parent(&window, &parent, (macos_geom.width, macos_geom.height), aux.min_size, macos_geom.maximized)
        {
            tracing::warn!("cannot fit {} window: {e}", aux.kind.name());
        }
        track_auxiliary_geometry(&window, aux.kind, aux.size, aux.min_size);
    }
    #[cfg(not(target_os = "macos"))]
    if let Err(e) = place_over_parent(&window, &parent) {
        tracing::warn!("cannot place {} window: {e}", aux.kind.name());
    }
    focus(&window);
    Ok(())
}

/// Effective appearance settings of project window `parent_label`.
fn effective_appearance(app: &AppHandle, parent_label: &str) -> Option<AppearanceSettings> {
    let state = app.try_state::<AppState>()?;
    Some(match state.host.project(parent_label) {
        Ok(p) => p.settings.effective().appearance,
        Err(_) => state.global_settings.effective().appearance,
    })
}

fn default_aux_frame_color(app: &AppHandle, parent: &WebviewWindow, parent_label: &str) -> Option<Color> {
    let appearance = effective_appearance(app, parent_label)?;
    let os_dark =
        (appearance.sync_with_os || appearance.theme == "system") && parent.theme().is_ok_and(|t| t == Theme::Dark);
    Some(frame_color(&appearance, os_dark))
}

/// Whether `parent_label` opens Settings in its own native window.
pub fn settings_in_separate_window(app: &AppHandle, parent_label: &str) -> bool {
    effective_appearance(app, parent_label).is_none_or(|a| a.settings_in_separate_window)
}

fn menu_settings_launch<'a>(
    target_label: &'a str,
    has_pending_launch: bool,
    separate_window: bool,
    action: &str,
    arg: Option<String>,
) -> Option<(&'a str, Option<String>, bool)> {
    let parent_label = auxiliary_parent(target_label).unwrap_or(target_label);
    if has_pending_launch || !separate_window {
        return None;
    }
    let (page, new_projects) = match action {
        "file.settings" => (arg, false),
        "file.newProjectsSettings" => (Some(arg.unwrap_or_else(|| "languages.java".into())), true),
        _ => return None,
    };
    Some((parent_label, page, new_projects))
}

/// Opens Settings directly from a native menu click when separate-window mode is enabled,
/// avoiding a round-trip through the parent window's JS thread.
pub fn open_settings_from_menu(app: &AppHandle, target: &WebviewWindow, action: &str, arg: Option<String>) -> bool {
    let parent_label = auxiliary_parent(target.label()).unwrap_or(target.label());
    let has_pending = app.state::<WindowsState>().pending(parent_label).is_some();
    let separate = settings_in_separate_window(app, parent_label);
    let Some((parent_label, page, new_projects)) =
        menu_settings_launch(target.label(), has_pending, separate, action, arg)
    else {
        return false;
    };
    let Some(parent) = app.get_webview_window(parent_label) else {
        return false;
    };
    match open_settings_window(app, &parent, page, new_projects, None) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("settings window unavailable from menu, falling back to frontend: {e}");
            false
        }
    }
}

/// Opens (or focuses) the settings window of `parent` showing `page`: a
/// separate window centred over its parent, sized like IDEA's Settings.
pub fn open_settings_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    page: Option<String>,
    new_projects: bool,
    background: Option<String>,
) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Settings,
            title: "Settings",
            size: AuxKind::Settings.default_size(),
            min_size: AuxKind::Settings.min_size(),
            launch: Launch { settings_page: page, new_projects, ..Default::default() },
            background,
        },
    )
}

/// Opens a window listing the files that differ between two revisions (Compare with Local and
/// friends), next to its project window like IDEA's diff windows.
pub fn open_comparison_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    comparison: ComparisonLaunch,
    background: Option<String>,
) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Comparison,
            title: "Compare",
            size: AuxKind::Comparison.default_size(),
            min_size: AuxKind::Comparison.min_size(),
            launch: Launch { comparison: Some(Box::new(comparison)), ..Default::default() },
            background,
        },
    )
}

fn diff_window_id(diff: &DiffLaunch) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (&diff.path, &diff.left, &diff.middle, &diff.right).hash(&mut hasher);
    hasher.finish()
}

/// Opens a window showing one diff of the project ("Show Diff in New Window"), like IDEA's
/// diff window next to the Commit tool window.
pub fn open_diff_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    diff: DiffLaunch,
    background: Option<String>,
) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Diff,
            title: "Diff",
            size: AuxKind::Diff.default_size(),
            min_size: AuxKind::Diff.min_size(),
            launch: Launch { diff_window: Some(Box::new(diff)), ..Default::default() },
            background,
        },
    )
}

/// Opens a lightweight editor window for `editor.path` ("Open in New Window"), sharing the
/// parent's project documents and language servers.
pub fn open_editor_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    editor: EditorLaunch,
    background: Option<String>,
) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Editor,
            title: "Editor",
            size: AuxKind::Editor.default_size(),
            min_size: AuxKind::Editor.min_size(),
            launch: Launch { editor: Some(Box::new(editor)), ..Default::default() },
            background,
        },
    )
}

/// Opens (or focuses and hands over to) the project window's Sync with Deployed window: local
/// files next to their copies on a deployment server, like IDEA's.
pub fn open_deployment_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    server: String,
    paths: Vec<PathBuf>,
    background: Option<String>,
) -> IdeResult<()> {
    let paths = paths.into_iter().map(Into::into).collect();
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Deployment,
            title: "Sync with Deployed",
            size: AuxKind::Deployment.default_size(),
            min_size: AuxKind::Deployment.min_size(),
            launch: Launch { deployment: Some(DeploymentLaunch { server, paths }), ..Default::default() },
            background,
        },
    )
}

/// Opens (or focuses) the New Project window of `parent`'s project window: a separate window
/// centred over it, so the wizard can be moved and sized on its own.
pub fn open_new_project_window(app: &AppHandle, parent: &WebviewWindow, background: Option<String>) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::NewProject,
            title: "New Project",
            size: AuxKind::NewProject.default_size(),
            min_size: AuxKind::NewProject.min_size(),
            launch: Launch::default(),
            background,
        },
    )
}

/// Opens (or focuses, filling in `url`) the Get from VCS window of `parent`'s project window.
pub fn open_clone_window(
    app: &AppHandle,
    parent: &WebviewWindow,
    url: Option<String>,
    background: Option<String>,
) -> IdeResult<()> {
    open_auxiliary_window(
        app,
        parent,
        AuxWindow {
            kind: AuxKind::Clone,
            title: "Get from Version Control",
            size: AuxKind::Clone.default_size(),
            min_size: AuxKind::Clone.min_size(),
            launch: Launch { clone_url: url.filter(|u| !u.trim().is_empty()), ..Default::default() },
            background,
        },
    )
}

#[cfg(any(target_os = "macos", test))]
fn resolve_aux_geometry(saved: Option<AuxGeometry>, default_size: (f64, f64), min_size: (f64, f64)) -> AuxGeometry {
    match saved.filter(|g| g.width.is_finite() && g.height.is_finite() && g.width > 0.0 && g.height > 0.0) {
        Some(g) => {
            AuxGeometry { width: g.width.max(min_size.0), height: g.height.max(min_size.1), maximized: g.maximized }
        }
        None => AuxGeometry {
            width: default_size.0.max(min_size.0),
            height: default_size.1.max(min_size.1),
            maximized: false,
        },
    }
}

#[cfg(target_os = "macos")]
fn aux_state_path(app: &AppHandle) -> Option<PathBuf> {
    ide_host::data_dirs::config_dir(&app.config().identifier).ok().map(|dir| dir.join(AUX_STATE_FILE))
}

#[cfg(target_os = "macos")]
fn load_aux_geometry_map(path: &Path) -> HashMap<String, AuxGeometry> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, AuxGeometry>>(&bytes).ok())
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn aux_geometry_for(
    app: &AppHandle,
    windows: &WindowsState,
    kind: AuxKind,
    default_size: (f64, f64),
    min_size: (f64, f64),
) -> AuxGeometry {
    let mut guard = windows.aux_geometry.lock();
    let map = guard.get_or_insert_with(|| aux_state_path(app).map_or_else(HashMap::new, |p| load_aux_geometry_map(&p)));
    resolve_aux_geometry(map.get(kind.name()).copied(), default_size, min_size)
}

#[cfg(target_os = "macos")]
pub fn flush_auxiliary_geometry(app: &AppHandle) {
    let Some(path) = aux_state_path(app) else { return };
    let Some(snapshot) = app.try_state::<WindowsState>().and_then(|w| w.aux_geometry.lock().clone()) else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = ide_vfs::write_atomic(&path, &bytes);
    }
}

#[cfg(target_os = "macos")]
fn same_cocoa_frame(a: objc2_foundation::NSRect, b: objc2_foundation::NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() <= 2.0
        && (a.origin.y - b.origin.y).abs() <= 2.0
        && (a.size.width - b.size.width).abs() <= 2.0
        && (a.size.height - b.size.height).abs() <= 2.0
}

#[cfg(target_os = "macos")]
fn track_auxiliary_geometry(window: &WebviewWindow, kind: AuxKind, default_size: (f64, f64), min_size: (f64, f64)) {
    let tracked = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Resized(_) => {
            if objc2::MainThreadMarker::new().is_none() {
                return;
            }
            let Ok(ptr) = tracked.ns_window() else { return };
            let ns_win = unsafe { &*ptr.cast::<objc2_app_kit::NSWindow>() };
            if !ns_win.isVisible()
                || ns_win.isMiniaturized()
                || ns_win.styleMask().contains(objc2_app_kit::NSWindowStyleMask::FullScreen)
            {
                return;
            }
            let frame = ns_win.frame();
            let content = ns_win.contentRectForFrameRect(frame);
            let maximized = ns_win.screen().is_some_and(|s| same_cocoa_frame(frame, s.visibleFrame()));
            let Some(state) = tracked.try_state::<WindowsState>() else { return };
            let mut guard = state.aux_geometry.lock();
            let map = guard.get_or_insert_with(|| {
                aux_state_path(tracked.app_handle()).map_or_else(HashMap::new, |p| load_aux_geometry_map(&p))
            });
            let entry = map.entry(kind.name().to_owned()).or_insert(AuxGeometry {
                width: default_size.0.max(min_size.0),
                height: default_size.1.max(min_size.1),
                maximized: false,
            });
            entry.maximized = maximized;
            if !maximized && content.size.width >= min_size.0 && content.size.height >= min_size.1 {
                entry.width = content.size.width;
                entry.height = content.size.height;
            }
        }
        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
            let app = tracked.app_handle().clone();
            let Some(path) = aux_state_path(&app) else { return };
            let Some(snapshot) = app.try_state::<WindowsState>().and_then(|w| w.aux_geometry.lock().clone()) else {
                return;
            };
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = ide_vfs::write_atomic(&path, &bytes);
                }
            }));
        }
        _ => {}
    });
}

/// Fit outer bounds in AppKit's global bottom-left point space, centred over `parent` inside
/// `visible` (`NSScreen::visibleFrame`) and clamped to `[min_size, visible]`.
#[cfg(any(target_os = "macos", test))]
fn cocoa_fit_bounds(
    parent: (f64, f64, f64, f64),
    size: (f64, f64),
    min_size: (f64, f64),
    visible: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let parent_td = (parent.0, -(parent.1 + parent.3), parent.2, parent.3);
    let work_td = (visible.0, -(visible.1 + visible.3), visible.2, visible.3);
    let fitted = fit_bounds(parent_td, size, min_size, work_td);
    (fitted.0, -(fitted.1 + fitted.3), fitted.2, fitted.3)
}

/// Synchronously fits and centres `window` over `parent` on `parent`'s `NSScreen` in AppKit
/// logical points, avoiding `tao`'s async main-queue position/size race across mixed-DPI displays.
#[cfg(target_os = "macos")]
fn fit_over_parent(
    window: &WebviewWindow,
    parent: &WebviewWindow,
    desired_size: (f64, f64),
    min_size: (f64, f64),
    maximized: bool,
) -> tauri::Result<()> {
    let target = window.clone();
    let owner = parent.clone();
    let apply = move || {
        let mtm = objc2::MainThreadMarker::new().expect("AppKit main thread");
        let (Ok(win_ptr), Ok(parent_ptr)) = (target.ns_window(), owner.ns_window()) else {
            return;
        };
        let win_ns = unsafe { &*win_ptr.cast::<objc2_app_kit::NSWindow>() };
        let parent_ns = unsafe { &*parent_ptr.cast::<objc2_app_kit::NSWindow>() };
        let Some(screen) = parent_ns.screen().or_else(|| objc2_app_kit::NSScreen::mainScreen(mtm)) else {
            return;
        };
        let visible = screen.visibleFrame();
        let parent_frame = parent_ns.frame();
        let win_frame = win_ns.frame();
        let content = win_ns.contentRectForFrameRect(win_frame);
        let frame = (
            (win_frame.size.width - content.size.width).max(0.0),
            (win_frame.size.height - content.size.height).max(0.0),
        );
        let bounds = if maximized {
            (visible.origin.x, visible.origin.y, visible.size.width, visible.size.height)
        } else {
            cocoa_fit_bounds(
                (parent_frame.origin.x, parent_frame.origin.y, parent_frame.size.width, parent_frame.size.height),
                (desired_size.0 + frame.0, desired_size.1 + frame.1),
                (min_size.0 + frame.0, min_size.1 + frame.1),
                (visible.origin.x, visible.origin.y, visible.size.width, visible.size.height),
            )
        };
        win_ns.setContentMinSize(objc2_foundation::NSSize::new(
            min_size.0.min((visible.size.width - frame.0).max(1.0)),
            min_size.1.min((visible.size.height - frame.1).max(1.0)),
        ));
        win_ns.setFrame_display(
            objc2_foundation::NSRect::new(
                objc2_foundation::NSPoint::new(bounds.0, bounds.1),
                objc2_foundation::NSSize::new(bounds.2.max(1.0), bounds.3.max(1.0)),
            ),
            false,
        );
    };
    if objc2::MainThreadMarker::new().is_some() {
        apply();
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    window.run_on_main_thread(move || {
        apply();
        let _ = tx.send(());
    })?;
    // A stopped event loop never runs the closure: don't block this thread forever.
    rx.recv_timeout(FIT_ON_MAIN_TIMEOUT).map_err(|_| tauri::Error::FailedToReceiveMessage)
}

/// A new window's size and minimum size (logical pixels) shrunk to fit `area`, the work area of
/// the monitor it opens on: the default 1440×900 is taller than a 1920×1080 laptop screen at
/// 150 % scaling once the taskbar is taken off.
#[cfg_attr(not(windows), allow(dead_code))]
fn fit_new_window(size: (f64, f64), min: (f64, f64), area: (f64, f64)) -> ((f64, f64), (f64, f64)) {
    if area.0 <= 0.0 || area.1 <= 0.0 {
        return (size, min);
    }
    let size = (size.0.min(area.0), size.1.min(area.1));
    (size, (min.0.min(size.0), min.1.min(size.1)))
}

/// Centres the settings window over its owner, inside the owner's monitor work area. The window
/// may still be on another display with a different scale, so its size is converted with its own
/// scale and its position is given in physical pixels.
#[cfg(not(target_os = "macos"))]
pub(super) fn place_over_parent(window: &WebviewWindow, parent: &WebviewWindow) -> tauri::Result<()> {
    // Placement setters leave maximized mode. Fit the restored frame, then reapply the saved state.
    // A restored fullscreen window already covers its display and must not be fitted to the work area.
    if window.is_fullscreen()? {
        return Ok(());
    }
    let Some(monitor) = parent.current_monitor()?.or(parent.primary_monitor()?) else {
        return Ok(());
    };
    let maximized = window.is_maximized()?;
    if maximized {
        window.unmaximize()?;
    }
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let origin = area.position.to_logical::<f64>(scale);
    let available = area.size.to_logical::<f64>(scale);
    let pos = parent.outer_position()?.to_logical::<f64>(scale);
    let size = parent.outer_size()?.to_logical::<f64>(scale);
    let own_scale = window.scale_factor()?;
    let own = window.outer_size()?.to_logical::<f64>(own_scale);
    // On Wayland, the frame is GTK's CSD shadow margin, which tao's inner size includes.
    #[cfg(target_os = "linux")]
    let inner = crate::linux_window_state::content_size(&window.as_ref().window())?;
    #[cfg(not(target_os = "linux"))]
    let inner = window.inner_size()?;
    let inner = inner.to_logical::<f64>(own_scale);
    let frame = (own.width - inner.width, own.height - inner.height);
    let minimum = auxiliary(window.label()).map_or(SETTINGS_MIN_SIZE, |(kind, _)| kind.min_size());
    let bounds = fit_bounds(
        (pos.x, pos.y, size.width, size.height),
        (own.width, own.height),
        (minimum.0 + frame.0, minimum.1 + frame.1),
        (origin.x, origin.y, available.width, available.height),
    );
    window.set_position(tauri::PhysicalPosition::new(
        (bounds.0 * scale).round() as i32,
        (bounds.1 * scale).round() as i32,
    ))?;
    if (bounds.2, bounds.3) != (own.width, own.height) {
        // Sizes are set on the client area, and even an undecorated window has a resize frame.
        let (width, height) = ((bounds.2 - frame.0).max(1.0), (bounds.3 - frame.1).max(1.0));
        window.set_min_size(Some(tauri::LogicalSize::new(minimum.0.min(width), minimum.1.min(height))))?;
        window.set_size(tauri::LogicalSize::new(width, height))?;
    }
    if maximized {
        window.maximize()?;
    }
    Ok(())
}

fn fit_bounds(
    parent: (f64, f64, f64, f64),
    size: (f64, f64),
    min_size: (f64, f64),
    work: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let width = size.0.max(min_size.0).min(work.2);
    let height = size.1.max(min_size.1).min(work.3);
    let at = centered(parent.0, parent.1, parent.2, parent.3, width, height);
    (
        work.0 + (at.0 - work.0).clamp(0.0, (work.2 - width).max(0.0)),
        work.1 + (at.1 - work.1).clamp(0.0, (work.3 - height).max(0.0)),
        width,
        height,
    )
}

/// Top-left corner that centres a `w`×`h` window over the parent rectangle
/// (never above the parent's top edge, so the title bar stays reachable).
fn centered(px: f64, py: f64, pw: f64, ph: f64, w: f64, h: f64) -> (f64, f64) {
    (px + (pw - w) / 2.0, py + ((ph - h) / 2.0).max(0.0))
}

fn dev_url_origin(app: &AppHandle) -> Option<String> {
    #[cfg(debug_assertions)]
    {
        app.config().build.dev_url.as_ref().map(|u| u.origin().ascii_serialization())
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = app;
        None
    }
}

/// Guards workbench and auxiliary windows against navigating to untrusted external websites
/// (for example via an unintercepted `<a href>` in rendered docs or Markdown). WebKit also
/// runs this callback for subframes, so `about:blank`/`about:srcdoc`
/// and loopback preview frames (`http://127.0.0.1:<port>`) are permitted.
fn workbench_navigation(dev_origin: Option<&str>, next: &tauri::Url) -> bool {
    if matches!(next.as_str(), "about:blank" | "about:srcdoc") {
        return true;
    }
    if let Some(dev) = dev_origin
        && next.origin().ascii_serialization() == dev
    {
        return true;
    }
    if !next.username().is_empty() || next.password().is_some() {
        return false;
    }
    match (next.scheme(), next.host_str(), next.port()) {
        ("tauri", Some("localhost"), None) => true,
        ("http" | "https", Some("tauri.localhost"), None) => true,
        ("http", Some("127.0.0.1"), Some(_)) => true,
        _ => false,
    }
}

fn tool_window_navigation(page: &tauri::Url, next: &tauri::Url) -> bool {
    if next.as_str() == "about:blank" {
        return true;
    }
    let mut target = next.clone();
    target.set_fragment(None);
    if target == *page {
        return true;
    }
    // WebKit also runs this callback for subframes. Match the two sandboxFrameUrl origins.
    if !next.username().is_empty() || next.password().is_some() || next.port().is_some() {
        return false;
    }
    false
}

/// The tool window keeps its React tree and project services in the opener. Only the
/// empty, same-origin presentation page can become this auxiliary window.
fn project_popup(
    app: &AppHandle,
    owner: &str,
    url: tauri::Url,
    features: tauri::webview::NewWindowFeatures,
) -> tauri::webview::NewWindowResponse<tauri::Wry> {
    use tauri::webview::NewWindowResponse;
    let Some(parent) = app.get_webview_window(owner) else { return NewWindowResponse::Deny };
    let page = parent.url().ok().and_then(|u| u.join("tool-window.html").ok());
    let mut target = url.clone();
    target.set_fragment(None);
    let request = url.fragment().and_then(|fragment| fragment.split_once('-'));
    let Some((mode @ ("float" | "window"), serial)) = request else {
        return open_popup_in_browser(url, features);
    };
    if page.as_ref() != Some(&target) || serial.parse::<u64>().is_err() {
        return open_popup_in_browser(url, features);
    }
    let builder = WebviewWindowBuilder::new(
        app,
        format!("toolwindow-{owner}-{serial}"),
        tauri::WebviewUrl::App(format!("tool-window.html#{mode}-{serial}").into()),
    )
    .window_features(features)
    .title("Rebasing")
    .min_inner_size(200.0, 120.0)
    .on_document_title_changed(|w, title| {
        let _ = w.set_title(&title);
    })
    .on_navigation(move |next| tool_window_navigation(&target, next))
    .on_new_window(open_popup_in_browser);
    let builder = webview_profile(app, builder);
    let builder = if mode == "float" { builder.parent(&parent) } else { Ok(builder) };
    match builder.and_then(|b| b.build()) {
        Ok(window) => NewWindowResponse::Create { window },
        Err(e) => {
            tracing::warn!("cannot detach tool window: {e}");
            NewWindowResponse::Deny
        }
    }
}

/// A link in an embedded page that asks for a new window (Flutter DevTools' documentation links)
/// opens in the system browser.
fn open_popup_in_browser<R: tauri::Runtime>(
    url: tauri::Url,
    _features: tauri::webview::NewWindowFeatures,
) -> tauri::webview::NewWindowResponse<R> {
    if matches!(url.scheme(), "http" | "https")
        && let Err(e) = tauri_plugin_opener::open_url(url.as_str(), None::<&str>)
    {
        tracing::warn!("cannot open {url}: {e}");
    }
    tauri::webview::NewWindowResponse::Deny
}

/// On Windows every window keeps WebView2's profile (localStorage, IndexedDB) in the local
/// data directory, so a custom location from Settings › System Settings › Caches holds it too;
/// Tauri would always use the default one. All windows share it: one WebView2 browser process
/// serves a single profile folder.
fn webview_profile<'a>(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    #[cfg(windows)]
    if let Some(state) = app.try_state::<AppState>() {
        return builder.data_directory(state.host.local_data_dir.clone());
    }
    #[cfg(not(windows))]
    let _ = app;
    builder
}

/// Configure macOS `WKWebViewConfiguration` before `WKWebView` creation:
/// - Name the WebKit processes that render the windows after the app, so Activity Monitor lists
///   them as `Rebasing Web Content` instead of by the page origin (`tauri://localhost`).
/// - Disable WebKit's `PreferPageRenderingUpdatesNear60FPSEnabled` cap so ProMotion and other
///   high-refresh displays (120Hz+) drive scrolling, `requestAnimationFrame`, and viewport updates
///   at native refresh rate instead of throttling page rendering updates to 60fps.
/// - Disable macOS 15+ Apple Intelligence Writing Tools (`writingToolsBehavior = None`) and, on
///   macOS 27 where `WKWebView` ignores `writingToolsBehavior = None` for the Siri selection
///   affordance (WebKit bug 327446), also disable `TextInputClientSelectionUpdatesEnabled` on
///   `WKPreferences` and override `allowsWritingToolsAffordance` on `WryWebView` so the floating
///   affordance never appears over Markdown previews, Quick Documentation, chat, or editors.
/// - In debug builds, optionally reproduce WKWebView's user-font restriction when
///   `OPENIDEA_DEV_DISALLOW_USER_FONTS=1` is set (absent from release builds).
#[cfg(target_os = "macos")]
fn macos_webview_configuration<'a>(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    match build_macos_webview_configuration(app) {
        Some(config) => builder.with_webview_configuration(config),
        None => builder,
    }
}

#[cfg(target_os = "macos")]
fn build_macos_webview_configuration(
    app: &AppHandle,
) -> Option<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>> {
    let process_name = macos_web_process_name(&app.package_info().name);
    build_macos_webview_configuration_with(&process_name, |f| app.run_on_main_thread(f))
}

/// The name of the WebKit processes that render the app's windows. It is the name WebKit gives
/// them by default, next to its `Rebasing Networking`, but Activity Monitor shows it only when the
/// configuration sets it.
#[cfg(target_os = "macos")]
fn macos_web_process_name(product_name: &str) -> String {
    format!("{product_name} Web Content")
}

#[cfg(target_os = "macos")]
fn build_macos_webview_configuration_with(
    process_name: &str,
    run_on_main_thread: impl FnOnce(Box<dyn FnOnce() + Send>) -> tauri::Result<()>,
) -> Option<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>> {
    const ON_MAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

    struct SendConfig(objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>);
    // SAFETY: Created and configured exclusively on the main thread, then moved untouched into
    // `WebviewWindowBuilder::with_webview_configuration`, which transfers it back to the main
    // thread when Wry constructs the WKWebView.
    unsafe impl Send for SendConfig {}

    let process_name = process_name.to_owned();
    let make = move |mtm: objc2::MainThreadMarker| {
        let config = unsafe { objc2_web_kit::WKWebViewConfiguration::new(mtm) };
        configure_macos_webview_configuration(&config, &process_name).then_some(SendConfig(config))
    };

    if let Some(mtm) = objc2::MainThreadMarker::new() {
        return make(mtm).map(|c| c.0);
    }

    // Secondary project windows (`spawn_window`) and auxiliary windows (`open_auxiliary_window`)
    // build off the main thread; create the configuration on the AppKit main thread and fall back
    // to the default builder if the event loop cannot service it.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if let Err(err) = run_on_main_thread(Box::new(move || {
        let result = objc2::MainThreadMarker::new().and_then(make);
        let _ = tx.send(result);
    })) {
        tracing::warn!("could not schedule macOS WKWebViewConfiguration on main thread: {err}");
        return None;
    }
    match rx.recv_timeout(ON_MAIN_TIMEOUT) {
        Ok(Some(config)) => Some(config.0),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!("timed out waiting for macOS WKWebViewConfiguration on main thread: {err}");
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn configure_macos_webview_configuration(config: &objc2_web_kit::WKWebViewConfiguration, process_name: &str) -> bool {
    use objc2::{msg_send, sel};
    use objc2_app_kit::NSWritingToolsBehavior;
    use objc2_foundation::NSObjectProtocol;

    let mut configured = false;
    if name_macos_web_processes(config, process_name) {
        configured = true;
    }
    let preferences = unsafe { config.preferences() };
    if disable_macos_60fps_rendering_cap(&preferences) {
        configured = true;
    }
    if config.respondsToSelector(sel!(setWritingToolsBehavior:)) {
        unsafe {
            let _: () = msg_send![config, setWritingToolsBehavior: NSWritingToolsBehavior::None];
        }
        disable_macos_text_input_selection_updates(&preferences);
        if let Some(wry_cls) = objc2::runtime::AnyClass::get(c"WryWebView") {
            suppress_webview_class_writing_tools_affordance(wry_cls);
        }
        configured = true;
    }
    #[cfg(debug_assertions)]
    if std::env::var("OPENIDEA_DEV_DISALLOW_USER_FONTS").as_deref() == Ok("1") {
        if preferences.respondsToSelector(sel!(_setShouldAllowUserInstalledFonts:)) {
            unsafe {
                let _: () = msg_send![&preferences, _setShouldAllowUserInstalledFonts: false];
            }
            let allowed: bool = unsafe { msg_send![&preferences, _shouldAllowUserInstalledFonts] };
            tracing::info!(allowed, "Development user-installed fonts override");
            configured = true;
        } else {
            tracing::warn!("WKPreferences user-font development selector unavailable");
        }
    }
    configured
}

/// Name the WebKit processes that render this configuration's web views. Activity Monitor lists
/// such a process by the origin of its page (`tauri://localhost`) unless the configuration names
/// it, and the origin does not say which app is using the CPU or the memory.
/// `_setProcessDisplayName:` is private WebKit API, so it is used only when present.
#[cfg(target_os = "macos")]
fn name_macos_web_processes(config: &objc2_web_kit::WKWebViewConfiguration, name: &str) -> bool {
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSObjectProtocol, NSString};

    if !config.respondsToSelector(sel!(_setProcessDisplayName:)) {
        return false;
    }
    let name = NSString::from_str(name);
    unsafe {
        let _: () = msg_send![config, _setProcessDisplayName: &*name];
    }
    true
}

/// Toggle a private WebKit preference feature by key. Checks `_features` / `_setEnabled:forFeature:`
/// (macOS 13.3+ / Safari 16.4+) first and falls back to `_experimentalFeatures` /
/// `_setEnabled:forExperimentalFeature:` for earlier ProMotion macOS versions (12.0–13.2).
#[cfg(target_os = "macos")]
fn set_macos_webkit_feature(
    preferences: &objc2_web_kit::WKPreferences,
    feature_key: &objc2_foundation::NSString,
    enabled: bool,
) -> bool {
    use objc2::{ClassType, msg_send, rc::Retained, runtime::AnyObject, sel};
    use objc2_foundation::{NSArray, NSObjectProtocol, NSString};
    use objc2_web_kit::WKPreferences;

    fn find_feature(features: &NSArray<AnyObject>, target: &NSString) -> Option<Retained<AnyObject>> {
        for i in 0..features.count() {
            let feature = features.objectAtIndex(i);
            let has_key: bool = unsafe { msg_send![&*feature, respondsToSelector: sel!(key)] };
            if !has_key {
                continue;
            }
            let key: Option<Retained<NSString>> = unsafe { msg_send![&*feature, key] };
            if key.as_deref() == Some(target) {
                return Some(feature);
            }
        }
        None
    }

    let cls = WKPreferences::class();
    if preferences.respondsToSelector(sel!(_setEnabled:forFeature:)) {
        let responds: bool = unsafe { msg_send![cls, respondsToSelector: sel!(_features)] };
        if responds {
            let features: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![cls, _features] };
            if let Some(features) = features
                && let Some(feature) = find_feature(&features, feature_key)
            {
                unsafe {
                    let _: () = msg_send![preferences, _setEnabled: enabled, forFeature: &*feature];
                }
                return true;
            }
        }
    }
    if preferences.respondsToSelector(sel!(_setEnabled:forExperimentalFeature:)) {
        let responds: bool = unsafe { msg_send![cls, respondsToSelector: sel!(_experimentalFeatures)] };
        if responds {
            let features: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![cls, _experimentalFeatures] };
            if let Some(features) = features
                && let Some(feature) = find_feature(&features, feature_key)
            {
                unsafe {
                    let _: () = msg_send![preferences, _setEnabled: enabled, forExperimentalFeature: &*feature];
                }
                return true;
            }
        }
    }
    false
}

/// Disable WebKit's default 60fps page rendering update cap (`PreferPageRenderingUpdatesNear60FPSEnabled`)
/// so ProMotion and high-refresh displays run scrolling and viewport updates at 120Hz+.
#[cfg(target_os = "macos")]
fn disable_macos_60fps_rendering_cap(preferences: &objc2_web_kit::WKPreferences) -> bool {
    set_macos_webkit_feature(
        preferences,
        objc2_foundation::ns_string!("PreferPageRenderingUpdatesNear60FPSEnabled"),
        false,
    )
}

/// Work around WebKit bug 327446 on macOS 27: `WebViewImpl::selectionDidChange` sends selection
/// updates to `NSTextInputContext` whenever `TextInputClientSelectionUpdatesEnabled` is true
/// without checking `writingToolsBehavior == None`, triggering the Siri selection affordance.
/// Turning this embedder feature off keeps `inputContext()` active for editable content (IME
/// composition, dictation) while skipping non-editable selection notifications.
#[cfg(target_os = "macos")]
fn disable_macos_text_input_selection_updates(preferences: &objc2_web_kit::WKPreferences) -> bool {
    set_macos_webkit_feature(preferences, objc2_foundation::ns_string!("TextInputClientSelectionUpdatesEnabled"), false)
}

/// Work around WebKit bug 327446 on macOS 27: `-[WKWebView allowsWritingToolsAffordance]` ignores
/// `writingToolsBehavior == None` and returns `YES` for any ranged or editable selection. Override
/// `allowsWritingToolsAffordance` on the `WKWebView` subclass (`WryWebView`) so AppKit always
/// suppresses the affordance even if `NSTextInputContext` queries the view directly.
#[cfg(target_os = "macos")]
fn suppress_window_writing_tools_affordance(window: &WebviewWindow) {
    let _ = window.with_webview(|webview| unsafe {
        let ptr = webview.inner().cast::<objc2::runtime::AnyObject>();
        if !ptr.is_null() {
            let cls = (*ptr).class();
            suppress_webview_class_writing_tools_affordance(cls);
        }
    });
}

#[cfg(target_os = "macos")]
fn suppress_webview_class_writing_tools_affordance(webview_cls: &objc2::runtime::AnyClass) -> bool {
    use objc2::{
        runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
        sel,
    };

    type AllowsAffordance = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool;
    unsafe extern "C-unwind" fn disallow_writing_tools_affordance(_this: *mut AnyObject, _cmd: Sel) -> Bool {
        Bool::NO
    }

    // Only patch subclasses of WKWebView (such as WryWebView), never WKWebView itself.
    let Some(wk_cls) = AnyClass::get(c"WKWebView") else {
        return false;
    };
    if std::ptr::eq(webview_cls, wk_cls) {
        return false;
    }
    let Some(super_cls) = webview_cls.superclass() else {
        return false;
    };
    let selector = sel!(allowsWritingToolsAffordance);
    if !super_cls.responds_to(selector) {
        return false;
    }
    unsafe {
        let imp: Imp = std::mem::transmute(disallow_writing_tools_affordance as AllowsAffordance);
        if webview_cls.instance_method(selector).is_some_and(|m| std::ptr::fn_addr_eq(m.implementation(), imp)) {
            return true;
        }
        let cls = (webview_cls as *const AnyClass).cast_mut();
        let added = objc2::ffi::class_addMethod(cls, selector, imp, c"B@:".as_ptr());
        if !added.as_bool() {
            objc2::ffi::class_replaceMethod(cls, selector, imp, c"B@:".as_ptr());
        }
    }
    true
}

#[cfg(not(target_os = "macos"))]
fn macos_webview_configuration<'a>(
    _app: &AppHandle,
    builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    builder
}

