use ide_core::{EventSink, IdeEvent, SharedSink};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

/// Name of the single backend → UI event. Payload: [`IdeEvent`].
pub const IDE_EVENT: &str = "ide://event";

/// The other windows showing the documents of `source`'s project: its project window and the
/// auxiliary windows with documents. An edit made in one is not echoed by the backend, so they
/// get it as a patch ([`emit_document_edit`]).
pub fn document_edit_peers(app: &AppHandle, source: &str) -> Vec<String> {
    let owner = crate::state::AppState::owner_window(source);
    let mut peers = crate::windows::document_windows(app, owner);
    peers.push(owner.to_owned());
    peers.retain(|label| label != source);
    peers
}

pub fn emit_document_edit(
    app: &AppHandle,
    peers: Vec<String>,
    doc: ide_core::DocId,
    base_version: u32,
    version: u32,
    changes: Vec<ide_core::TextChange>,
) {
    let event = IdeEvent::DocPatched { doc, base_version, version, changes, workspace_edit: false };
    for label in peers {
        if let Err(e) = app.emit_to(label, IDE_EVENT, &event) {
            tracing::warn!("failed to mirror document edit: {e}");
        }
    }
}

/// Forwards events to one window (`Some(label)`, plus its auxiliary windows that show its
/// project's documents) or to all windows.
pub struct TauriSink {
    pub app: AppHandle,
    pub window: Option<String>,
}

const COALESCE_WINDOW: Duration = Duration::from_millis(16);
const MAX_PENDING_DIAGNOSTICS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DiagnosticKey {
    path: ide_core::IpcPath,
    source: String,
}

#[derive(Default)]
struct PendingDiagnostics {
    order: VecDeque<DiagnosticKey>,
    events: HashMap<DiagnosticKey, IdeEvent>,
    scheduled: bool,
}

fn diagnostic_key(event: &IdeEvent) -> Option<DiagnosticKey> {
    let IdeEvent::Diagnostics { path, source, .. } = event else {
        return None;
    };
    Some(DiagnosticKey { path: path.clone(), source: source.clone() })
}

fn take_pending(state: &mut PendingDiagnostics) -> Vec<IdeEvent> {
    let mut events = Vec::with_capacity(state.events.len());
    for key in state.order.drain(..) {
        if let Some(event) = state.events.remove(&key) {
            events.push(event);
        }
    }
    events
}

/// Collapses repeated full-replacement diagnostics for one `(path, source)` into the
/// latest event in a frame-sized window. Any other event flushes the pending
/// diagnostics first so lifecycle and ordered events cannot overtake them.
pub fn coalescing_sink(sink: SharedSink, runtime: tokio::runtime::Handle) -> SharedSink {
    let pending = Arc::new(Mutex::new(PendingDiagnostics::default()));
    let dispatch = Arc::new(Mutex::new(()));
    Arc::new(move |event| {
        let Some(key) = diagnostic_key(&event) else {
            let _dispatch = dispatch.lock();
            let events = take_pending(&mut pending.lock());
            for pending_event in events {
                sink.emit(pending_event);
            }
            sink.emit(event);
            return;
        };

        loop {
            let schedule = {
                let mut state = pending.lock();
                if !state.events.contains_key(&key) && state.events.len() >= MAX_PENDING_DIAGNOSTICS {
                    None
                } else {
                    if !state.events.contains_key(&key) {
                        state.order.push_back(key.clone());
                    }
                    state.events.insert(key.clone(), event.clone());
                    if state.scheduled {
                        return;
                    }
                    state.scheduled = true;
                    Some(())
                }
            };

            if schedule.is_none() {
                let _dispatch = dispatch.lock();
                let events = take_pending(&mut pending.lock());
                for pending_event in events {
                    sink.emit(pending_event);
                }
                continue;
            }

            let pending = pending.clone();
            let dispatch = dispatch.clone();
            let sink = sink.clone();
            runtime.spawn(async move {
                tokio::time::sleep(COALESCE_WINDOW).await;
                let _dispatch = dispatch.lock();
                let events = {
                    let mut state = pending.lock();
                    state.scheduled = false;
                    take_pending(&mut state)
                };
                for event in events {
                    sink.emit(event);
                }
            });
            return;
        }
    })
}

/// The project events its Settings window follows too, although it shows no documents.
fn concerns_settings(event: &IdeEvent) -> bool {
    matches!(event, IdeEvent::ProjectTrustChanged { .. })
}

/// Sends `event` to `peers` (failures ignored: a window may be closing) and then to `owner`,
/// whose result is returned. The event is serialised once; `send` gets each window's copy of the
/// JSON, which Tauri's `emit_to` would otherwise re-serialise per window (large for
/// diagnostics of a big file).
fn fan_out<T: serde::Serialize>(
    event: &T,
    peers: &[String],
    owner: &str,
    mut send: impl FnMut(&str, String) -> tauri::Result<()>,
) -> tauri::Result<()> {
    let json = serde_json::to_string(event)?;
    for peer in peers {
        let _ = send(peer, json.clone());
    }
    send(owner, json)
}

impl EventSink for TauriSink {
    fn emit(&self, event: IdeEvent) {
        let result = match &self.window {
            Some(label) => {
                let target =
                    if matches!(&event, IdeEvent::Askpass { .. }) && self.app.get_webview_window(label).is_none() {
                        crate::windows::primary_main_window(&self.app)
                    } else {
                        None
                    };
                let owner = target.as_deref().unwrap_or(label);
                let mut peers = if target.is_some() {
                    Vec::new()
                } else {
                    crate::windows::document_windows(&self.app, owner)
                };
                if concerns_settings(&event) {
                    peers.push(crate::windows::settings_label(owner));
                }
                fan_out(&event, &peers, owner, |window, json| self.app.emit_str_to(window, IDE_EVENT, json))
            }
            None => {
                if matches!(&event, IdeEvent::CloneFinished { .. })
                    && let Some(target) = crate::windows::primary_main_window(&self.app)
                {
                    self.app.emit_to(&target, IDE_EVENT, &event)
                } else {
                    self.app.emit(IDE_EVENT, &event)
                }
            }
        };
        if let Err(e) = result {
            tracing::warn!("failed to emit ide event: {e}");
        }
    }
}

