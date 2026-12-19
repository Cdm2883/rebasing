//! The windows a project is open in. Every window that opens a folder already open in another
//! (a desktop window and a paired phone's) is a view of the same [`crate::Project`]: one set of
//! documents, repositories and services, whose events reach all of them.

use ide_core::{EventSink, IdeEvent, SharedSink, TaskId};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct ProjectViews {
    /// Identifies this project incarnation where a window label would not (terminals): a window
    /// that leaves the project may open another one under the same label.
    key: String,
    windows: RwLock<Windows>,
    /// Serialises delivery of paired lifecycle events (`Task`,
    /// `LspMessageRequest`, `Askpass`) against [`Self::detach`], so a leaving window cannot
    /// receive an in-flight start after its detach cleanup.
    lifecycle_delivery: Mutex<()>,
}

#[derive(Default)]
struct Lifecycle {
    tasks: HashMap<TaskId, String>,
    message_requests: HashSet<u32>,
    askpass: HashSet<u64>,
}

impl Lifecycle {
    fn record(&mut self, event: &IdeEvent) {
        match event {
            IdeEvent::Task { id, title, done: false, .. } => {
                self.tasks.insert(*id, title.clone());
            }
            IdeEvent::Task { id, done: true, .. } => {
                self.tasks.remove(id);
            }
            IdeEvent::LspMessageRequest { id, .. } => {
                self.message_requests.insert(*id);
            }
            IdeEvent::LspMessageRequestDone { id } => {
                self.message_requests.remove(id);
            }
            IdeEvent::Askpass { id, .. } => {
                self.askpass.insert(*id);
            }
            IdeEvent::AskpassDone { id } => {
                self.askpass.remove(id);
            }
            _ => {}
        }
    }

    fn cleanup_events(&self) -> Vec<IdeEvent> {
        let mut events = Vec::with_capacity(self.tasks.len() + self.message_requests.len() + self.askpass.len());
        for (&id, title) in &self.tasks {
            events.push(IdeEvent::Task {
                id,
                title: title.clone(),
                message: None,
                fraction: None,
                done: true,
                cancellable: false,
            });
        }
        for &id in &self.message_requests {
            events.push(IdeEvent::LspMessageRequestDone { id });
        }
        for &id in &self.askpass {
            events.push(IdeEvent::AskpassDone { id });
        }
        events
    }
}

fn is_lifecycle_event(event: &IdeEvent) -> bool {
    matches!(
        event,
        IdeEvent::Task { .. }
            | IdeEvent::LspMessageRequest { .. }
            | IdeEvent::LspMessageRequestDone { .. }
            | IdeEvent::Askpass { .. }
            | IdeEvent::AskpassDone { .. }
    )
}

#[derive(Default)]
struct Windows {
    list: Vec<(String, SharedSink)>,
    /// The last window left: the project is closing and takes no new one.
    closed: bool,
    lifecycle: Lifecycle,
}

impl ProjectViews {
    /// A project opened by `window`, whose events go to `sink`.
    pub fn new(window: &str, sink: SharedSink) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let key = format!("{window}#{}", NEXT.fetch_add(1, Ordering::Relaxed));
        Self {
            key,
            windows: RwLock::new(Windows {
                list: vec![(window.to_owned(), sink)],
                closed: false,
                lifecycle: Lifecycle::default(),
            }),
            lifecycle_delivery: Mutex::new(()),
        }
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// Adds `window` (again: its sink is replaced); `false` when the project's last window
    /// already left, so it is closing.
    pub fn attach(&self, window: &str, sink: SharedSink) -> bool {
        let mut windows = self.windows.write();
        if windows.closed {
            return false;
        }
        windows.list.retain(|(w, _)| w != window);
        windows.list.push((window.to_owned(), sink));
        true
    }

    /// Removes `window`; whether other windows still show the project.
    ///
    /// Emits closing events to the leaving window for every still-open project-scoped task
    /// or prompt it would otherwise never see end (either because shutdown runs
    /// asynchronously after detach, or because another window keeps the project open).
    pub fn detach(&self, window: &str) -> bool {
        let _delivery = self.lifecycle_delivery.lock();
        let (detached, cleanup, has_others) = {
            let mut windows = self.windows.write();
            let detached = windows.list.iter().position(|(w, _)| w == window).map(|index| windows.list.remove(index).1);
            windows.closed = windows.list.is_empty();
            let cleanup = detached.as_ref().map(|_| windows.lifecycle.cleanup_events()).unwrap_or_default();
            (detached, cleanup, !windows.closed)
        };
        if let Some(sink) = detached {
            for event in cleanup {
                sink.emit(event);
            }
        }
        has_others
    }

    /// Sends `window` the event `current` builds from live state, if any. Lifecycle delivery is
    /// held meanwhile, so a transition that changes that state after it was read cannot reach the
    /// window first and leave it showing a state that already ended.
    pub fn replay(&self, window: &str, current: impl FnOnce() -> Option<IdeEvent>) {
        let _delivery = self.lifecycle_delivery.lock();
        let Some(event) = current() else { return };
        let sink = self.windows.read().list.iter().find(|(w, _)| w == window).map(|(_, s)| s.clone());
        if let Some(sink) = sink {
            sink.emit(event);
        }
    }

    pub fn windows(&self) -> Vec<String> {
        self.windows.read().list.iter().map(|(w, _)| w.clone()).collect()
    }

    pub fn contains(&self, window: &str) -> bool {
        self.windows.read().list.iter().any(|(w, _)| w == window)
    }

    /// Sends `event` to every window but `window`: what that window did itself and already shows.
    pub fn emit_except(&self, window: &str, event: IdeEvent) {
        let sinks: Vec<SharedSink> =
            self.windows.read().list.iter().filter(|(w, _)| w != window).map(|(_, s)| s.clone()).collect();
        emit_all(&sinks, event);
    }
}

fn emit_all(sinks: &[SharedSink], event: IdeEvent) {
    if let Some((last, rest)) = sinks.split_last() {
        for sink in rest {
            sink.emit(event.clone());
        }
        last.emit(event);
    }
}

impl EventSink for ProjectViews {
    fn emit(&self, event: IdeEvent) {
        if is_lifecycle_event(&event) {
            let _delivery = self.lifecycle_delivery.lock();
            let sinks: Vec<SharedSink> = {
                let mut windows = self.windows.write();
                windows.lifecycle.record(&event);
                windows.list.iter().map(|(_, s)| s.clone()).collect()
            };
            emit_all(&sinks, event);
            return;
        }
        let sinks: Vec<SharedSink> = self.windows.read().list.iter().map(|(_, s)| s.clone()).collect();
        emit_all(&sinks, event);
    }
}

