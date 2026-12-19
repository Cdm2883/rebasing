//! Debounced file watching with ignore filtering and coalescing.
//!
//! Two strategies: the platform's native recursive watch (FSEvents on macOS,
//! ReadDirectoryChangesW on Windows), or one non-recursive watch per directory
//! that skips explicitly excluded directories (Linux, where a recursive
//! inotify watch would register every excluded dependency/build directory and
//! exhaust `max_user_watches`). Ignored directories remain watched for filenames.
//!
//! When the OS watcher cannot start or runs out of watches (inotify limits
//! used up, a file system without change notifications), the same directories
//! are polled instead.

#[cfg(any(windows, test))]
mod recursive_set;
#[cfg(windows)]
pub use recursive_set::RecursiveWatchSet;

use crate::FsBatch;
use crate::rules::{ExcludeMatcher, GitignoreStack};
use ide_core::{IdeError, IdeEvent, IdeResult, SharedSink};
use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};
use notify::{ErrorKind, Event, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, WatcherKind};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(100);
/// Upper bound on how long a continuous stream of events is held back.
const MAX_DELAY: Duration = Duration::from_millis(1000);
/// How often the polling fallback rescans the watched directories.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Directories watched synchronously in [`Watcher::start`] before handing the
/// remainder of a large tree to the watcher thread.
const SYNC_WATCH_BUDGET: usize = 256;

/// How directories are registered with the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchMode {
    /// One recursive watch on the root.
    Recursive,
    /// One non-recursive watch per directory, skipping explicit exclusions;
    /// new directories are picked up as they appear.
    PerDirectory,
    /// The root's own entries only (loose files edited outside a project).
    Flat,
}

impl Default for WatchMode {
    fn default() -> Self {
        if cfg!(target_os = "linux") { Self::PerDirectory } else { Self::Recursive }
    }
}

type OnChange = Box<dyn Fn(&FsBatch) + Send + Sync>;
type Emit = Arc<dyn Fn(&FsBatch) + Send + Sync>;

/// Debounced watcher. Emits `IdeEvent::FsChanged` to `sink` and invokes
/// `on_change` (used by the index) with the same batch. Stops when dropped;
/// no callback runs after `drop` returns.
pub struct Watcher {
    root: PathBuf,
    inner: Inner,
    excludes: SharedExcludes,
    rules: Arc<GitignoreStack>,
    polling: Option<String>,
}

type SharedExcludes = Arc<RwLock<ExcludeMatcher>>;

struct Inner {
    state: Arc<DirState>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    pub fn start(root: &Path, excludes: Vec<String>, sink: SharedSink, on_change: OnChange) -> IdeResult<Self> {
        Self::start_with(root, excludes, sink, on_change, WatchMode::default())
    }

    pub fn start_with(
        root: &Path,
        excludes: Vec<String>,
        sink: SharedSink,
        on_change: OnChange,
        mode: WatchMode,
    ) -> IdeResult<Self> {
        let root = dunce::canonicalize(root)?;
        let filter = EventFilter::new(root.clone(), &excludes);
        let shared = filter.excludes.clone();
        let rules = filter.gitignore.clone();
        let emit: Emit = Arc::new(move |batch: &FsBatch| {
            // VCS-metadata-only batches (`batch.vcs`) carry no worktree paths:
            // consumers that refresh on any `fsChanged` would reschedule purely
            // from the backend's own `.git/index` write.
            if !(batch.created.is_empty()
                && batch.modified.is_empty()
                && batch.removed.is_empty()
                && batch.ignore_rules.is_empty())
            {
                sink.emit(IdeEvent::FsChanged {
                    created: batch.created.iter().map(Into::into).collect(),
                    modified: batch.modified.iter().map(Into::into).collect(),
                    removed: batch.removed.iter().map(Into::into).collect(),
                    ignore_rules: batch.ignore_rules.iter().map(Into::into).collect(),
                });
            }
            if !batch.excluded_dirs.is_empty() {
                sink.emit(IdeEvent::ExcludedDirsChanged { dirs: batch.excluded_dirs.iter().map(Into::into).collect() });
            }
            on_change(batch);
        });
        let (inner, polling) = match Self::start_native(&root, filter.clone(), emit.clone(), mode) {
            Ok(inner) => (inner, None),
            // Rather than failing to open the project, keep it in sync a little later.
            Err(e) => {
                tracing::warn!("{e}; polling {} for changes instead", root.display());
                (Self::start_polling(&root, filter, emit, mode)?, Some(e.message))
            }
        };
        Ok(Self { root, inner, excludes: shared, rules, polling })
    }

    /// Why changes are polled for instead of reported by the OS; `None` when they are.
    pub fn polling(&self) -> Option<&str> {
        self.polling.as_deref()
    }

    /// A watch failure past startup (the OS watch limit ran out mid-tree): the
    /// whole tree is polled from then on, as directories past the limit would
    /// never sync (issue #1915). `None` while every directory has a live watch.
    pub fn unwatched_reason(&self) -> Option<String> {
        self.inner.state.exhausted.lock().clone()
    }

    /// Replaces the exclude globs (Settings › Project Structure / File Types
    /// changed): later events below newly excluded folders are dropped. In
    /// per-directory mode, newly excluded directories are unwatched immediately,
    /// and folders no longer excluded are watched once they change.
    pub fn set_excludes(&self, excludes: &[String]) {
        *self.excludes.write() = ExcludeMatcher::new(excludes);
        if self.inner.state.mode == WatchMode::PerDirectory {
            let watched: Vec<PathBuf> = self.inner.state.watched.lock().iter().cloned().collect();
            for dir in watched {
                if dir != self.root && !self.inner.state.filter.should_watch_dir(&dir) {
                    self.inner.state.remove_watch(&dir);
                }
            }
        }
    }

    /// Explicit refresh for writes to Git common metadata outside the watched root.
    pub fn reload_ignore_rules(&self) {
        self.rules.reload_repo_level();
        // Outside a repository, everything cached up to the filesystem root may have probed for a
        // `.git` that now exists (`git init`). `/` is no ancestor of `C:\…` on Windows, so take
        // the watch root's own topmost ancestor.
        let top = self.root.ancestors().last().unwrap_or(&self.root);
        let origin = self.rules.repo_root().unwrap_or(top);
        self.rules.invalidate_tree(origin);
        // After `git init`, a listing may have cached a nested stack whose keys
        // stop at the new `.git` and never include `top`. Drop the watched tree
        // itself too, which also covers a Windows `C:\` vs `\\?\C:\` mismatch.
        if origin != self.root.as_path() {
            self.rules.invalidate_tree(&self.root);
        }
    }

    /// The watched directory (canonical).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether an ordinary file can produce a change in this watcher's batch
    /// (including the ignored-file bucket). Excluded files and paths outside
    /// a flat watch need a different source of notifications.
    pub fn covers_file(&self, path: &Path) -> bool {
        covers_file(&self.root, self.inner.state.mode == WatchMode::Flat, &self.excludes, path)
    }

    /// Repository enclosing the watched root, if any.
    pub fn repo_root(&self) -> Option<&Path> {
        self.rules.repo_root()
    }

    /// [`crate::read_dir`] reusing this watcher's ignore rules for directories below its root.
    /// They are invalidated by the watcher's own events, so expanding folder after folder does not
    /// look for `.git` and re-read every `.gitignore` up to the repository root each time.
    pub fn read_dir(&self, dir: &Path, excludes: &[String]) -> IdeResult<Vec<crate::FileEntry>> {
        let inside = dir.starts_with(&self.root);
        crate::read_dir_with(dir, excludes, inside.then_some(&*self.rules), inside.then_some(self.root.as_path()))
    }

    /// Number of OS-level watches (1 in recursive and flat mode).
    pub fn watch_count(&self) -> usize {
        self.inner.state.watched.lock().len()
    }

    fn start_native(root: &Path, filter: EventFilter, emit: Emit, mode: WatchMode) -> IdeResult<Inner> {
        Self::start_queued::<RecommendedWatcher>(root, filter, emit, mode, notify::Config::default())
    }

    /// Polls per directory unless flat: a recursive poll would rescan
    /// `node_modules` and `target` every round.
    fn start_polling(root: &Path, filter: EventFilter, emit: Emit, mode: WatchMode) -> IdeResult<Inner> {
        let config = notify::Config::default().with_poll_interval(POLL_INTERVAL);
        let mode = if mode == WatchMode::Flat { mode } else { WatchMode::PerDirectory };
        Self::start_queued::<PollWatcher>(root, filter, emit, mode, config)
    }

    fn start_queued<W: notify::Watcher + Send + 'static>(
        root: &Path,
        filter: EventFilter,
        emit: Emit,
        mode: WatchMode,
        config: notify::Config,
    ) -> IdeResult<Inner> {
        let polled = W::kind() == WatcherKind::PollWatcher;
        let state = Arc::new(DirState {
            filter,
            mode,
            watcher: Mutex::new(None),
            watched: Mutex::default(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            exhausted: Mutex::new(None),
        });
        let watcher = W::new(event_handler(Arc::downgrade(&state), polled), config)
            .map_err(|e| watcher_error("cannot start file watcher", e))?;
        *state.watcher.lock() = Some(Box::new(watcher));
        let deferred = if mode == WatchMode::PerDirectory {
            state.watch_tree_bounded(root, SYNC_WATCH_BUDGET)
        } else {
            state.add_watch(root);
            Vec::new()
        };
        // A partly watched tree would never report changes in the rest of it:
        // the caller polls instead. A poller has nothing to fall back to.
        if !polled && let Some(reason) = state.exhausted.lock().clone() {
            return Err(io_error(reason));
        }
        if state.watched.lock().is_empty() {
            return Err(io_error(format!("cannot watch {}", root.display())));
        }
        let thread = {
            let state = state.clone();
            std::thread::Builder::new()
                .name("openidea-fs-watch".into())
                .spawn(move || state.run(deferred, polled, &*emit))
                .map_err(|e| io_error(format!("cannot start file watcher: {e}")))?
        };
        Ok(Inner { state, thread: Some(thread) })
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let state = &self.state;
        {
            let _queue = state.queue.lock();
            state.stop.store(true, Ordering::SeqCst);
            state.wake.notify_all();
        }
        let watcher = state.watcher.lock().take();
        drop(watcher);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// Reads include our own ignore-rule loads and directory scans, so must never
// schedule another reload or resync. Writes are reported as Modify events.
fn is_change_event(event: &Event) -> bool {
    !matches!(event.kind, EventKind::Access(_))
}

fn covers_file(root: &Path, flat: bool, excludes: &SharedExcludes, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else { return false };
    !rel.as_os_str().is_empty()
        && (!flat || path.parent() == Some(root))
        && EventFilter::git_internal(rel).is_none()
        && !crate::encoding::is_atomic_temp(path)
        && !excludes.read().is_excluded(rel)
}

/// The files one watcher reports on, as [`Watcher::covers_file`] decides; it follows later
/// exclude changes.
#[derive(Clone, Debug)]
pub struct WatchScope {
    root: PathBuf,
    flat: bool,
    excludes: SharedExcludes,
}

impl WatchScope {
    pub fn covers_file(&self, path: &Path) -> bool {
        covers_file(&self.root, self.flat, &self.excludes, path)
    }
}

fn io_error(msg: String) -> IdeError {
    IdeError::new(ide_core::error::ErrorKind::Io, msg)
}

fn event_handler(state: Weak<DirState>, polled: bool) -> impl FnMut(notify::Result<Event>) + Send + 'static {
    move |event| {
        let Some(state) = state.upgrade() else { return };
        match event {
            Ok(event) if !is_change_event(&event) => {}
            Ok(event) if polled && is_dir_touch(&event) => {}
            Ok(event) => state.enqueue(event),
            Err(e) => tracing::warn!("file watcher: {e}"),
        }
    }
}

/// One queued change for a path. A rename without a peer stays a rename so the batch
/// resolves its existence after the quiet window, as it always did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathChange {
    Change(Change),
    Rename,
}

/// The per-path result of one raw event, in arrival order. `merge` in the batch is
/// order-sensitive (create+remove ≠ remove+create), so a path keeps its sequence of
/// distinct changes, with repetitions collapsed. A storm repeating the same change
/// still leaves one entry per path; the order of real transitions is preserved.
#[derive(Default)]
struct QueuedChanges {
    paths: BTreeMap<PathBuf, Vec<PathChange>>,
    /// The OS dropped events. The event's own path is still queued (FSEvents can flag a
    /// subdirectory, kept as modified); inotify's overflow has none, so this alone keeps it.
    rescan: bool,
}

impl QueuedChanges {
    fn push(&mut self, path: PathBuf, change: PathChange) {
        let changes = self.paths.entry(path).or_default();
        if changes.last() != Some(&change) {
            changes.push(change);
        }
    }
}

/// The per-path changes one raw event contributes, classified exactly as `batch_detailed`
/// classifies it. A rename with both paths keeps from/removal and to/creation apart; one
/// without a peer is left for the batch to resolve by the path's existence.
fn queue_changes(filter: &EventFilter, event: &Event, out: &mut QueuedChanges) {
    out.rescan |= event.need_rescan();
    // `classify` drops `.git/info/exclude` as VCS noise (the index handles it), but
    // `batch_detailed` needs the event to reload repo-level ignore rules. Keep it queued;
    // classification at batch time still drops it from the reported paths.
    let mut classify = |path: &Path, change: Change| {
        if path.ends_with(".git/info/exclude") {
            out.push(path.to_path_buf(), PathChange::Change(change));
        } else {
            // `classify` applies the VCS/atomic-temp filters and merges; we only need to
            // know the resulting single change for this one event at this path.
            let mut one = BTreeMap::new();
            filter.classify(path, change, &mut one);
            for (_, merged) in one {
                out.push(path.to_path_buf(), PathChange::Change(merged));
            }
        }
    };
    // A rename without a peer keeps the same resolution the batch applies to its
    // `Modify(Name(_))` arm (created if the path exists, removed otherwise).
    let renamed = |path: &Path| {
        if path.symlink_metadata().is_ok() { Change::Created } else { Change::Removed }
    };
    match event.kind {
        EventKind::Create(_) => {
            for path in &event.paths {
                classify(path, Change::Created);
            }
        }
        EventKind::Remove(_) => {
            for path in &event.paths {
                classify(path, Change::Removed);
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
            if let [from, to] = event.paths.as_slice() {
                classify(from, Change::Removed);
                classify(to, Change::Created);
            } else {
                // Some backends emit a `Both` rename with a missing endpoint.
                for path in &event.paths {
                    classify(path, renamed(path));
                }
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
            for path in &event.paths {
                classify(path, Change::Removed);
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            for path in &event.paths {
                classify(path, Change::Created);
            }
        }
        EventKind::Modify(ModifyKind::Name(_)) => {
            // Defer resolution: the batch checks existence after the quiet window, so a
            // file created and removed within one window is not reported as created.
            for path in &event.paths {
                out.push(path.clone(), PathChange::Rename);
            }
        }
        EventKind::Modify(_) | EventKind::Any | EventKind::Other => {
            for path in &event.paths {
                classify(path, Change::Modified);
            }
        }
        EventKind::Access(_) => {}
    }
}

/// A directory's own mtime moving as entries come and go. Polling also reports
/// each changed entry through that directory's watch.
fn is_dir_touch(event: &notify::Event) -> bool {
    matches!(event.kind, EventKind::Modify(_)) && event.paths.iter().all(|p| p.is_dir())
}

const MAX_WATCHES_HINT: &str = "the inotify watch limit is exhausted (fs.inotify.max_user_watches); raise it, e.g. \
                                `sudo sysctl -w fs.inotify.max_user_watches=524288`";

/// `io_error` with a fix hint when Linux's inotify limits are exhausted: one
/// instance per watcher (`EMFILE`, os error 24) or one watch per directory
/// (`ENOSPC`, mapped by notify to [`ErrorKind::MaxFilesWatch`]). A bare OS
/// error sends users off to search engines otherwise (issue #788).
/// The fix hint when an OS watch limit is hit, or `None` for other errors.
fn watch_limit_hint(error: &notify::Error) -> Option<&'static str> {
    match error.kind {
        ErrorKind::MaxFilesWatch => Some(MAX_WATCHES_HINT),
        ErrorKind::Io(ref e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(24) => Some(
            "the inotify instance limit is exhausted (fs.inotify.max_user_instances); raise it, e.g. \
                  `sudo sysctl -w fs.inotify.max_user_instances=1024`",
        ),
        ErrorKind::Io(ref e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(28) => Some(MAX_WATCHES_HINT),
        _ => None,
    }
}

fn watcher_error(what: &str, error: notify::Error) -> IdeError {
    match watch_limit_hint(&error) {
        Some(hint) => io_error(format!("{what}: {error}; {hint}")),
        None => io_error(format!("{what}: {error}")),
    }
}

/// Events waiting for the debounce window, coalesced by path: each path keeps its distinct
/// changes in arrival order, so a storm repeating one change collapses to a single entry
/// while the batch still sees the exact sequence it would have received. Memory is bounded
/// by the number of paths and real transitions touched in the window, not by raw events.
#[derive(Default)]
struct PendingEvents {
    changes: BTreeMap<PathBuf, Vec<PathChange>>,
    rescan: bool,
    first: Option<Instant>,
    last: Option<Instant>,
    received: usize,
}

impl PendingEvents {
    fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.rescan
    }

    fn add(&mut self, changes: QueuedChanges, now: Instant) {
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.received += 1;
        self.rescan |= changes.rescan;
        for (path, kinds) in changes.paths {
            let queued = self.changes.entry(path).or_default();
            for kind in kinds {
                if queued.last() != Some(&kind) {
                    queued.push(kind);
                }
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        Some((self.last? + DEBOUNCE).min(self.first? + MAX_DELAY))
    }

    /// Rebuild the events for `batch_detailed`, in the order each path received them.
    /// `merge` is order-sensitive, so this preserves the exact transition sequence with
    /// repetitions removed. A rename is emitted as `Modify(Name(Any))` so its existence
    /// check stays in the batch, and a transient path stays a create+remove pair.
    fn into_events(self) -> Vec<Event> {
        // The batch reads the dropped-events flag off the events themselves.
        let rescan = self.rescan.then(|| Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan));
        rescan
            .into_iter()
            .chain(self.changes.into_iter().flat_map(|(path, changes)| {
                changes
                    .into_iter()
                    .flat_map(|kind| {
                        let event = match kind {
                            PathChange::Rename => Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Any))),
                            PathChange::Change(Change::Created) => Event::new(EventKind::Create(CreateKind::File)),
                            PathChange::Change(Change::Removed) => Event::new(EventKind::Remove(RemoveKind::File)),
                            PathChange::Change(Change::Modified) => {
                                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                            }
                            // Any kind classifies a VCS path as `Vcs` again, except a modified
                            // directory, which the batch drops as a lock-file touch.
                            PathChange::Change(Change::Vcs) => Event::new(EventKind::Create(CreateKind::Any)),
                            PathChange::Change(Change::Transient) => {
                                return vec![
                                    Event::new(EventKind::Create(CreateKind::File)).add_path(path.clone()),
                                    Event::new(EventKind::Remove(RemoveKind::File)).add_path(path.clone()),
                                ];
                            }
                        };
                        vec![event.add_path(path.clone())]
                    })
                    .collect::<Vec<_>>()
            }))
            .collect()
    }
}

/// Shared with the notify callback (weakly) and the debounce thread.
struct DirState {
    filter: EventFilter,
    mode: WatchMode,
    watcher: Mutex<Option<Box<dyn notify::Watcher + Send>>>,
    watched: Mutex<HashSet<PathBuf>>,
    queue: Mutex<PendingEvents>,
    wake: Condvar,
    stop: AtomicBool,
    /// Set when a `watch()` call reports the OS watch limit (inotify
    /// `ENOSPC`/`EMFILE`): later directories are never seen, so the tree is
    /// polled instead — surfaced via [`Watcher::unwatched_reason`].
    exhausted: Mutex<Option<String>>,
}

impl DirState {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Coalesces one raw event into the pending batch. Everything `batch_detailed` does to
    /// a path (VCS metadata, atomic-save temps, `merge` of repeated changes) is applied here
    /// through `classify`, so the batch gets the same final state per path it always did.
    fn enqueue(&self, event: Event) {
        let mut changes = QueuedChanges::default();
        queue_changes(&self.filter, &event, &mut changes);
        if changes.paths.is_empty() && !changes.rescan {
            return;
        }
        self.queue.lock().add(changes, Instant::now());
        self.wake.notify_one();
    }

    /// Debounce loop: finishes any deferred startup watches, then waits for a
    /// quiet period and processes each batch. `polled` is whether the watcher
    /// already polls.
    fn run(self: &Arc<Self>, deferred: Vec<(PathBuf, bool)>, mut polled: bool, emit: impl Fn(&FsBatch)) {
        if !deferred.is_empty() {
            self.watch_stack(deferred, false, &mut FsBatch::default(), None);
            polled = polled || self.poll_if_exhausted(|| ());
        }
        loop {
            let events = {
                let mut q = self.queue.lock();
                while q.is_empty() && !self.stopped() {
                    self.wake.wait(&mut q);
                }
                if self.stopped() {
                    return;
                }

                loop {
                    let deadline = q.deadline().expect("nonempty event queue");
                    let now = Instant::now();
                    if self.stopped() {
                        return;
                    }
                    if now >= deadline {
                        break;
                    }
                    let wait = deadline - now;
                    self.wake.wait_for(&mut q, wait);
                }
                std::mem::take(&mut *q)
            };
            let processing = Instant::now();
            let queue_age_ms = processing.duration_since(events.first.expect("nonempty event queue")).as_millis();
            let received = events.received;
            // One event can contribute two path changes (a `Both` rename), so the queued
            // count can exceed the raw event count; never let the log arithmetic underflow.
            let queued = events.changes.values().map(Vec::len).sum::<usize>();
            let coalesced = received.saturating_sub(queued);
            let events = events.into_events();
            let (mut batch, rule_dirs) = self.filter.batch_detailed(&events);
            if let Some(scope) = &mut batch.rescan {
                scope.flat = self.mode == WatchMode::Flat;
            }
            if self.mode == WatchMode::PerDirectory {
                self.update_watches(&mut batch, &rule_dirs);
                // Again once polling: a refused directory was not read, and
                // the poller won't report what is already in it.
                polled = polled || self.poll_if_exhausted(|| self.update_watches(&mut batch, &rule_dirs));
            }
            let processing_ms = processing.elapsed().as_millis();
            let callback = Instant::now();
            if !batch.is_empty() && !self.stopped() {
                emit(&batch);
            }
            tracing::debug!(
                received,
                queued,
                coalesced,
                queue_age_ms,
                processing_ms,
                callback_ms = callback.elapsed().as_millis(),
                "file watcher batch"
            );
        }
    }

    /// Follows directory creation / removal and ignore-rule changes.
    fn update_watches(&self, batch: &mut FsBatch, rule_dirs: &[PathBuf]) {
        let mut discovered = FsBatch::default();
        for path in &batch.created {
            if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                self.watch_tree(path, true, &mut discovered);
            }
        }
        // Renames / atomic replaces of directories surface as `modified`.
        for path in &batch.modified {
            if !self.watched.lock().contains(path) && path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                self.watch_tree(path, true, &mut discovered);
            }
        }
        // Ignored directories still need watches and scans for files that arrived before registration.
        for path in &batch.ignored {
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => {
                    if !self.watched.lock().contains(path) {
                        self.watch_tree(path, true, &mut discovered);
                    }
                }
                Err(_) if self.watched.lock().contains(path) => {
                    self.unwatch_tree(path);
                }
                _ => {}
            }
        }
        // VCS metadata directories (`.git`, `.git/worktrees/<name>`) need
        // watches too: a worktree registered in the main gitdir writes its
        // entry below `.git/worktrees`, and the events in a gitdir created
        // during this batch would otherwise never be seen.
        for path in &batch.vcs {
            if !self.watched.lock().contains(path) && path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                self.filter.gitignore.invalidate_tree(path);
                self.watch_tree(path, false, &mut discovered);
            }
        }
        self.unwatch_trees(&batch.removed);
        for dir in rule_dirs {
            self.resync(dir);
        }
        if !discovered.created.is_empty() {
            let known: HashSet<&PathBuf> = batch.created.iter().chain(&batch.modified).collect();
            let fresh = discovered.created.into_iter().filter(|p| !known.contains(p)).collect::<Vec<_>>();
            batch.created.extend(fresh);
            batch.created.sort();
            batch.created.dedup();
        }
        if !discovered.ignored.is_empty() {
            batch.ignored.extend(discovered.ignored);
            batch.ignored.sort();
            batch.ignored.dedup();
        }
        if !discovered.ignored_changes.created.is_empty() {
            let ignored = &mut batch.ignored_changes;
            let known: HashSet<_> = [
                &batch.created,
                &batch.modified,
                &batch.removed,
                &batch.generated.created,
                &batch.generated.modified,
                &batch.generated.removed,
                &ignored.created,
                &ignored.modified,
                &ignored.removed,
            ]
            .into_iter()
            .flatten()
            .collect();
            // Keep an OS transition when the scan finds the same path.
            discovered.ignored_changes.created.retain(|path| !known.contains(path));
            ignored.created.extend(discovered.ignored_changes.created);
            ignored.created.sort();
            ignored.created.dedup();
        }
    }

    fn add_watch(&self, dir: &Path) -> bool {
        if self.watched.lock().contains(dir) {
            return true;
        }
        let mut guard = self.watcher.lock();
        let Some(w) = guard.as_mut() else { return false };
        let recursive =
            if self.mode == WatchMode::Recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
        match w.watch(dir, recursive) {
            Ok(()) => {
                self.watched.lock().insert(dir.to_path_buf());
                true
            }
            Err(e) => {
                if let Some(hint) = watch_limit_hint(&e) {
                    tracing::warn!("cannot watch {}: {e}", dir.display());
                    // Recorded, not delivered: the watch may fail after start,
                    // on the debounce thread — the UI picks it up via
                    // `unwatched_reason()`.
                    *self.exhausted.lock() = Some(format!("cannot watch {}: {e}; {hint}", dir.display()));
                } else {
                    tracing::debug!("cannot watch {}: {e}", dir.display());
                }
                false
            }
        }
    }

    /// Once the OS refused a watch for its limit, the directories left without
    /// one would never report changes: polls the whole tree instead, running
    /// `rewatch` before the rest of the tree. Returns whether the limit was
    /// hit, so the caller stops asking.
    fn poll_if_exhausted(self: &Arc<Self>, rewatch: impl FnOnce()) -> bool {
        let Some(reason) = self.exhausted.lock().clone() else { return false };
        let config = notify::Config::default().with_poll_interval(POLL_INTERVAL);
        let poller = match PollWatcher::new(event_handler(Arc::downgrade(self), true), config) {
            Ok(poller) => poller,
            Err(e) => {
                tracing::warn!("{reason}; cannot poll for changes instead: {e}");
                return true;
            }
        };
        // The OS watcher keeps reporting until the poller has seen the whole
        // tree: a change in between would be neither reported nor polled.
        let _os_watcher = {
            let mut watcher = self.watcher.lock();
            // `None` once the watcher is being dropped.
            if watcher.is_none() {
                return true;
            }
            self.watched.lock().clear();
            watcher.replace(Box::new(poller))
        };
        tracing::warn!("{reason}; polling {} for changes instead", self.filter.root.display());
        rewatch();
        self.watch_tree(&self.filter.root, false, &mut FsBatch::default());
        true
    }

    fn remove_watch(&self, dir: &Path) {
        if self.watched.lock().remove(dir)
            && let Some(w) = self.watcher.lock().as_mut()
        {
            // Fails harmlessly when the OS already dropped the watch.
            let _ = w.unwatch(dir);
        }
    }

    /// Watches `dir` and every watchable directory below it. With `report`,
    /// files and directories found inside (created before the watch was in
    /// place) are appended to `found`.
    fn watch_tree(&self, dir: &Path, report: bool, found: &mut FsBatch) {
        self.watch_stack(vec![(dir.to_path_buf(), false)], report, found, None);
    }

    /// Watches up to `budget` directories synchronously and returns any
    /// remaining `(dir, parent_verified)` entries for background registration.
    fn watch_tree_bounded(&self, dir: &Path, budget: usize) -> Vec<(PathBuf, bool)> {
        self.watch_stack(vec![(dir.to_path_buf(), false)], false, &mut FsBatch::default(), Some(budget))
    }

    fn watch_stack(
        &self,
        mut stack: Vec<(PathBuf, bool)>,
        report: bool,
        found: &mut FsBatch,
        budget: Option<usize>,
    ) -> Vec<(PathBuf, bool)> {
        let mut watched_now = 0;
        while let Some((dir, parent_ok)) = stack.pop() {
            if self.stopped() {
                break;
            }
            let should_watch =
                if parent_ok { self.filter.should_watch_child_dir(&dir) } else { self.filter.should_watch_dir(&dir) };
            if !should_watch || !self.add_watch(&dir) {
                continue;
            }
            watched_now += 1;
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if report {
                    self.filter.report_discovered(&path, is_dir, found);
                }
                if is_dir {
                    stack.push((path, true));
                }
            }
            if budget.is_some_and(|max| watched_now >= max) {
                break;
            }
        }
        stack
    }

    fn unwatch_tree(&self, dir: &Path) {
        let under: Vec<PathBuf> = self.watched.lock().iter().filter(|p| p.starts_with(dir)).cloned().collect();
        for p in under {
            self.remove_watch(&p);
        }
    }

    /// [`Self::unwatch_tree`] for every path in `removed`, in one pass over the watches.
    fn unwatch_trees(&self, removed: &[PathBuf]) {
        if removed.is_empty() {
            return;
        }
        let mut sorted: Vec<&Path> = removed.iter().map(PathBuf::as_path).collect();
        sorted.sort_unstable();
        // `Path` orders by component, so a path's descendants sort directly after it: dropping
        // paths below the previous root leaves disjoint roots, and the only root that can hold
        // a watch is the last one sorting at or before it.
        let mut roots: Vec<&Path> = Vec::new();
        for path in sorted {
            if roots.last().is_none_or(|root| !path.starts_with(root)) {
                roots.push(path);
            }
        }
        let under: Vec<PathBuf> = self
            .watched
            .lock()
            .iter()
            .filter(|watch| {
                // A single root needs only the prefix check.
                let i = if roots.len() == 1 { 1 } else { roots.partition_point(|root| *root <= watch.as_path()) };
                i > 0 && watch.starts_with(roots[i - 1])
            })
            .cloned()
            .collect();
        for p in under {
            self.remove_watch(&p);
        }
    }

    /// Re-applies ignore rules below `dir` after a `.gitignore` changed.
    fn resync(&self, dir: &Path) {
        let under: Vec<PathBuf> = self.watched.lock().iter().filter(|p| p.starts_with(dir)).cloned().collect();
        for p in under {
            if p.as_path() != dir && !self.filter.should_watch_dir(&p) {
                self.unwatch_tree(&p);
            }
        }
        self.watch_tree(dir, false, &mut FsBatch::default());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Created,
    Modified,
    Removed,
    /// Created and removed again within the batch.
    Transient,
    /// VCS metadata (`.git/HEAD`, …): always reported as modified.
    Vcs,
}

impl crate::PathChanges {
    fn push_change(&mut self, change: Change, path: PathBuf) {
        match change {
            Change::Created => self.created.push(path),
            Change::Removed => self.removed.push(path),
            _ => self.modified.push(path),
        }
    }
}

fn merge(prev: Option<Change>, next: Change) -> Change {
    use Change::*;
    match (prev, next) {
        (None, n) => n,
        (Some(Vcs), _) | (_, Vcs) => Vcs,
        // FSEvents reports a deleted file's history as create, remove, then modify: a
        // modify can't bring back a path that went away, only a create can.
        (Some(Transient), Modified) => Transient,
        (Some(Created | Transient), Modified | Created) => Created,
        (Some(Created | Transient), Removed) => Transient,
        (Some(Removed), Created | Modified) => Modified,
        (Some(Modified), Created | Modified) => Modified,
        (Some(_), Removed) => Removed,
        (Some(p), Transient) => p,
    }
}

#[derive(Clone)]
pub(crate) struct EventFilter {
    root: PathBuf,
    excludes: SharedExcludes,
    gitignore: Arc<GitignoreStack>,
}

impl EventFilter {
    pub fn new(root: PathBuf, excludes: &[String]) -> Self {
        Self {
            gitignore: Arc::new(GitignoreStack::new(&root)),
            excludes: Arc::new(RwLock::new(ExcludeMatcher::new(excludes))),
            root,
        }
    }

    /// Relative to `.git/worktrees`: the first component is the worktree ID. Like the main
    /// gitdir, a linked worktree's gitdir only reports the files that describe its state; the
    /// rest is Git's (and our own) scratch space. Even read-only queries write there
    /// (fsmonitor cookies, temporary indexes, reflogs), and reporting those would schedule
    /// another query.
    fn worktree_metadata(parts: &[&OsStr]) -> bool {
        match parts {
            [] | [_] => true,
            [_, name] => matches!(
                name.to_str(),
                Some("HEAD" | "index" | "config.worktree" | "gitdir" | "commondir" | "locked" | "refs")
            ),
            [_, first, ..] => *first == "refs",
        }
    }

    /// Directories below `.git/worktrees` that need a watch: the worktree entries and their refs.
    fn watch_worktree_dir(parts: &[&OsStr]) -> bool {
        matches!(parts, [] | [_]) || matches!(parts, [_, first, ..] if *first == "refs")
    }

    /// `Some(true)` for interesting VCS metadata, `Some(false)` for other `.git`
    /// internals, `None` outside `.git`.
    fn git_internal(rel: &Path) -> Option<bool> {
        let comps: Vec<&OsStr> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s),
                _ => None,
            })
            .collect();
        let idx = comps.iter().position(|c| *c == ".git")?;
        let rest = &comps[idx + 1..];
        Some(match rest {
            // `refs` and `worktrees` are directories whose creation is itself a
            // registration event (`git init`, the first `git worktree add`);
            // they must surface even though the depth below them is handled
            // separately.
            [one] => matches!(
                one.to_str(),
                Some("HEAD" | "index" | "config" | "config.worktree" | "packed-refs" | "refs" | "worktrees" | "info")
            ),
            [first, parts @ ..] => {
                let metadata = *first == "refs"
                    // Linked-worktree gitdirs: a worktree added or removed below
                    // the project writes its HEAD here.
                    || (*first == "worktrees" && Self::worktree_metadata(parts));
                metadata && !rest.last().is_some_and(|l| l.to_string_lossy().ends_with(".lock"))
            }
            // The `.git` path itself: a linked worktree's `.git` is a plain
            // file (gitfile), and it is the only marker a new worktree writes
            // inside its own directory.
            [] => true,
        })
    }

    /// Whether a directory deserves its own watch in per-directory mode: not
    /// explicitly excluded; inside `.git` only metadata needed by VCS and
    /// repository-level ignore rules is watched.
    pub fn should_watch_dir(&self, dir: &Path) -> bool {
        self.should_watch_dir_inner(dir, false)
    }

    /// Fast path when `dir`'s parent directory is already known to be watchable.
    fn should_watch_child_dir(&self, dir: &Path) -> bool {
        self.should_watch_dir_inner(dir, true)
    }

    fn should_watch_dir_inner(&self, dir: &Path, parent_ok: bool) -> bool {
        let Ok(rel) = dir.strip_prefix(&self.root) else { return false };
        if rel.as_os_str().is_empty() {
            return true;
        }
        let comps: Vec<_> = rel.components().collect();
        if let Some(i) = comps.iter().position(|c| c.as_os_str() == ".git") {
            let rest: Vec<_> = comps[i + 1..].iter().map(|c| c.as_os_str()).collect();
            return match rest.as_slice() {
                [] => true,
                [first, ..] if *first == "refs" => true,
                [first, parts @ ..] if *first == "worktrees" => Self::watch_worktree_dir(parts),
                [only] => *only == "info",
                _ => false,
            };
        }
        if parent_ok { !self.excludes.read().is_match(rel) } else { !self.excludes.read().is_excluded(rel) }
    }

    /// Report arrivals that predate their watches, including ignored files for language servers.
    fn report_discovered(&self, path: &Path, is_dir: bool, found: &mut FsBatch) {
        let Ok(rel) = path.strip_prefix(&self.root) else { return };
        if Self::git_internal(rel).is_some()
            || self.excludes.read().is_excluded(rel)
            || crate::encoding::is_atomic_temp(path)
        {
            return;
        }
        if self.gitignore.is_ignored(path, is_dir) {
            found.ignored.push(path.to_path_buf());
            if !is_dir {
                found.ignored_changes.created.push(path.to_path_buf());
            }
        } else {
            found.created.push(path.to_path_buf());
        }
    }

    fn classify(&self, path: &Path, change: Change, out: &mut BTreeMap<PathBuf, Change>) {
        let rel = match path.strip_prefix(&self.root) {
            Ok(rel) if rel.as_os_str().is_empty() => return,
            Ok(rel) => Some(rel),
            Err(_) => None,
        };
        let change = match rel.and_then(Self::git_internal) {
            // Windows also reports a directory modification when Git creates or removes a lock.
            // The entries carry the actual changes, including edits to a linked worktree's gitfile.
            Some(true) if change == Change::Modified && path.is_dir() => return,
            Some(true) => Change::Vcs,
            Some(false) => return,
            None if crate::encoding::is_atomic_temp(path) => return,
            None => change,
        };
        let entry = out.get(path).copied();
        out.insert(path.to_path_buf(), merge(entry, change));
    }

    pub fn batch(&self, events: &[Event]) -> FsBatch {
        self.batch_detailed(events).0
    }

    /// The coalesced, filtered batch plus the directories whose ignore rules
    /// changed (their cached matchers have been rebuilt already).
    pub fn batch_detailed(&self, events: &[Event]) -> (FsBatch, Vec<PathBuf>) {
        let events = events.iter().filter(|event| is_change_event(event));
        let mut changes: BTreeMap<PathBuf, Change> = BTreeMap::new();
        for ev in events.clone() {
            let paths = &ev.paths;
            match ev.kind {
                EventKind::Access(_) => {}
                EventKind::Create(_) => paths.iter().for_each(|p| self.classify(p, Change::Created, &mut changes)),
                EventKind::Remove(_) => paths.iter().for_each(|p| self.classify(p, Change::Removed, &mut changes)),
                EventKind::Modify(ModifyKind::Name(mode)) => match (mode, paths.as_slice()) {
                    (RenameMode::Both, [from, to]) => {
                        self.classify(from, Change::Removed, &mut changes);
                        self.classify(to, Change::Created, &mut changes);
                    }
                    (RenameMode::From, _) => paths.iter().for_each(|p| self.classify(p, Change::Removed, &mut changes)),
                    (RenameMode::To, _) => paths.iter().for_each(|p| self.classify(p, Change::Created, &mut changes)),
                    _ => {
                        for p in paths {
                            let c = if p.symlink_metadata().is_ok() { Change::Created } else { Change::Removed };
                            self.classify(p, c, &mut changes);
                        }
                    }
                },
                EventKind::Modify(_) | EventKind::Any | EventKind::Other => {
                    paths.iter().for_each(|p| self.classify(p, Change::Modified, &mut changes))
                }
            }
        }

        // Rebuild ignore rules first, so files in the same batch are filtered
        // by the new rules regardless of path order.
        let mut rule_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        let rule_events = events
            .clone()
            .filter(|e| matches!(e.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)));
        for path in rule_events.clone().flat_map(|e| &e.paths) {
            let name = path.file_name().and_then(|n| n.to_str());
            if matches!(name, Some(".gitignore" | ".ignore"))
                && let Some(dir) = path.parent()
            {
                self.gitignore.invalidate(dir);
                rule_dirs.insert(dir.to_path_buf());
            }
        }
        if rule_events.flat_map(|e| &e.paths).any(|p| p.ends_with(".git/info/exclude")) {
            self.gitignore.reload_repo_level();
            rule_dirs.insert(self.root.clone());
        }
        // A directory that appeared or vanished takes its cached rules with it. One call for the
        // whole batch: the caches are walked once, not once per created or removed path.
        self.gitignore.invalidate_trees(
            changes.iter().filter(|(_, c)| !matches!(c, Change::Modified | Change::Vcs)).map(|(p, _)| p.as_path()),
        );

        let mut batch = FsBatch::default();
        let mut excluded_dirs = BTreeSet::new();
        for (path, change) in changes {
            if change == Change::Vcs {
                batch.vcs.push(path);
                continue;
            }
            let meta = path.symlink_metadata().ok();
            let exists = meta.is_some();
            let change = match (change, exists) {
                (Change::Created, false) => continue,
                // FSEvents coalesces history into one event with both "created" and
                // "removed" flags, so a transient path may well be a real deletion of
                // something the consumer knows; reporting an unknown path as removed
                // is harmless, missing a deletion is not.
                (Change::Transient, false) => Change::Removed,
                (Change::Transient, true) => Change::Created,
                (Change::Modified, false) => Change::Removed,
                (Change::Removed, true) => Change::Modified,
                (c, _) => c,
            };
            if let Ok(rel) = path.strip_prefix(&self.root) {
                let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                let excluded = self.excludes.read().is_excluded(rel);
                let ignored = !excluded && self.gitignore.is_ignored(&path, is_dir || change == Change::Removed);
                // Directories that match an exclude / gitignore rule themselves
                // still report their own create / remove / modify — the tree
                // needs to see `target/` or `node_modules/` appear (marked
                // excluded/ignored) instead of silently swallowing the events
                // `client install` produces.
                // A removed path has no metadata to tell file from directory;
                // let it through on the off chance it is the excluded directory
                // itself — reporting one extra file removal is harmless.
                let self_excluded = (is_dir || change == Change::Removed)
                    && (self.excludes.read().is_match(rel) || self.gitignore.is_ignored_self(&path, true));
                if !self_excluded && (excluded || ignored) {
                    // Only a file appearing or going changes what the folder lists.
                    if change != Change::Modified {
                        excluded_dirs.extend(path.parent().map(Path::to_path_buf));
                    }
                    let generated = !is_dir && crate::is_generated_source(rel);
                    if generated {
                        batch.generated.push_change(change, path.clone());
                    }
                    if ignored {
                        // Generated files already have a transition. Deleted entries lack metadata.
                        if !is_dir && !generated {
                            batch.ignored_changes.push_change(change, path.clone());
                        }
                        batch.ignored.push(path);
                    }
                    continue;
                }
                if ignored {
                    // Also report the directory itself for subtree arrivals/removals.
                    if change == Change::Removed {
                        batch.ignored_changes.push_change(change, path.clone());
                    }
                    batch.ignored.push(path.clone());
                }
            }
            match change {
                Change::Created => batch.created.push(path),
                Change::Removed => batch.removed.push(path),
                _ => batch.modified.push(path),
            }
        }
        batch.excluded_dirs = excluded_dirs.into_iter().collect();
        batch.ignore_rules = rule_dirs.into_iter().collect();
        batch.rescan = events.clone().any(Event::need_rescan).then(|| WatchScope {
            root: self.root.clone(),
            flat: false,
            excludes: self.excludes.clone(),
        });
        let rule_dirs = batch.ignore_rules.clone();
        (batch, rule_dirs)
    }
}

