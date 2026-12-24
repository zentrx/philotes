use crate::session_broker::ProviderId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{mpsc, Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

/// Explicit adapter health / lifecycle status reported through the notification contract.
/// Never derived from localized UI text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AdapterHealth {
    #[default]
    Disabled,
    Unauthenticated,
    Starting,
    Ready,
    AuthRequired,
    Crashed,
}

/// Canonical source identity for every notification event emitted by a tool adapter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct NotificationSource {
    pub tool_id: String,
    pub provider: ProviderId,
    pub account_id: String,
}

impl NotificationSource {
    pub fn new(
        tool_id: impl Into<String>,
        provider: ProviderId,
        account_id: impl Into<String>,
    ) -> Self {
        Self {
            tool_id: tool_id.into(),
            provider,
            account_id: account_id.into(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}:{}:{}", self.provider.as_str(), self.tool_id, self.account_id)
    }
}

/// Structured metadata for a desktop alert routed by the notification worker
/// to the active platform adapter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationAlert {
    pub title: String,
    pub body: Option<String>,
    pub dedupe_key: Option<String>,
}

/// Shared event language spoken by all tool adapters.
/// Tools must emit these structured variants rather than calling OS notification
/// APIs directly or inventing parallel event schemas.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationEventKind {
    UnreadCount {
        count: u32,
        alert: Option<NotificationAlert>,
    },
    Indicator {
        active: bool,
    },
    Cleared,
    AdapterState {
        health: AdapterHealth,
    },
}

/// Canonical notification event sent from any tool adapter or supervisor component
/// into the dedicated NotificationWorker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationEvent {
    pub source: NotificationSource,
    pub kind: NotificationEventKind,
    #[serde(default)]
    pub sequence: u64,
    #[serde(default = "now_ms")]
    pub timestamp_ms: u64,
}

impl NotificationEvent {
    pub fn unread_count(
        source: NotificationSource,
        count: u32,
        sequence: u64,
        alert: Option<NotificationAlert>,
    ) -> Self {
        Self {
            source,
            kind: NotificationEventKind::UnreadCount { count, alert },
            sequence,
            timestamp_ms: now_ms(),
        }
    }

    pub fn indicator(source: NotificationSource, active: bool, sequence: u64) -> Self {
        Self {
            source,
            kind: NotificationEventKind::Indicator { active },
            sequence,
            timestamp_ms: now_ms(),
        }
    }

    pub fn cleared(source: NotificationSource, sequence: u64) -> Self {
        Self {
            source,
            kind: NotificationEventKind::Cleared,
            sequence,
            timestamp_ms: now_ms(),
        }
    }

    pub fn adapter_state(
        source: NotificationSource,
        health: AdapterHealth,
        sequence: u64,
    ) -> Self {
        Self {
            source,
            kind: NotificationEventKind::AdapterState { health },
            sequence,
            timestamp_ms: now_ms(),
        }
    }
}

/// Aggregated state for a single (provider, tool, account) source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceNotificationState {
    pub source: NotificationSource,
    pub unread_count: u32,
    pub indicator_active: bool,
    pub adapter_health: AdapterHealth,
    pub last_sequence: u64,
    pub updated_at_ms: u64,
}

/// Per-tool summary consumed by the shell tab bar so tabs, taskbar, and desktop
/// notifications always reflect the same authoritative counts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolBadgeSummary {
    pub tool_id: String,
    pub unread_count: u32,
    pub indicator_active: bool,
    pub adapter_health: AdapterHealth,
}

/// Authoritative notification snapshot maintained solely by NotificationWorker.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationState {
    pub revision: u64,
    pub do_not_disturb: bool,
    pub sources: BTreeMap<String, SourceNotificationState>,
    pub by_tool: BTreeMap<String, ToolBadgeSummary>,
    pub total_unread: u32,
    pub any_indicator: bool,
}

/// Routed desktop notification payload carrying authoritative unread totals.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesktopAlertDispatch {
    pub source: NotificationSource,
    pub title: String,
    pub body: Option<String>,
    pub tool_unread: u32,
    pub total_unread: u32,
    pub revision: u64,
}

/// Platform presentation boundary invoked exclusively by NotificationWorker.
/// Desktop notifications and taskbar presentation belong to platform adapters.
pub trait NotificationSink: Send + Sync {
    fn on_state_changed(&self, state: &NotificationState);
    fn on_desktop_alert(&self, alert: &DesktopAlertDispatch);
}

#[derive(Debug, Default)]
pub struct NoopNotificationSink;

impl NotificationSink for NoopNotificationSink {
    fn on_state_changed(&self, _state: &NotificationState) {}
    fn on_desktop_alert(&self, _alert: &DesktopAlertDispatch) {}
}

/// Detachable UI snapshot listener allowing the main UI shell to suspend or detach
/// while NotificationWorker remains live and continues processing events.
pub type UiSnapshotListener = Arc<dyn Fn(&NotificationState) + Send + Sync>;

enum WorkerMessage {
    Event(NotificationEvent),
    RemoveSource(String),
    RemoveTool(String),
    SetDoNotDisturb(bool),
    AttachUiListener(UiSnapshotListener),
    DetachUiListener,
    Flush(mpsc::Sender<NotificationState>),
    Shutdown,
}

/// Dedicated background notification worker that remains live independently of the
/// main UI window lifecycle and owns badge aggregation and alert routing.
pub struct NotificationWorker {
    sender: mpsc::Sender<WorkerMessage>,
    state: Arc<Mutex<NotificationState>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl NotificationWorker {
    pub fn start() -> Self {
        Self::start_with_sink(Arc::new(NoopNotificationSink))
    }

    pub fn start_with_sink(sink: Arc<dyn NotificationSink>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let state = Arc::new(Mutex::new(NotificationState::default()));
        let worker_state = Arc::clone(&state);

        let handle = thread::Builder::new()
            .name("philo-notify".to_string())
            .spawn(move || {
                let mut ui_listener: Option<UiSnapshotListener> = None;
                let mut seen_dedupe_keys: HashSet<String> = HashSet::new();

                while let Ok(message) = receiver.recv() {
                    match message {
                        WorkerMessage::Event(event) => {
                            let (snapshot, maybe_alert) = apply_event(
                                &worker_state,
                                event,
                                &mut seen_dedupe_keys,
                            );
                            if let Some(snapshot) = snapshot {
                                sink.on_state_changed(&snapshot);
                                if let Some(listener) = &ui_listener {
                                    listener(&snapshot);
                                }
                                if let Some(alert) = maybe_alert {
                                    sink.on_desktop_alert(&alert);
                                }
                            }
                        }
                        WorkerMessage::RemoveSource(source_key) => {
                            let snapshot = {
                                let mut guard = lock_unpoison(&worker_state);
                                if guard.sources.remove(&source_key).is_some() {
                                    recompute_aggregates(&mut guard);
                                    Some(guard.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(snapshot) = snapshot {
                                sink.on_state_changed(&snapshot);
                                if let Some(listener) = &ui_listener {
                                    listener(&snapshot);
                                }
                            }
                        }
                        WorkerMessage::RemoveTool(tool_id) => {
                            let snapshot = {
                                let mut guard = lock_unpoison(&worker_state);
                                let before = guard.sources.len();
                                guard.sources.retain(|_, entry| entry.source.tool_id != tool_id);
                                if guard.sources.len() != before {
                                    recompute_aggregates(&mut guard);
                                    Some(guard.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(snapshot) = snapshot {
                                sink.on_state_changed(&snapshot);
                                if let Some(listener) = &ui_listener {
                                    listener(&snapshot);
                                }
                            }
                        }
                        WorkerMessage::SetDoNotDisturb(enabled) => {
                            let snapshot = {
                                let mut guard = lock_unpoison(&worker_state);
                                if guard.do_not_disturb != enabled {
                                    guard.do_not_disturb = enabled;
                                    guard.revision += 1;
                                    Some(guard.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(snapshot) = snapshot {
                                sink.on_state_changed(&snapshot);
                                if let Some(listener) = &ui_listener {
                                    listener(&snapshot);
                                }
                            }
                        }
                        WorkerMessage::AttachUiListener(listener) => {
                            let current = lock_unpoison(&worker_state).clone();
                            listener(&current);
                            ui_listener = Some(listener);
                        }
                        WorkerMessage::DetachUiListener => {
                            ui_listener = None;
                        }
                        WorkerMessage::Flush(reply_tx) => {
                            let current = lock_unpoison(&worker_state).clone();
                            let _ = reply_tx.send(current);
                        }
                        WorkerMessage::Shutdown => break,
                    }
                }
            })
            .expect("failed to spawn Philotes notification worker thread");

        Self {
            sender,
            state,
            handle: Mutex::new(Some(handle)),
        }
    }

    pub fn emit(&self, event: NotificationEvent) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::Event(event))
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    pub fn remove_source(&self, source_key: impl Into<String>) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::RemoveSource(source_key.into()))
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    pub fn remove_tool(&self, tool_id: impl Into<String>) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::RemoveTool(tool_id.into()))
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    pub fn set_do_not_disturb(&self, enabled: bool) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::SetDoNotDisturb(enabled))
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    pub fn attach_ui_listener(&self, listener: UiSnapshotListener) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::AttachUiListener(listener))
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    pub fn detach_ui_listener(&self) -> Result<(), String> {
        self.sender
            .send(WorkerMessage::DetachUiListener)
            .map_err(|_| "notification worker is unavailable".to_string())
    }

    /// Synchronously waits until all previously queued events have been processed
    /// and returns the resulting authoritative snapshot.
    pub fn flush(&self) -> Result<NotificationState, String> {
        let (tx, rx) = mpsc::channel();
        self.sender
            .send(WorkerMessage::Flush(tx))
            .map_err(|_| "notification worker is unavailable".to_string())?;
        rx.recv()
            .map_err(|_| "notification worker closed before flush completed".to_string())
    }

    pub fn snapshot(&self) -> NotificationState {
        lock_unpoison(&self.state).clone()
    }
}

impl Drop for NotificationWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(WorkerMessage::Shutdown);
        let handle = {
            let mut guard = lock_unpoison(&self.handle);
            guard.take()
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn apply_event(
    state_lock: &Arc<Mutex<NotificationState>>,
    event: NotificationEvent,
    seen_dedupe_keys: &mut HashSet<String>,
) -> (Option<NotificationState>, Option<DesktopAlertDispatch>) {
    let mut state = lock_unpoison(state_lock);
    let key = event.source.key();
    let dnd = state.do_not_disturb;

    let entry = state
        .sources
        .entry(key.clone())
        .or_insert_with(|| SourceNotificationState {
            source: event.source.clone(),
            unread_count: 0,
            indicator_active: false,
            adapter_health: AdapterHealth::Ready,
            last_sequence: 0,
            updated_at_ms: event.timestamp_ms,
        });

    // Reject stale out-of-order sequenced events from the same source.
    if event.sequence > 0 && event.sequence <= entry.last_sequence {
        return (None, None);
    }

    let previous_unread = entry.unread_count;
    let mut pending_alert: Option<NotificationAlert> = None;

    match event.kind {
        NotificationEventKind::UnreadCount { count, alert } => {
            entry.unread_count = count;
            if let Some(alert_meta) = alert {
                let dedupe_allowed = match &alert_meta.dedupe_key {
                    Some(dedupe) if !dedupe.trim().is_empty() => {
                        seen_dedupe_keys.insert(format!("{key}:{dedupe}"))
                    }
                    _ => count > previous_unread,
                };
                if !dnd && dedupe_allowed {
                    pending_alert = Some(alert_meta);
                }
            }
        }
        NotificationEventKind::Indicator { active } => {
            entry.indicator_active = active;
        }
        NotificationEventKind::Cleared => {
            entry.unread_count = 0;
            entry.indicator_active = false;
        }
        NotificationEventKind::AdapterState { health } => {
            entry.adapter_health = health;
            if matches!(health, AdapterHealth::Disabled | AdapterHealth::Unauthenticated) {
                entry.unread_count = 0;
                entry.indicator_active = false;
            }
        }
    }

    if event.sequence > 0 {
        entry.last_sequence = event.sequence;
    }
    entry.updated_at_ms = event.timestamp_ms;

    recompute_aggregates(&mut state);
    let snapshot = state.clone();

    let dispatched_alert = pending_alert.map(|alert| {
        let tool_unread = snapshot
            .by_tool
            .get(&event.source.tool_id)
            .map(|summary| summary.unread_count)
            .unwrap_or(0);
        DesktopAlertDispatch {
            source: event.source,
            title: alert.title,
            body: alert.body,
            tool_unread,
            total_unread: snapshot.total_unread,
            revision: snapshot.revision,
        }
    });

    (Some(snapshot), dispatched_alert)
}

fn recompute_aggregates(state: &mut NotificationState) {
    let mut by_tool: BTreeMap<String, ToolBadgeSummary> = BTreeMap::new();
    let mut total_unread: u32 = 0;
    let mut any_indicator = false;

    for source_state in state.sources.values() {
        total_unread = total_unread.saturating_add(source_state.unread_count);
        any_indicator |= source_state.indicator_active;

        let summary = by_tool
            .entry(source_state.source.tool_id.clone())
            .or_insert_with(|| ToolBadgeSummary {
                tool_id: source_state.source.tool_id.clone(),
                unread_count: 0,
                indicator_active: false,
                adapter_health: source_state.adapter_health,
            });
        summary.unread_count = summary
            .unread_count
            .saturating_add(source_state.unread_count);
        summary.indicator_active |= source_state.indicator_active;
        summary.adapter_health = merge_health(summary.adapter_health, source_state.adapter_health);
    }

    state.by_tool = by_tool;
    state.total_unread = total_unread;
    state.any_indicator = any_indicator;
    state.revision += 1;
}

fn merge_health(current: AdapterHealth, next: AdapterHealth) -> AdapterHealth {
    use AdapterHealth::*;
    match (current, next) {
        (Crashed, _) | (_, Crashed) => Crashed,
        (AuthRequired, _) | (_, AuthRequired) => AuthRequired,
        (Ready, _) | (_, Ready) => Ready,
        (Starting, _) | (_, Starting) => Starting,
        (Unauthenticated, _) | (_, Unauthenticated) => Unauthenticated,
        (Disabled, Disabled) => Disabled,
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        states: Mutex<Vec<NotificationState>>,
        alerts: Mutex<Vec<DesktopAlertDispatch>>,
    }

    impl NotificationSink for RecordingSink {
        fn on_state_changed(&self, state: &NotificationState) {
            lock_unpoison(&self.states).push(state.clone());
        }

        fn on_desktop_alert(&self, alert: &DesktopAlertDispatch) {
            lock_unpoison(&self.alerts).push(alert.clone());
        }
    }

    fn google_source(tool_id: &str, account_id: &str) -> NotificationSource {
        NotificationSource::new(tool_id, ProviderId::Google, account_id)
    }

    #[test]
    fn aggregates_latest_count_per_source_and_drops_stale_sequences() {
        let worker = NotificationWorker::start();
        let chat = google_source("chat", "account-1");
        let msgs = google_source("msgs", "account-1");

        worker
            .emit(NotificationEvent::unread_count(chat.clone(), 2, 1, None))
            .unwrap();
        worker
            .emit(NotificationEvent::unread_count(chat.clone(), 5, 3, None))
            .unwrap();
        // Out-of-order stale sequence 2 must be ignored.
        worker
            .emit(NotificationEvent::unread_count(chat.clone(), 1, 2, None))
            .unwrap();
        worker
            .emit(NotificationEvent::unread_count(msgs.clone(), 3, 1, None))
            .unwrap();

        let snapshot = worker.flush().unwrap();
        assert_eq!(snapshot.total_unread, 8);
        assert_eq!(snapshot.by_tool.get("chat").map(|t| t.unread_count), Some(5));
        assert_eq!(snapshot.by_tool.get("msgs").map(|t| t.unread_count), Some(3));
        assert_eq!(
            snapshot.sources.get(&chat.key()).map(|s| s.last_sequence),
            Some(3)
        );
    }

    #[test]
    fn delivers_events_and_desktop_alerts_while_ui_is_detached_and_keeps_count_parity() {
        let sink = Arc::new(RecordingSink::default());
        let worker = NotificationWorker::start_with_sink(Arc::clone(&sink) as Arc<dyn NotificationSink>);
        let ui_received: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));

        // Attach UI listener, then detach to simulate main UI suspension.
        let ui_capture = Arc::clone(&ui_received);
        worker
            .attach_ui_listener(Arc::new(move |state| {
                lock_unpoison(&ui_capture).push(state.total_unread);
            }))
            .unwrap();
        worker.detach_ui_listener().unwrap();

        // While UI is suspended/detached, incoming messages still flow to the worker.
        let chat = google_source("chat", "acct-work");
        worker
            .emit(NotificationEvent::unread_count(
                chat.clone(),
                2,
                1,
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
                    body: Some("2 unread conversations".to_string()),
                    dedupe_key: Some("msg-batch-1".to_string()),
                }),
            ))
            .unwrap();
        // Duplicate dedupe_key should not trigger a second desktop alert.
        worker
            .emit(NotificationEvent::unread_count(
                chat.clone(),
                2,
                2,
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
                    body: Some("2 unread conversations".to_string()),
                    dedupe_key: Some("msg-batch-1".to_string()),
                }),
            ))
            .unwrap();
        // Further unread increase triggers another alert with updated total_unread.
        worker
            .emit(NotificationEvent::unread_count(
                chat.clone(),
                4,
                3,
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
                    body: Some("4 unread conversations".to_string()),
                    dedupe_key: None,
                }),
            ))
            .unwrap();

        let suspended_snapshot = worker.flush().unwrap();
        assert_eq!(suspended_snapshot.total_unread, 4);
        assert_eq!(
            suspended_snapshot.by_tool.get("chat").map(|t| t.unread_count),
            Some(4)
        );

        // UI did not receive updates while detached (only initial 0 on attach).
        assert_eq!(*lock_unpoison(&ui_received), vec![0]);

        // Platform sink received taskbar state updates and both non-duplicate alerts with matching totals.
        let alerts = lock_unpoison(&sink.alerts);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].tool_unread, 2);
        assert_eq!(alerts[0].total_unread, 2);
        assert_eq!(alerts[1].tool_unread, 4);
        assert_eq!(alerts[1].total_unread, 4);
        drop(alerts);

        // Re-attach UI (simulating resume): UI immediately reconciles to authoritative count 4.
        let ui_capture2 = Arc::clone(&ui_received);
        worker
            .attach_ui_listener(Arc::new(move |state| {
                lock_unpoison(&ui_capture2).push(state.total_unread);
            }))
            .unwrap();
        worker.flush().unwrap();
        assert_eq!(*lock_unpoison(&ui_received), vec![0, 4]);
    }

    #[test]
    fn supports_indicator_dnd_and_disable_clears_counts() {
        let sink = Arc::new(RecordingSink::default());
        let worker = NotificationWorker::start_with_sink(Arc::clone(&sink) as Arc<dyn NotificationSink>);

        let chat = google_source("chat", "acct-1");
        let wordle = NotificationSource::new("wordle", ProviderId::Nytimes, "nyt-1");

        worker.set_do_not_disturb(true).unwrap();
        worker
            .emit(NotificationEvent::unread_count(
                chat.clone(),
                3,
                1,
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
                    body: None,
                    dedupe_key: None,
                }),
            ))
            .unwrap();
        worker
            .emit(NotificationEvent::indicator(wordle.clone(), true, 1))
            .unwrap();

        let state = worker.flush().unwrap();
        assert_eq!(state.total_unread, 3);
        assert!(state.any_indicator);
        assert!(lock_unpoison(&sink.alerts).is_empty());

        // Disabling chat clears its unread count deterministically.
        worker
            .emit(NotificationEvent::adapter_state(
                chat,
                AdapterHealth::Disabled,
                2,
            ))
            .unwrap();
        let cleared = worker.flush().unwrap();
        assert_eq!(cleared.total_unread, 0);
        assert!(cleared.any_indicator);
    }
}
