//! Per-project singleflight coalescing for expensive background scans (`run_configs`,
//! `vcs_status`, `sdk_project_libraries`).
//!
//! At most one scan per project runs at a time. Concurrent callers observing the same
//! state key share the active scan's result; if state is invalidated mid-flight, waiting
//! callers wait for the running scan to finish and coalesce into a single fresh rerun.

use crate::ops::Channel;
use ide_core::{CancellationToken, IdeError, IdeResult};
use parking_lot::{Condvar, Mutex};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Blocking singleflight coalescer with epoch-based invalidation and panic safety.
pub(crate) struct Singleflight<K, V> {
    state: Mutex<State<K, V>>,
    done: Condvar,
}

struct State<K, V> {
    epoch: u64,
    running: Option<Arc<Flight<K, V>>>,
}

struct Flight<K, V> {
    key: K,
    result: Mutex<Option<V>>,
}

impl<K, V> Default for Singleflight<K, V> {
    fn default() -> Self {
        Self { state: Mutex::new(State { epoch: 0, running: None }), done: Condvar::new() }
    }
}

impl<K: Eq, V: Clone> Singleflight<K, V> {
    pub(crate) fn invalidate(&self) {
        let mut state = self.state.lock();
        state.epoch = state.epoch.wrapping_add(1);
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.state.lock().epoch
    }

    /// Runs `f` or joins an active flight with the same key computed from `key_fn(epoch)`.
    ///
    /// `key_fn` runs outside the internal mutex so filesystem stamps never block invalidation.
    /// At most one `f` executes concurrently; if `invalidate()` fires mid-flight, subsequent
    /// callers wait for the active run to finish before coalescing into a single fresh rerun.
    pub(crate) fn run<F>(&self, key_fn: impl Fn(u64) -> K, f: F) -> V
    where
        F: FnOnce() -> V,
    {
        let mut f = Some(f);
        loop {
            let observed_epoch = self.epoch();
            let key = key_fn(observed_epoch);
            let mut state = self.state.lock();
            if state.epoch != observed_epoch {
                drop(state);
                continue;
            }
            if let Some(flight) = state.running.clone() {
                let matching = flight.key == key;
                while state.running.as_ref().is_some_and(|r| Arc::ptr_eq(r, &flight)) {
                    self.done.wait(&mut state);
                }
                drop(state);
                if matching && let Some(value) = flight.result.lock().clone() {
                    return value;
                }
                continue;
            }
            let flight = Arc::new(Flight { key, result: Mutex::new(None) });
            state.running = Some(flight.clone());
            drop(state);

            let guard = LeaderGuard { sf: self, flight: &flight };
            let value = f.take().expect("leader runs at most once")();
            *flight.result.lock() = Some(value.clone());
            drop(guard);
            return value;
        }
    }
}

struct LeaderGuard<'a, K, V> {
    sf: &'a Singleflight<K, V>,
    flight: &'a Arc<Flight<K, V>>,
}

impl<K, V> Drop for LeaderGuard<'_, K, V> {
    fn drop(&mut self) {
        let mut state = self.sf.state.lock();
        if state.running.as_ref().is_some_and(|r| Arc::ptr_eq(r, self.flight)) {
            state.running = None;
        }
        self.sf.done.notify_all();
    }
}

/// Async singleflight coalescer for cancellable streaming commands (`sdk_project_libraries`).
///
/// Shares one active runner per project across concurrent callers with the same key,
/// replays and forwards streamed batches in order to joined callers, allows each caller to
/// cancel independently, and cancels the underlying runner once all callers detach.
pub(crate) struct StreamSingleflight<K, B, V> {
    state: Mutex<StreamState<K, B, V>>,
}

struct StreamState<K, B, V> {
    epoch: u64,
    next_caller_id: u64,
    running: Option<Arc<StreamFlight<K, B, V>>>,
    active_callers: usize,
}

struct StreamFlight<K, B, V> {
    key: K,
    leader_cancel: CancellationToken,
    stream: Mutex<StreamFanout<B>>,
    result: Mutex<Option<IdeResult<V>>>,
    done: Notify,
}

struct StreamFanout<B> {
    sent: Vec<B>,
    channels: Vec<(u64, Channel<B>)>,
}

impl<K, B, V> Default for StreamSingleflight<K, B, V> {
    fn default() -> Self {
        Self { state: Mutex::new(StreamState { epoch: 0, next_caller_id: 1, running: None, active_callers: 0 }) }
    }
}

impl<K, B, V> StreamSingleflight<K, B, V>
where
    K: Eq + Send + Sync + 'static,
    B: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn invalidate(&self) {
        let mut state = self.state.lock();
        state.epoch = state.epoch.wrapping_add(1);
    }

    pub(crate) async fn run<F, Fut>(
        self: &Arc<Self>,
        key_fn: impl Fn(u64) -> K,
        caller_cancel: &CancellationToken,
        on_batch: Channel<B>,
        spawn_leader: F,
    ) -> IdeResult<V>
    where
        F: Fn(CancellationToken, Channel<B>) -> Fut,
        Fut: Future<Output = IdeResult<V>> + Send + 'static,
    {
        loop {
            if caller_cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            enum Action<K, B, V> {
                WaitOld(Arc<StreamFlight<K, B, V>>),
                Joined { flight: Arc<StreamFlight<K, B, V>>, caller_id: u64, replay: bool },
            }

            let action = {
                let mut state = self.state.lock();
                let key = key_fn(state.epoch);
                if let Some(existing) = state.running.clone() {
                    if existing.key == key && state.active_callers > 0 && !existing.leader_cancel.is_cancelled() {
                        let caller_id = state.next_caller_id;
                        state.next_caller_id = state.next_caller_id.wrapping_add(1);
                        state.active_callers += 1;
                        Action::Joined { flight: existing, caller_id, replay: true }
                    } else {
                        Action::WaitOld(existing)
                    }
                } else {
                    let caller_id = state.next_caller_id;
                    state.next_caller_id = state.next_caller_id.wrapping_add(1);
                    let flight = Arc::new(StreamFlight {
                        key,
                        leader_cancel: CancellationToken::new(),
                        stream: Mutex::new(StreamFanout {
                            sent: Vec::new(),
                            channels: vec![(caller_id, on_batch.clone())],
                        }),
                        result: Mutex::new(None),
                        done: Notify::new(),
                    });
                    state.running = Some(flight.clone());
                    state.active_callers = 1;
                    let runner_flight = flight.clone();
                    let sf = self.clone();
                    let fanout_flight = flight.clone();
                    let fanout = Channel::new(move |batch: B| {
                        let mut stream = fanout_flight.stream.lock();
                        stream.sent.push(batch.clone());
                        for (_, ch) in &stream.channels {
                            let _ = ch.send(batch.clone());
                        }
                    });
                    let fut = spawn_leader(flight.leader_cancel.clone(), fanout);
                    tokio::spawn(async move {
                        let _guard = StreamLeaderGuard { sf, flight: runner_flight.clone() };
                        let outcome = fut.await;
                        *runner_flight.result.lock() = Some(outcome);
                    });
                    Action::Joined { flight, caller_id, replay: false }
                }
            };

            let (flight, caller_id, replay) = match action {
                Action::WaitOld(flight) => {
                    loop {
                        if caller_cancel.is_cancelled() {
                            return Err(IdeError::cancelled());
                        }
                        let notified = flight.done.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if self.state.lock().running.as_ref().is_none_or(|r| !Arc::ptr_eq(r, &flight)) {
                            break;
                        }
                        let _ = tokio::time::timeout(CANCEL_POLL, notified).await;
                    }
                    continue;
                }
                Action::Joined { flight, caller_id, replay } => (flight, caller_id, replay),
            };

            let _caller = StreamCallerGuard { sf: self.clone(), flight: flight.clone(), caller_id };
            if replay {
                // Replay prior batches and subscribe under `stream` lock (never nesting `state`)
                // so batches are delivered strictly in order with no gaps or duplicates.
                let mut stream = flight.stream.lock();
                for batch in &stream.sent {
                    let _ = on_batch.send(batch.clone());
                }
                stream.channels.push((caller_id, on_batch.clone()));
            }

            let outcome = loop {
                if caller_cancel.is_cancelled() {
                    return Err(IdeError::cancelled());
                }
                let notified = flight.done.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some(res) = flight.result.lock().clone() {
                    break Some(res);
                }
                if self.state.lock().running.as_ref().is_none_or(|r| !Arc::ptr_eq(r, &flight)) {
                    break flight.result.lock().clone();
                }
                let _ = tokio::time::timeout(CANCEL_POLL, notified).await;
            };
            drop(_caller);

            match outcome {
                Some(Err(e)) if e.kind == ide_core::error::ErrorKind::Cancelled => {
                    if caller_cancel.is_cancelled() {
                        return Err(IdeError::cancelled());
                    }
                    continue;
                }
                Some(res) => return res,
                None => continue, // Leader panicked; retry cleanly.
            }
        }
    }
}

struct StreamCallerGuard<K, B, V> {
    sf: Arc<StreamSingleflight<K, B, V>>,
    flight: Arc<StreamFlight<K, B, V>>,
    caller_id: u64,
}

impl<K, B, V> Drop for StreamCallerGuard<K, B, V> {
    fn drop(&mut self) {
        self.flight.stream.lock().channels.retain(|(id, _)| *id != self.caller_id);
        let mut state = self.sf.state.lock();
        if state.running.as_ref().is_some_and(|r| Arc::ptr_eq(r, &self.flight)) {
            state.active_callers = state.active_callers.saturating_sub(1);
            if state.active_callers == 0 {
                self.flight.leader_cancel.cancel();
            }
        }
    }
}

struct StreamLeaderGuard<K, B, V> {
    sf: Arc<StreamSingleflight<K, B, V>>,
    flight: Arc<StreamFlight<K, B, V>>,
}

impl<K, B, V> Drop for StreamLeaderGuard<K, B, V> {
    fn drop(&mut self) {
        let mut state = self.sf.state.lock();
        if state.running.as_ref().is_some_and(|r| Arc::ptr_eq(r, &self.flight)) {
            state.running = None;
            state.active_callers = 0;
        }
        drop(state);
        self.flight.done.notify_waiters();
    }
}

