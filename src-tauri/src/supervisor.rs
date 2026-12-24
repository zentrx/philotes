use crate::{
    adapters::{
        self, google_calendar, google_chat, google_keep, google_messages, google_tasks,
        nytimes_connections, nytimes_connections_archive, nytimes_wordle, nytimes_wordle_archive,
        ToolDescriptor,
    },
    notification::{
        AdapterHealth, NotificationAlert, NotificationEvent, NotificationSink, NotificationSource,
        NotificationState, NotificationWorker, UiSnapshotListener,
    },
    platform::{
        default_platform_adapter, windows_deferred_qa_checklist, ColorScheme, DeferredQaItem,
        PlatformAdapter, PlatformNotificationSink,
    },
    session_broker::{
        AccountSwitchOutcome, AuthState, NewSessionAccount, ProviderId, SessionBroker,
        SessionBrokerSnapshot, SessionPaths, SessionRecord,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};
use url::Url;

/// Active view displayed inside the main Philotes container window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ShellViewMode {
    Tool { tool_id: String },
    Settings,
}

impl Default for ShellViewMode {
    fn default() -> Self {
        Self::Tool {
            tool_id: google_chat::TOOL_ID.to_string(),
        }
    }
}

/// User-facing appearance preference.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

/// Persisted non-account application preferences.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedSettings {
    pub tool_enabled: BTreeMap<String, bool>,
    pub tab_order: Vec<String>,
    pub do_not_disturb: bool,
    #[serde(default)]
    pub theme_preference: ThemePreference,
}

impl Default for PersistedSettings {
    fn default() -> Self {
        let mut tool_enabled = BTreeMap::new();
        let mut tab_order = Vec::new();
        for tool in adapters::registered_tools() {
            tool_enabled.insert(tool.id.clone(), true);
            tab_order.push(tool.id);
        }
        Self {
            tool_enabled,
            tab_order,
            do_not_disturb: false,
            theme_preference: ThemePreference::System,
        }
    }
}

/// Runtime lifecycle record tracked per tool adapter by the Hybrid Supervisor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolRuntimeSnapshot {
    pub descriptor: ToolDescriptor,
    pub enabled: bool,
    pub health: AdapterHealth,
    pub active_account_id: Option<String>,
    pub active_username: Option<String>,
    pub crash_count: u32,
    pub last_error: Option<String>,
    pub should_mount_webview: bool,
    pub suspended: bool,
}

/// Full shell state returned to the frontend on bootstrap or state change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SupervisorSnapshot {
    pub platform: String,
    pub color_scheme: ColorScheme,
    pub theme_preference: ThemePreference,
    pub view_mode: ShellViewMode,
    pub tools: Vec<ToolRuntimeSnapshot>,
    pub sessions: SessionBrokerSnapshot,
    pub notifications: NotificationState,
    pub ui_suspension_enabled: bool,
    pub deferred_windows_qa: Vec<DeferredQaItem>,
}

/// Concrete webview lifecycle action computed by Supervisor and executed by the Tauri runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebviewSyncAction {
    MountOrRemount {
        tool_id: String,
        webview_label: String,
        account_id: String,
        entry_url: Url,
        data_dir: Option<PathBuf>,
        visible: bool,
    },
    SetVisibility {
        tool_id: String,
        webview_label: String,
        visible: bool,
    },
    Unmount {
        tool_id: String,
        webview_label: String,
    },
}

/// Outcome of recording an adapter web-process crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashRecoveryDecision {
    pub tool_id: String,
    pub crash_count: u32,
    pub should_auto_reload: bool,
}

#[derive(Debug, Clone)]
struct ToolRuntimeState {
    descriptor: ToolDescriptor,
    enabled: bool,
    health: AdapterHealth,
    active_account_id: Option<String>,
    mounted_account_id: Option<String>,
    last_reported_unread: u32,
    crash_count: u32,
    last_error: Option<String>,
}

struct SupervisorInner {
    settings: PersistedSettings,
    settings_path: Option<PathBuf>,
    view_mode: ShellViewMode,
    system_color_scheme: ColorScheme,
    tools: BTreeMap<String, ToolRuntimeState>,
}

/// Hybrid Supervisor coordinating independent tool adapters, lightweight SessionBroker,
/// dedicated NotificationWorker, and OS PlatformAdapter boundaries.
///
/// Main UI suspension is intentionally deferred until tool adapter lifecycles settle.
pub struct Supervisor {
    session_broker: SessionBroker,
    notification_worker: NotificationWorker,
    platform: Arc<dyn PlatformAdapter>,
    inner: Mutex<SupervisorInner>,
}

impl Supervisor {
    /// Creates an in-memory Supervisor for unit testing with custom components.
    pub fn with_components(
        session_broker: SessionBroker,
        platform: Arc<dyn PlatformAdapter>,
        settings_path: Option<PathBuf>,
    ) -> Result<Self, String> {
        let sink: Arc<dyn NotificationSink> =
            Arc::new(PlatformNotificationSink::new(Arc::clone(&platform)));
        let notification_worker = NotificationWorker::start_with_sink(sink);
        Self::build(session_broker, notification_worker, platform, settings_path)
    }

    /// Creates a production Supervisor backed by the isolated Tauri configuration directory.
    pub fn start_default() -> Result<Self, String> {
        let paths = SessionPaths::resolve_default();
        let settings_path = paths.settings_file.clone();
        let session_broker = SessionBroker::open(paths.root_dir)?;
        let platform = default_platform_adapter();
        let _ = platform.set_process_name("philotes");
        Self::with_components(session_broker, platform, Some(settings_path))
    }

    /// Creates an ephemeral in-memory Supervisor (convenient default for tests).
    pub fn new() -> Self {
        let platform = default_platform_adapter();
        Self::with_components(SessionBroker::new(), platform, None)
            .expect("in-memory supervisor initialization should not fail")
    }

    fn build(
        session_broker: SessionBroker,
        notification_worker: NotificationWorker,
        platform: Arc<dyn PlatformAdapter>,
        settings_path: Option<PathBuf>,
    ) -> Result<Self, String> {
        let mut settings = load_settings(settings_path.as_deref())?;
        let registered = adapters::registered_tools();

        // Ensure every registered tool has an entry in persisted settings.
        for desc in &registered {
            settings
                .tool_enabled
                .entry(desc.id.clone())
                .or_insert(true);
            if !settings.tab_order.contains(&desc.id) {
                settings.tab_order.push(desc.id.clone());
            }
        }

        notification_worker.set_do_not_disturb(settings.do_not_disturb)?;

        let system_color_scheme = platform.detect_color_scheme();
        let mut tools = BTreeMap::new();
        for desc in registered {
            let enabled = *settings.tool_enabled.get(&desc.id).unwrap_or(&true);
            let active_account = session_broker.active_for_provider(desc.provider);
            let health = if !enabled {
                AdapterHealth::Disabled
            } else if active_account.is_some() {
                AdapterHealth::Starting
            } else {
                AdapterHealth::Unauthenticated
            };
            tools.insert(
                desc.id.clone(),
                ToolRuntimeState {
                    descriptor: desc,
                    enabled,
                    health,
                    active_account_id: active_account.map(|a| a.account_id),
                    mounted_account_id: None,
                    last_reported_unread: 0,
                    crash_count: 0,
                    last_error: None,
                },
            );
        }

        let initial_view_mode = settings
            .tab_order
            .iter()
            .find(|id| tools.get(id.as_str()).map(|t| t.enabled).unwrap_or(false))
            .map(|id| ShellViewMode::Tool {
                tool_id: id.clone(),
            })
            .unwrap_or(ShellViewMode::Settings);

        let supervisor = Self {
            session_broker,
            notification_worker,
            platform,
            inner: Mutex::new(SupervisorInner {
                settings,
                settings_path,
                view_mode: initial_view_mode,
                system_color_scheme,
                tools,
            }),
        };

        supervisor.sync_initial_adapter_states()?;
        Ok(supervisor)
    }

    fn sync_initial_adapter_states(&self) -> Result<(), String> {
        let states: Vec<(String, ProviderId, Option<String>, AdapterHealth)> = {
            let inner = lock_unpoison(&self.inner);
            inner
                .tools
                .values()
                .map(|t| {
                    (
                        t.descriptor.id.clone(),
                        t.descriptor.provider,
                        t.active_account_id.clone(),
                        t.health,
                    )
                })
                .collect()
        };

        for (tool_id, provider, account_id, health) in states {
            if let Some(account_id) = account_id {
                self.notification_worker.emit(NotificationEvent::adapter_state(
                    NotificationSource::new(tool_id, provider, account_id),
                    health,
                    0,
                ))?;
            }
        }
        Ok(())
    }

    pub fn session_broker(&self) -> &SessionBroker {
        &self.session_broker
    }

    pub fn notification_worker(&self) -> &NotificationWorker {
        &self.notification_worker
    }

    pub fn platform(&self) -> &Arc<dyn PlatformAdapter> {
        &self.platform
    }

    pub fn attach_ui_listener(&self, listener: UiSnapshotListener) -> Result<(), String> {
        self.notification_worker.attach_ui_listener(listener)
    }

    pub fn emit(&self, event: NotificationEvent) -> Result<(), String> {
        self.notification_worker.emit(event)
    }

    pub fn set_color_scheme(&self, scheme: ColorScheme) {
        lock_unpoison(&self.inner).system_color_scheme = scheme;
    }

    pub fn effective_color_scheme(&self) -> ColorScheme {
        let inner = lock_unpoison(&self.inner);
        resolve_color_scheme(inner.settings.theme_preference, inner.system_color_scheme)
    }

    pub fn set_theme_preference(&self, preference: ThemePreference) -> Result<ColorScheme, String> {
        let mut inner = lock_unpoison(&self.inner);
        inner.settings.theme_preference = preference;
        save_settings(&inner)?;
        Ok(resolve_color_scheme(
            inner.settings.theme_preference,
            inner.system_color_scheme,
        ))
    }

    /// Updates persisted top-bar tab order while preserving any hidden/omitted tools
    /// in their relative slots so disabled tabs keep a natural position when re-enabled.
    pub fn set_tab_order(&self, requested_order: Vec<String>) -> Result<(), String> {
        let mut inner = lock_unpoison(&self.inner);
        let mut seen = HashSet::new();
        let mut sanitized = Vec::new();
        for id in requested_order {
            if inner.tools.contains_key(&id) && seen.insert(id.clone()) {
                sanitized.push(id);
            }
        }

        if sanitized.is_empty() {
            return Ok(());
        }

        let mut next_order = Vec::with_capacity(inner.tools.len());
        let mut replacement = sanitized.into_iter();
        let mut placed = HashSet::new();
        for existing in &inner.settings.tab_order {
            if !inner.tools.contains_key(existing) || !placed.insert(existing.clone()) {
                continue;
            }
            if seen.contains(existing) {
                if let Some(next_id) = replacement.next() {
                    next_order.push(next_id);
                }
            } else {
                next_order.push(existing.clone());
            }
        }
        for remaining in replacement {
            if !next_order.contains(&remaining) {
                next_order.push(remaining);
            }
        }
        for desc in adapters::registered_tools() {
            if !next_order.contains(&desc.id) {
                next_order.push(desc.id);
            }
        }

        inner.settings.tab_order = next_order;
        save_settings(&inner)
    }

    pub fn reset_tab_order(&self) -> Result<(), String> {
        let mut inner = lock_unpoison(&self.inner);
        inner.settings.tab_order = adapters::registered_tools().into_iter().map(|d| d.id).collect();
        save_settings(&inner)
    }

    pub fn set_do_not_disturb(&self, enabled: bool) -> Result<(), String> {
        {
            let mut inner = lock_unpoison(&self.inner);
            inner.settings.do_not_disturb = enabled;
            save_settings(&inner)?;
        }
        self.notification_worker.set_do_not_disturb(enabled)
    }

    pub fn select_tool(&self, tool_id: &str) -> Result<Vec<WebviewSyncAction>, String> {
        {
            let mut inner = lock_unpoison(&self.inner);
            let Some(tool) = inner.tools.get(tool_id) else {
                return Err(format!("unknown tool adapter: {tool_id}"));
            };
            if !tool.enabled {
                return Err(format!("tool adapter '{tool_id}' is disabled"));
            }
            inner.view_mode = ShellViewMode::Tool {
                tool_id: tool_id.to_string(),
            };
        }
        self.reconcile_webviews()
    }

    pub fn open_settings(&self) -> Result<Vec<WebviewSyncAction>, String> {
        {
            let mut inner = lock_unpoison(&self.inner);
            inner.view_mode = ShellViewMode::Settings;
        }
        self.reconcile_webviews()
    }

    /// Toggles an individual tool adapter independently.
    /// Disabling unmounts its webview and clears its counts in `NotificationWorker`.
    pub fn set_tool_enabled(
        &self,
        tool_id: &str,
        enabled: bool,
    ) -> Result<Vec<WebviewSyncAction>, String> {
        let (provider, account_id) = {
            let mut inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get_mut(tool_id)
                .ok_or_else(|| format!("unknown tool adapter: {tool_id}"))?;
            tool.enabled = enabled;
            tool.last_error = None;
            if !enabled {
                tool.health = AdapterHealth::Disabled;
                tool.last_reported_unread = 0;
                tool.crash_count = 0;
            } else {
                let active = self.session_broker.active_for_provider(tool.descriptor.provider);
                tool.active_account_id = active.as_ref().map(|a| a.account_id.clone());
                tool.health = if active.is_some() {
                    AdapterHealth::Starting
                } else {
                    AdapterHealth::Unauthenticated
                };
            }
            let provider = tool.descriptor.provider;
            let account_id = tool.active_account_id.clone();

            inner.settings.tool_enabled.insert(tool_id.to_string(), enabled);

            if !enabled
                && matches!(&inner.view_mode, ShellViewMode::Tool { tool_id: active_id } if active_id == tool_id)
            {
                inner.view_mode = inner
                    .settings
                    .tab_order
                    .iter()
                    .find(|id| inner.tools.get(id.as_str()).map(|t| t.enabled).unwrap_or(false))
                    .map(|id| ShellViewMode::Tool {
                        tool_id: id.clone(),
                    })
                    .unwrap_or(ShellViewMode::Settings);
            }

            save_settings(&inner)?;
            (provider, account_id)
        };

        if !enabled {
            self.notification_worker.remove_tool(tool_id)?;
        } else if let Some(account_id) = account_id {
            self.notification_worker.emit(NotificationEvent::adapter_state(
                NotificationSource::new(tool_id, provider, account_id),
                AdapterHealth::Starting,
                0,
            ))?;
        }

        self.reconcile_webviews()
    }

    pub fn add_account(
        &self,
        request: NewSessionAccount,
    ) -> Result<(SessionRecord, Vec<WebviewSyncAction>), String> {
        let previous = self
            .session_broker
            .active_for_provider(request.provider)
            .map(|rec| rec.account_id);
        let record = self.session_broker.add_account(request)?;
        let actions = self.handle_pool_change(AccountSwitchOutcome {
            provider: record.provider,
            previous_active_id: previous,
            current_active: Some(record.clone()),
        })?;
        Ok((record, actions))
    }

    pub fn activate_account(
        &self,
        account_id: &str,
    ) -> Result<(AccountSwitchOutcome, Vec<WebviewSyncAction>), String> {
        let outcome = self.session_broker.set_active(account_id)?;
        let actions = self.handle_pool_change(outcome.clone())?;
        Ok((outcome, actions))
    }

    pub fn set_default_account(&self, account_id: &str) -> Result<SessionRecord, String> {
        self.session_broker.set_default(account_id)
    }

    pub fn remove_account(
        &self,
        account_id: &str,
    ) -> Result<(SessionRecord, Vec<WebviewSyncAction>), String> {
        let (removed, outcome) = self.session_broker.remove(account_id)?;
        let actions = self.handle_pool_change(outcome)?;
        Ok((removed, actions))
    }

    fn handle_pool_change(
        &self,
        outcome: AccountSwitchOutcome,
    ) -> Result<Vec<WebviewSyncAction>, String> {
        let affected_tools: Vec<String> = {
            let mut inner = lock_unpoison(&self.inner);
            let mut affected = Vec::new();
            for tool in inner.tools.values_mut() {
                if tool.descriptor.provider != outcome.provider {
                    continue;
                }
                affected.push(tool.descriptor.id.clone());
                tool.active_account_id = outcome
                    .current_active
                    .as_ref()
                    .map(|rec| rec.account_id.clone());
                tool.last_reported_unread = 0;
                tool.crash_count = 0;
                tool.last_error = None;
                tool.health = if !tool.enabled {
                    AdapterHealth::Disabled
                } else if tool.active_account_id.is_some() {
                    AdapterHealth::Starting
                } else {
                    AdapterHealth::Unauthenticated
                };
            }
            affected
        };

        for tool_id in &affected_tools {
            if let Some(prev_id) = &outcome.previous_active_id {
                let prev_source = NotificationSource::new(tool_id, outcome.provider, prev_id);
                self.notification_worker.remove_source(prev_source.key())?;
            }
            if let Some(curr) = &outcome.current_active {
                let is_enabled = lock_unpoison(&self.inner)
                    .tools
                    .get(tool_id)
                    .map(|t| t.enabled)
                    .unwrap_or(false);
                if is_enabled {
                    self.notification_worker.emit(NotificationEvent::adapter_state(
                        NotificationSource::new(tool_id, outcome.provider, &curr.account_id),
                        AdapterHealth::Starting,
                        0,
                    ))?;
                }
            }
        }

        self.reconcile_webviews()
    }

    /// Computes exact mount/remount/visibility/unmount actions needed so the Tauri
    /// runtime stays synchronized with Supervisor and SessionBroker state.
    pub fn reconcile_webviews(&self) -> Result<Vec<WebviewSyncAction>, String> {
        let mut inner = lock_unpoison(&self.inner);
        let active_tool_id = match &inner.view_mode {
            ShellViewMode::Tool { tool_id } => Some(tool_id.clone()),
            ShellViewMode::Settings => None,
        };

        let mut actions = Vec::new();
        for tool in inner.tools.values_mut() {
            let desired_account = if tool.enabled {
                self.session_broker.active_for_provider(tool.descriptor.provider)
            } else {
                None
            };

            tool.active_account_id = desired_account.as_ref().map(|a| a.account_id.clone());

            match desired_account {
                None => {
                    if tool.mounted_account_id.take().is_some() {
                        actions.push(WebviewSyncAction::Unmount {
                            tool_id: tool.descriptor.id.clone(),
                            webview_label: tool.descriptor.webview_label.clone(),
                        });
                    }
                    tool.health = if tool.enabled {
                        AdapterHealth::Unauthenticated
                    } else {
                        AdapterHealth::Disabled
                    };
                }
                Some(account) => {
                    let visible = active_tool_id.as_deref() == Some(tool.descriptor.id.as_str());
                    let needs_mount =
                        tool.mounted_account_id.as_deref() != Some(account.account_id.as_str());

                    if needs_mount {
                        let entry_url = entry_url_for_tool(&tool.descriptor.id, &account)?;
                        let data_dir = self.session_broker.profile_webview_data_dir(&account)?;
                        tool.mounted_account_id = Some(account.account_id.clone());
                        if matches!(
                            tool.health,
                            AdapterHealth::Disabled | AdapterHealth::Unauthenticated
                        ) {
                            tool.health = AdapterHealth::Starting;
                        }
                        actions.push(WebviewSyncAction::MountOrRemount {
                            tool_id: tool.descriptor.id.clone(),
                            webview_label: tool.descriptor.webview_label.clone(),
                            account_id: account.account_id,
                            entry_url,
                            data_dir,
                            visible,
                        });
                    } else {
                        actions.push(WebviewSyncAction::SetVisibility {
                            tool_id: tool.descriptor.id.clone(),
                            webview_label: tool.descriptor.webview_label.clone(),
                            visible,
                        });
                    }
                }
            }
        }

        Ok(actions)
    }

    /// Processes a structured DOM bridge message emitted by the Google Chat adapter.
    pub fn handle_google_chat_bridge_message(
        &self,
        account_id: &str,
        raw_json: &str,
    ) -> Result<(), String> {
        let prev_unread = {
            let inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get(google_chat::TOOL_ID)
                .ok_or_else(|| "Google Chat adapter is not registered".to_string())?;
            if !tool.enabled || tool.active_account_id.as_deref() != Some(account_id) {
                return Ok(());
            }
            tool.last_reported_unread
        };

        let event = google_chat::parse_bridge_payload(account_id, raw_json, prev_unread)?;
        if let crate::notification::NotificationEventKind::UnreadCount { count, .. } = &event.kind {
            let mut inner = lock_unpoison(&self.inner);
            if let Some(tool) = inner.tools.get_mut(google_chat::TOOL_ID) {
                tool.last_reported_unread = *count;
                tool.health = AdapterHealth::Ready;
                tool.last_error = None;
            }
        }
        let _ = self
            .session_broker
            .set_auth_state(account_id, AuthState::Authenticated);
        self.notification_worker.emit(event)
    }

    /// Processes a structured DOM bridge message emitted by the Google Messages adapter.
    pub fn handle_google_messages_bridge_message(
        &self,
        account_id: &str,
        raw_json: &str,
    ) -> Result<(), String> {
        let prev_unread = {
            let inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get(google_messages::TOOL_ID)
                .ok_or_else(|| "Google Messages adapter is not registered".to_string())?;
            if !tool.enabled || tool.active_account_id.as_deref() != Some(account_id) {
                return Ok(());
            }
            tool.last_reported_unread
        };

        let event = google_messages::parse_bridge_payload(account_id, raw_json, prev_unread)?;
        if let crate::notification::NotificationEventKind::UnreadCount { count, .. } = &event.kind {
            let mut inner = lock_unpoison(&self.inner);
            if let Some(tool) = inner.tools.get_mut(google_messages::TOOL_ID) {
                tool.last_reported_unread = *count;
                tool.health = AdapterHealth::Ready;
                tool.last_error = None;
            }
        }
        let _ = self
            .session_broker
            .set_auth_state(account_id, AuthState::Authenticated);
        self.notification_worker.emit(event)
    }

    /// Processes a structured completion-status bridge message emitted by the NYTimes Wordle adapter.
    pub fn handle_nytimes_wordle_bridge_message(
        &self,
        account_id: &str,
        raw_json: &str,
    ) -> Result<(), String> {
        {
            let inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get(nytimes_wordle::TOOL_ID)
                .ok_or_else(|| "NYTimes Wordle adapter is not registered".to_string())?;
            if !tool.enabled || tool.active_account_id.as_deref() != Some(account_id) {
                return Ok(());
            }
        }

        let event = nytimes_wordle::parse_bridge_payload(account_id, raw_json)?;
        {
            let mut inner = lock_unpoison(&self.inner);
            if let Some(tool) = inner.tools.get_mut(nytimes_wordle::TOOL_ID) {
                tool.health = AdapterHealth::Ready;
                tool.last_error = None;
            }
        }
        let _ = self
            .session_broker
            .set_auth_state(account_id, AuthState::Authenticated);
        self.notification_worker.emit(event)
    }

    /// Records structural page-load health updates (e.g. `chat.google.com` vs `accounts.google.com`).
    pub fn record_tool_page_url(&self, tool_id: &str, account_id: &str, url: &Url) -> Result<(), String> {
        let health = match tool_id {
            google_chat::TOOL_ID => google_chat::health_from_loaded_url(url),
            google_messages::TOOL_ID => google_messages::health_from_loaded_url(url),
            google_keep::TOOL_ID => google_keep::health_from_loaded_url(url),
            google_tasks::TOOL_ID => google_tasks::health_from_loaded_url(url),
            google_calendar::TOOL_ID => google_calendar::health_from_loaded_url(url),
            nytimes_wordle::TOOL_ID => nytimes_wordle::health_from_loaded_url(url),
            nytimes_wordle_archive::TOOL_ID => nytimes_wordle_archive::health_from_loaded_url(url),
            nytimes_connections::TOOL_ID => nytimes_connections::health_from_loaded_url(url),
            nytimes_connections_archive::TOOL_ID => {
                nytimes_connections_archive::health_from_loaded_url(url)
            }
            _ => None,
        };

        let Some(health) = health else {
            return Ok(());
        };

        let provider = {
            let mut inner = lock_unpoison(&self.inner);
            let Some(tool) = inner.tools.get_mut(tool_id) else {
                return Ok(());
            };
            if !tool.enabled || tool.active_account_id.as_deref() != Some(account_id) {
                return Ok(());
            }
            tool.health = health;
            if health == AdapterHealth::Ready {
                tool.crash_count = 0;
                tool.last_error = None;
            }
            tool.descriptor.provider
        };

        match health {
            AdapterHealth::Ready => {
                let _ = self
                    .session_broker
                    .set_auth_state(account_id, AuthState::Authenticated);
            }
            AdapterHealth::AuthRequired => {
                let _ = self
                    .session_broker
                    .set_auth_state(account_id, AuthState::PendingAuth);
            }
            _ => {}
        }

        self.notification_worker.emit(NotificationEvent::adapter_state(
            NotificationSource::new(tool_id, provider, account_id),
            health,
            0,
        ))
    }

    /// Records a web-process crash for an isolated tool adapter and decides bounded auto-recovery.
    pub fn record_tool_crash(
        &self,
        tool_id: &str,
        account_id: &str,
        reason: impl Into<String>,
    ) -> Result<CrashRecoveryDecision, String> {
        let reason_str = reason.into();
        let (provider, crash_count, should_auto_reload) = {
            let mut inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get_mut(tool_id)
                .ok_or_else(|| format!("unknown tool adapter: {tool_id}"))?;
            tool.crash_count = tool.crash_count.saturating_add(1);
            tool.health = AdapterHealth::Crashed;
            tool.last_error = Some(reason_str);
            let max_reloads = match tool_id {
                google_messages::TOOL_ID => google_messages::MAX_AUTO_CRASH_RELOADS,
                google_keep::TOOL_ID => google_keep::MAX_AUTO_CRASH_RELOADS,
                google_tasks::TOOL_ID => google_tasks::MAX_AUTO_CRASH_RELOADS,
                google_calendar::TOOL_ID => google_calendar::MAX_AUTO_CRASH_RELOADS,
                nytimes_wordle::TOOL_ID => nytimes_wordle::MAX_AUTO_CRASH_RELOADS,
                nytimes_wordle_archive::TOOL_ID => nytimes_wordle_archive::MAX_AUTO_CRASH_RELOADS,
                nytimes_connections::TOOL_ID => nytimes_connections::MAX_AUTO_CRASH_RELOADS,
                nytimes_connections_archive::TOOL_ID => {
                    nytimes_connections_archive::MAX_AUTO_CRASH_RELOADS
                }
                _ => google_chat::MAX_AUTO_CRASH_RELOADS,
            };
            let should_reload = tool.enabled && tool.crash_count <= max_reloads;
            (tool.descriptor.provider, tool.crash_count, should_reload)
        };

        self.notification_worker.emit(NotificationEvent::adapter_state(
            NotificationSource::new(tool_id, provider, account_id),
            AdapterHealth::Crashed,
            0,
        ))?;

        Ok(CrashRecoveryDecision {
            tool_id: tool_id.to_string(),
            crash_count,
            should_auto_reload,
        })
    }

    /// Returns the entry URL to reload when the user double-clicks a tab header,
    /// resetting crash counters so manual reload gives immediate recovery feedback.
    pub fn refresh_url_for_tool(&self, tool_id: &str) -> Result<Option<(String, Url)>, String> {
        let (webview_label, provider, enabled) = {
            let mut inner = lock_unpoison(&self.inner);
            let tool = inner
                .tools
                .get_mut(tool_id)
                .ok_or_else(|| format!("unknown tool adapter: {tool_id}"))?;
            if tool.enabled && tool.active_account_id.is_some() {
                tool.crash_count = 0;
                tool.last_error = None;
                tool.health = AdapterHealth::Starting;
            }
            (
                tool.descriptor.webview_label.clone(),
                tool.descriptor.provider,
                tool.enabled,
            )
        };
        if !enabled {
            return Ok(None);
        }
        let Some(account) = self.session_broker.active_for_provider(provider) else {
            return Ok(None);
        };
        self.notification_worker.emit(NotificationEvent::adapter_state(
            NotificationSource::new(tool_id, provider, &account.account_id),
            AdapterHealth::Starting,
            0,
        ))?;
        let url = entry_url_for_tool(tool_id, &account)?;
        Ok(Some((webview_label, url)))
    }

    /// Emits a diagnostic test notification through the approved `NotificationWorker` contract.
    pub fn emit_test_notification(&self) -> Result<NotificationState, String> {
        let account_id = self
            .session_broker
            .active_for_provider(ProviderId::Google)
            .map(|r| r.account_id)
            .unwrap_or_else(|| "diagnostic-account".to_string());

        let current_count = self
            .notification_worker
            .snapshot()
            .by_tool
            .get(google_chat::TOOL_ID)
            .map(|s| s.unread_count)
            .unwrap_or(0);
        let next_count = current_count.saturating_add(1);

        self.notification_worker.emit(NotificationEvent::unread_count(
            NotificationSource::new(google_chat::TOOL_ID, ProviderId::Google, account_id),
            next_count,
            0,
            Some(NotificationAlert {
                title: "Google Chat (Test)".to_string(),
                body: Some(format!("Diagnostic notification ({next_count} total unread)")),
                dedupe_key: None,
            }),
        ))?;

        self.notification_worker.flush()
    }

    /// Returns whether the currently active view requires a mounted tool webview below the top bar.
    pub fn active_visible_tool_webview(&self) -> Option<String> {
        let inner = lock_unpoison(&self.inner);
        let ShellViewMode::Tool { tool_id } = &inner.view_mode else {
            return None;
        };
        let tool = inner.tools.get(tool_id)?;
        if tool.enabled && tool.mounted_account_id.is_some() {
            Some(tool.descriptor.webview_label.clone())
        } else {
            None
        }
    }

    pub fn snapshot(&self) -> SupervisorSnapshot {
        let sessions = self.session_broker.snapshot();
        let notifications = self.notification_worker.snapshot();

        let username_by_id: HashMap<&str, &str> = sessions
            .pools
            .iter()
            .flat_map(|pool| pool.accounts.iter())
            .map(|acc| (acc.account_id.as_str(), acc.username.as_str()))
            .collect();

        let inner = lock_unpoison(&self.inner);
        let tools = inner
            .settings
            .tab_order
            .iter()
            .filter_map(|id| inner.tools.get(id))
            .map(|tool| {
                let active_username = tool
                    .active_account_id
                    .as_deref()
                    .and_then(|id| username_by_id.get(id).copied())
                    .map(str::to_string);
                ToolRuntimeSnapshot {
                    descriptor: tool.descriptor.clone(),
                    enabled: tool.enabled,
                    health: tool.health,
                    active_account_id: tool.active_account_id.clone(),
                    active_username,
                    crash_count: tool.crash_count,
                    last_error: tool.last_error.clone(),
                    should_mount_webview: tool.enabled && tool.active_account_id.is_some(),
                    // Remains false until tab/UI suspension is implemented after adapter lifecycles settle.
                    suspended: false,
                }
            })
            .collect();

        SupervisorSnapshot {
            platform: self.platform.platform_name().to_string(),
            color_scheme: resolve_color_scheme(inner.settings.theme_preference, inner.system_color_scheme),
            theme_preference: inner.settings.theme_preference,
            view_mode: inner.view_mode.clone(),
            tools,
            sessions,
            notifications,
            // UI suspension is intentionally deferred until adapter lifecycles settle.
            ui_suspension_enabled: false,
            deferred_windows_qa: windows_deferred_qa_checklist(),
        }
    }
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

fn resolve_color_scheme(preference: ThemePreference, system_scheme: ColorScheme) -> ColorScheme {
    match preference {
        ThemePreference::System => system_scheme,
        ThemePreference::Dark => ColorScheme::Dark,
        ThemePreference::Light => ColorScheme::Light,
    }
}

fn entry_url_for_tool(tool_id: &str, account: &SessionRecord) -> Result<Url, String> {
    match tool_id {
        google_chat::TOOL_ID => Ok(google_chat::build_entry_url(Some(&account.username))),
        google_messages::TOOL_ID => Ok(google_messages::build_entry_url()),
        google_keep::TOOL_ID => Ok(google_keep::build_entry_url(Some(&account.username))),
        google_tasks::TOOL_ID => Ok(google_tasks::build_entry_url(Some(&account.username))),
        google_calendar::TOOL_ID => Ok(google_calendar::build_entry_url(Some(&account.username))),
        nytimes_wordle::TOOL_ID => Ok(nytimes_wordle::build_entry_url()),
        nytimes_wordle_archive::TOOL_ID => Ok(nytimes_wordle_archive::build_entry_url()),
        nytimes_connections::TOOL_ID => Ok(nytimes_connections::build_entry_url()),
        nytimes_connections_archive::TOOL_ID => Ok(nytimes_connections_archive::build_entry_url()),
        other => Err(format!("no adapter entry URL registered for tool '{other}'")),
    }
}

fn load_settings(path: Option<&std::path::Path>) -> Result<PersistedSettings, String> {
    let Some(path) = path else {
        return Ok(PersistedSettings::default());
    };
    if !path.exists() {
        return Ok(PersistedSettings::default());
    }
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("failed to read settings {}: {err}", path.display()))?;
    serde_json::from_str(&raw)
        .map_err(|err| format!("failed to parse settings {}: {err}", path.display()))
}

fn save_settings(inner: &SupervisorInner) -> Result<(), String> {
    let Some(path) = &inner.settings_path else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create settings dir {}: {err}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(&inner.settings)
        .map_err(|err| format!("failed to serialize settings: {err}"))?;
    fs::write(&tmp, raw)
        .map_err(|err| format!("failed to write temp settings {}: {err}", tmp.display()))?;
    fs::rename(&tmp, path)
        .map_err(|err| format!("failed to persist settings {}: {err}", path.display()))
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{ColorScheme, DesktopNotificationRequest, PlatformAdapter};

    #[derive(Default)]
    struct TestPlatform {
        alerts: Mutex<Vec<DesktopNotificationRequest>>,
        badges: Mutex<Vec<(u32, bool)>>,
    }

    impl PlatformAdapter for TestPlatform {
        fn platform_name(&self) -> &'static str {
            "linux-test"
        }

        fn set_process_name(&self, _name: &str) -> Result<(), String> {
            Ok(())
        }

        fn open_external_url(&self, _url: &Url) -> Result<(), String> {
            Ok(())
        }

        fn detect_color_scheme(&self) -> ColorScheme {
            ColorScheme::Dark
        }

        fn deliver_desktop_notification(&self, req: &DesktopNotificationRequest) -> Result<(), String> {
            self.alerts.lock().unwrap().push(req.clone());
            Ok(())
        }

        fn update_taskbar_badge(&self, total_unread: u32, indicator_active: bool) -> Result<(), String> {
            self.badges.lock().unwrap().push((total_unread, indicator_active));
            Ok(())
        }
    }

    #[test]
    fn google_chat_lifecycle_account_swap_toggle_and_crash_recovery() {
        let platform = Arc::new(TestPlatform::default());
        let supervisor = Supervisor::with_components(
            SessionBroker::new(),
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            None,
        )
        .unwrap();

        // Initially 0 accounts -> Google Chat is Unauthenticated and not mounted.
        let initial = supervisor.snapshot();
        assert_eq!(initial.tools.len(), 9);
        let chat_init = initial.tools.iter().find(|t| t.descriptor.id == "chat").unwrap();
        assert_eq!(chat_init.health, AdapterHealth::Unauthenticated);
        assert!(!chat_init.should_mount_webview);
        assert!(!initial.ui_suspension_enabled);

        // Adding a Google account triggers mount actions for Google pool tools (chat active, msgs hidden).
        let (acct1, actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Work".to_string(),
                username: "work@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();
        assert!(actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::MountOrRemount { tool_id, account_id, visible: true, .. }
                if tool_id == "chat" && account_id == &acct1.account_id
        )));
        assert!(actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::MountOrRemount { tool_id, account_id, visible: false, .. }
                if tool_id == "msgs" && account_id == &acct1.account_id
        )));

        // Incoming bridge payload flows into NotificationWorker -> PlatformAdapter.
        supervisor
            .handle_google_chat_bridge_message(
                &acct1.account_id,
                r#"{"kind":"unread_count","unread_count":4,"sequence":1}"#,
            )
            .unwrap();
        let notif = supervisor.notification_worker().flush().unwrap();
        assert_eq!(notif.total_unread, 4);
        assert_eq!(notif.by_tool.get("chat").map(|s| s.unread_count), Some(4));
        assert_eq!(platform.alerts.lock().unwrap().len(), 1);

        // Swapping to a second Google account clears old account counts and remounts Google tools.
        let (acct2, swap_actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Personal".to_string(),
                username: "me@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();
        assert!(swap_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::MountOrRemount { tool_id, account_id, .. }
                if tool_id == "chat" && account_id == &acct2.account_id
        )));
        assert!(swap_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::MountOrRemount { tool_id, account_id, .. }
                if tool_id == "msgs" && account_id == &acct2.account_id
        )));
        let post_swap = supervisor.notification_worker().flush().unwrap();
        assert_eq!(post_swap.total_unread, 0);

        // Bounded crash recovery reloads up to MAX_AUTO_CRASH_RELOADS times, then stops looping.
        for attempt in 1..=google_chat::MAX_AUTO_CRASH_RELOADS {
            let decision = supervisor
                .record_tool_crash("chat", &acct2.account_id, "web process crashed")
                .unwrap();
            assert_eq!(decision.crash_count, attempt);
            assert!(decision.should_auto_reload);
        }
        let exhausted = supervisor
            .record_tool_crash("chat", &acct2.account_id, "repeated crash")
            .unwrap();
        assert!(!exhausted.should_auto_reload);

        // Disabling Google Chat unmounts webview and clears notification state.
        let disable_actions = supervisor.set_tool_enabled("chat", false).unwrap();
        assert!(disable_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::Unmount { tool_id, .. } if tool_id == "chat"
        )));
        let after_disable = supervisor.snapshot();
        let chat_after = after_disable.tools.iter().find(|t| t.descriptor.id == "chat").unwrap();
        assert!(!chat_after.enabled);
        assert_eq!(chat_after.health, AdapterHealth::Disabled);
    }

    #[test]
    fn settings_visibility_toggles_without_remount_and_persists_preferences() {
        let dir = std::env::temp_dir().join(format!(
            "philotes-sup-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let settings_path = dir.join("settings.json");

        let platform = Arc::new(TestPlatform::default());
        let broker = SessionBroker::open(dir.clone()).unwrap();
        let supervisor = Supervisor::with_components(
            broker,
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            Some(settings_path.clone()),
        )
        .unwrap();

        let (acct, _) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Primary".to_string(),
                username: "primary@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();

        // Opening Settings hides mounted webviews rather than unmounting them.
        let hide_actions = supervisor.open_settings().unwrap();
        assert!(hide_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: false, .. } if tool_id == "chat"
        )));
        assert!(hide_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: false, .. } if tool_id == "msgs"
        )));
        assert_eq!(supervisor.active_visible_tool_webview(), None);

        // Selecting Chat again shows the existing Chat webview and keeps Messages hidden.
        let show_actions = supervisor.select_tool("chat").unwrap();
        assert!(show_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: true, .. } if tool_id == "chat"
        )));
        assert!(show_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: false, .. } if tool_id == "msgs"
        )));
        assert_eq!(
            supervisor.active_visible_tool_webview().as_deref(),
            Some("tool-chat")
        );

        // Structural page URL transitions update explicit adapter health and auth state.
        supervisor
            .record_tool_page_url(
                "chat",
                &acct.account_id,
                &Url::parse("https://accounts.google.com/v3/signin").unwrap(),
            )
            .unwrap();
        assert_eq!(supervisor.snapshot().tools[0].health, AdapterHealth::AuthRequired);

        supervisor
            .record_tool_page_url(
                "chat",
                &acct.account_id,
                &Url::parse("https://chat.google.com/u/0/").unwrap(),
            )
            .unwrap();
        assert_eq!(supervisor.snapshot().tools[0].health, AdapterHealth::Ready);
        assert_eq!(
            supervisor.session_broker().resolve(&acct.account_id).unwrap().auth_state,
            AuthState::Authenticated
        );

        // Double-click manual refresh resets crash state and returns ServiceLogin URL.
        supervisor
            .record_tool_crash("chat", &acct.account_id, "simulated crash")
            .unwrap();
        let (label, refresh_url) = supervisor.refresh_url_for_tool("chat").unwrap().unwrap();
        assert_eq!(label, "tool-chat");
        assert_eq!(refresh_url.host_str(), Some("accounts.google.com"));
        assert_eq!(supervisor.snapshot().tools[0].crash_count, 0);

        // Persisted settings survive reload.
        supervisor.set_do_not_disturb(true).unwrap();
        supervisor.set_tool_enabled("chat", false).unwrap();

        let reloaded = Supervisor::with_components(
            SessionBroker::open(dir.clone()).unwrap(),
            platform as Arc<dyn PlatformAdapter>,
            Some(settings_path),
        )
        .unwrap();
        let snap = reloaded.snapshot();
        assert!(snap.notifications.do_not_disturb);
        assert!(!snap.tools[0].enabled);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn google_messages_multi_tool_aggregation_switching_toggle_and_crash_isolation() {
        let platform = Arc::new(TestPlatform::default());
        let supervisor = Supervisor::with_components(
            SessionBroker::new(),
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            None,
        )
        .unwrap();

        let (acct, _) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Primary".to_string(),
                username: "primary@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();

        // Switching to Messages shows tool-msgs and hides tool-chat without remounting.
        let switch_actions = supervisor.select_tool("msgs").unwrap();
        assert!(switch_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: true, .. } if tool_id == "msgs"
        )));
        assert!(switch_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::SetVisibility { tool_id, visible: false, .. } if tool_id == "chat"
        )));
        assert_eq!(
            supervisor.active_visible_tool_webview().as_deref(),
            Some("tool-msgs")
        );

        // Structural URL health for Messages (/web/authentication vs /web/conversations).
        supervisor
            .record_tool_page_url(
                "msgs",
                &acct.account_id,
                &Url::parse("https://messages.google.com/web/authentication").unwrap(),
            )
            .unwrap();
        let msgs_snap = supervisor
            .snapshot()
            .tools
            .into_iter()
            .find(|t| t.descriptor.id == "msgs")
            .unwrap();
        assert_eq!(msgs_snap.health, AdapterHealth::AuthRequired);

        supervisor
            .record_tool_page_url(
                "msgs",
                &acct.account_id,
                &Url::parse("https://messages.google.com/web/conversations").unwrap(),
            )
            .unwrap();
        let msgs_ready = supervisor
            .snapshot()
            .tools
            .into_iter()
            .find(|t| t.descriptor.id == "msgs")
            .unwrap();
        assert_eq!(msgs_ready.health, AdapterHealth::Ready);

        // Multi-tool badge aggregation: Chat (2) + Messages (3) => total 5 across worker & taskbar.
        supervisor
            .handle_google_chat_bridge_message(
                &acct.account_id,
                r#"{"kind":"unread_count","unread_count":2,"sequence":1}"#,
            )
            .unwrap();
        supervisor
            .handle_google_messages_bridge_message(
                &acct.account_id,
                r#"{"kind":"unread_count","unread_count":3,"sequence":1}"#,
            )
            .unwrap();
        let agg = supervisor.notification_worker().flush().unwrap();
        assert_eq!(agg.total_unread, 5);
        assert_eq!(agg.by_tool.get("chat").map(|s| s.unread_count), Some(2));
        assert_eq!(agg.by_tool.get("msgs").map(|s| s.unread_count), Some(3));
        assert_eq!(platform.badges.lock().unwrap().last().copied(), Some((5, false)));

        // Crash in Messages is isolated: Chat stays Ready with 0 crashes.
        let crash = supervisor
            .record_tool_crash("msgs", &acct.account_id, "messages web process crash")
            .unwrap();
        assert_eq!(crash.crash_count, 1);
        assert!(crash.should_auto_reload);
        let snap_after_crash = supervisor.snapshot();
        let chat_after_crash = snap_after_crash.tools.iter().find(|t| t.descriptor.id == "chat").unwrap();
        let msgs_after_crash = snap_after_crash.tools.iter().find(|t| t.descriptor.id == "msgs").unwrap();
        assert_eq!(chat_after_crash.crash_count, 0);
        assert_eq!(chat_after_crash.health, AdapterHealth::Ready);
        assert_eq!(msgs_after_crash.crash_count, 1);
        assert_eq!(msgs_after_crash.health, AdapterHealth::Crashed);

        // Manual refresh returns direct Messages web URL and resets crash count.
        let (label, refresh_url) = supervisor.refresh_url_for_tool("msgs").unwrap().unwrap();
        assert_eq!(label, "tool-msgs");
        assert_eq!(refresh_url.as_str(), google_messages::DEFAULT_URL);

        // Disabling Messages unmounts only Messages and drops total unread from 5 -> 2 (Chat preserved).
        let disable_actions = supervisor.set_tool_enabled("msgs", false).unwrap();
        assert!(disable_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::Unmount { tool_id, .. } if tool_id == "msgs"
        )));
        assert!(!disable_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::Unmount { tool_id, .. } if tool_id == "chat"
        )));
        let post_disable = supervisor.notification_worker().flush().unwrap();
        assert_eq!(post_disable.total_unread, 2);
        assert_eq!(post_disable.by_tool.get("chat").map(|s| s.unread_count), Some(2));
        assert!(!post_disable.by_tool.contains_key("msgs"));
    }

    #[test]
    fn keep_tasks_calendar_mount_switch_health_toggle_and_isolate_crashes() {
        let platform = Arc::new(TestPlatform::default());
        let supervisor = Supervisor::with_components(
            SessionBroker::new(),
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            None,
        )
        .unwrap();

        // Adding one Google account mounts all 5 Google pool tools (chat visible, others background).
        let (acct, actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Workspace".to_string(),
                username: "user@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();

        for expected_id in ["keep", "tasks", "calendar"] {
            assert!(
                actions.iter().any(|a| matches!(
                    a,
                    WebviewSyncAction::MountOrRemount { tool_id, account_id, visible: false, .. }
                        if tool_id == expected_id && account_id == &acct.account_id
                )),
                "expected background mount action for {expected_id}"
            );
        }

        // Switching tabs shows only the selected tool webview without remounting.
        for (tool_id, expected_label) in [
            ("keep", "tool-keep"),
            ("tasks", "tool-tasks"),
            ("calendar", "tool-calendar"),
        ] {
            let switch_actions = supervisor.select_tool(tool_id).unwrap();
            assert!(switch_actions.iter().any(|a| matches!(
                a,
                WebviewSyncAction::SetVisibility { tool_id: id, visible: true, .. } if id == tool_id
            )));
            assert_eq!(
                supervisor.active_visible_tool_webview().as_deref(),
                Some(expected_label)
            );
        }

        // Structural URL health transitions for keep, tasks, and calendar.
        for (tool_id, ready_url) in [
            ("keep", "https://keep.google.com/u/0/"),
            ("tasks", "https://tasks.google.com/u/0/"),
            ("calendar", "https://calendar.google.com/calendar/u/0/r"),
        ] {
            supervisor
                .record_tool_page_url(tool_id, &acct.account_id, &Url::parse(ready_url).unwrap())
                .unwrap();
            let snap = supervisor
                .snapshot()
                .tools
                .into_iter()
                .find(|t| t.descriptor.id == tool_id)
                .unwrap();
            assert_eq!(snap.health, AdapterHealth::Ready);
        }

        // Refresh URLs use ServiceLogin with mail (keep/tasks) and cl (calendar).
        let (keep_label, keep_url) = supervisor.refresh_url_for_tool("keep").unwrap().unwrap();
        assert_eq!(keep_label, "tool-keep");
        assert!(keep_url.as_str().contains("keep.google.com"));

        let (tasks_label, tasks_url) = supervisor.refresh_url_for_tool("tasks").unwrap().unwrap();
        assert_eq!(tasks_label, "tool-tasks");
        assert!(tasks_url.as_str().contains("tasks.google.com"));

        let (cal_label, cal_url) = supervisor.refresh_url_for_tool("calendar").unwrap().unwrap();
        assert_eq!(cal_label, "tool-calendar");
        assert!(cal_url.as_str().contains("service=cl"));
        assert!(cal_url.as_str().contains("calendar.google.com"));

        // Crash in calendar is isolated from keep & tasks; disabling tasks leaves keep & calendar mounted.
        let crash = supervisor
            .record_tool_crash("calendar", &acct.account_id, "calendar renderer crash")
            .unwrap();
        assert_eq!(crash.crash_count, 1);
        assert!(crash.should_auto_reload);

        let disable_tasks = supervisor.set_tool_enabled("tasks", false).unwrap();
        assert!(disable_tasks.iter().any(|a| matches!(
            a,
            WebviewSyncAction::Unmount { tool_id, .. } if tool_id == "tasks"
        )));
        assert!(!disable_tasks.iter().any(|a| matches!(
            a,
            WebviewSyncAction::Unmount { tool_id, .. } if tool_id == "keep" || tool_id == "calendar"
        )));
    }

    #[test]
    fn nytimes_pool_isolates_from_google_drives_wordle_dot_and_swaps_accounts() {
        let platform = Arc::new(TestPlatform::default());
        let supervisor = Supervisor::with_components(
            SessionBroker::new(),
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            None,
        )
        .unwrap();

        // Adding a Google account mounts Google tools only; NYTimes tools remain Unauthenticated.
        let (google_acct, google_actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Google Primary".to_string(),
                username: "g@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();
        for nyt_id in ["wordle", "wordle_archive", "connections", "connections_archive"] {
            assert!(!google_actions.iter().any(|a| matches!(
                a,
                WebviewSyncAction::MountOrRemount { tool_id, .. } if tool_id == nyt_id
            )));
            let snap = supervisor
                .snapshot()
                .tools
                .into_iter()
                .find(|t| t.descriptor.id == nyt_id)
                .unwrap();
            assert_eq!(snap.health, AdapterHealth::Unauthenticated);
            assert!(!snap.should_mount_webview);
        }

        // Record an unread count on Google Chat to verify NYTimes mutations never clobber Google state.
        supervisor
            .handle_google_chat_bridge_message(
                &google_acct.account_id,
                r#"{"kind":"unread_count","unread_count":2,"sequence":1}"#,
            )
            .unwrap();

        // Adding an NYTimes account mounts all 4 NYTimes tools without remounting Google tools.
        let (nyt_acct1, nyt_actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Nytimes,
                display_name: "NYT Sub".to_string(),
                username: "nyt@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();
        for nyt_id in ["wordle", "wordle_archive", "connections", "connections_archive"] {
            assert!(
                nyt_actions.iter().any(|a| matches!(
                    a,
                    WebviewSyncAction::MountOrRemount { tool_id, account_id, visible: false, .. }
                        if tool_id == nyt_id && account_id == &nyt_acct1.account_id
                )),
                "expected background mount for {nyt_id}"
            );
        }
        assert!(!nyt_actions.iter().any(|a| matches!(
            a,
            WebviewSyncAction::MountOrRemount { tool_id, .. } if tool_id == "chat"
        )));

        // Wordle completion bridge drives canonical Indicator dot without altering Google unread count.
        supervisor
            .handle_nytimes_wordle_bridge_message(
                &nyt_acct1.account_id,
                r#"{"kind":"completion","completed":false,"sequence":1}"#,
            )
            .unwrap();
        let notif_unfinished = supervisor.notification_worker().flush().unwrap();
        assert_eq!(notif_unfinished.total_unread, 2);
        assert!(notif_unfinished.any_indicator);
        assert_eq!(
            notif_unfinished.by_tool.get("wordle").map(|s| s.indicator_active),
            Some(true)
        );
        assert_eq!(platform.badges.lock().unwrap().last().copied(), Some((2, true)));

        supervisor
            .handle_nytimes_wordle_bridge_message(
                &nyt_acct1.account_id,
                r#"{"kind":"completion","completed":true,"sequence":2}"#,
            )
            .unwrap();
        let notif_finished = supervisor.notification_worker().flush().unwrap();
        assert_eq!(notif_finished.total_unread, 2);
        assert!(!notif_finished.any_indicator);
        assert_eq!(
            notif_finished.by_tool.get("wordle").map(|s| s.indicator_active),
            Some(false)
        );

        // Structural paywall / login URLs surface AuthRequired for archive & puzzle adapters.
        supervisor
            .record_tool_page_url(
                "wordle_archive",
                &nyt_acct1.account_id,
                &Url::parse("https://www.nytimes.com/subscription/games").unwrap(),
            )
            .unwrap();
        let arch_snap = supervisor
            .snapshot()
            .tools
            .into_iter()
            .find(|t| t.descriptor.id == "wordle_archive")
            .unwrap();
        assert_eq!(arch_snap.health, AdapterHealth::AuthRequired);

        // Re-activate unfinished indicator, then swap NYTimes accounts -> clears NYTimes indicator while keeping Google unread count.
        supervisor
            .handle_nytimes_wordle_bridge_message(
                &nyt_acct1.account_id,
                r#"{"kind":"completion","completed":false,"sequence":3}"#,
            )
            .unwrap();
        let (nyt_acct2, swap_actions) = supervisor
            .add_account(NewSessionAccount {
                provider: ProviderId::Nytimes,
                display_name: "NYT Alt".to_string(),
                username: "nyt2@example.com".to_string(),
                profile_id: None,
            })
            .unwrap();
        for nyt_id in ["wordle", "wordle_archive", "connections", "connections_archive"] {
            assert!(swap_actions.iter().any(|a| matches!(
                a,
                WebviewSyncAction::MountOrRemount { tool_id, account_id, .. }
                    if tool_id == nyt_id && account_id == &nyt_acct2.account_id
            )));
        }
        let post_swap = supervisor.notification_worker().flush().unwrap();
        assert_eq!(post_swap.total_unread, 2);
        assert!(!post_swap.any_indicator);
    }

    #[test]
    fn tab_order_preserves_hidden_slots_resets_and_falls_back_on_disable() {
        let dir = std::env::temp_dir().join(format!(
            "philotes-sup-order-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let settings_path = dir.join("settings.json");

        let platform = Arc::new(TestPlatform::default());
        let broker = SessionBroker::open(dir.clone()).unwrap();
        let supervisor = Supervisor::with_components(
            broker,
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            Some(settings_path.clone()),
        )
        .unwrap();

        // Disabling active "chat" falls back to the next enabled tab ("msgs").
        supervisor.set_tool_enabled("chat", false).unwrap();
        assert_eq!(
            supervisor.snapshot().view_mode,
            ShellViewMode::Tool {
                tool_id: "msgs".to_string()
            }
        );
        assert!(supervisor.select_tool("chat").is_err());

        // Reordering visible tabs keeps disabled "chat" in slot 0.
        let visible_reordered = vec![
            "keep".to_string(),
            "msgs".to_string(),
            "tasks".to_string(),
            "calendar".to_string(),
            "wordle".to_string(),
            "wordle_archive".to_string(),
            "connections".to_string(),
            "connections_archive".to_string(),
        ];
        supervisor.set_tab_order(visible_reordered).unwrap();
        let order_after: Vec<String> = supervisor
            .snapshot()
            .tools
            .into_iter()
            .map(|t| t.descriptor.id)
            .collect();
        assert_eq!(order_after[0], "chat");
        assert_eq!(order_after[1], "keep");
        assert_eq!(order_after[2], "msgs");

        // Theme preference overrides system color scheme and persists across restart.
        supervisor.set_theme_preference(ThemePreference::Light).unwrap();
        assert_eq!(supervisor.snapshot().color_scheme, ColorScheme::Light);
        assert_eq!(supervisor.snapshot().theme_preference, ThemePreference::Light);

        let reloaded = Supervisor::with_components(
            SessionBroker::open(dir.clone()).unwrap(),
            Arc::clone(&platform) as Arc<dyn PlatformAdapter>,
            Some(settings_path),
        )
        .unwrap();
        let snap = reloaded.snapshot();
        assert_eq!(snap.color_scheme, ColorScheme::Light);
        assert_eq!(snap.theme_preference, ThemePreference::Light);
        assert_eq!(
            snap.view_mode,
            ShellViewMode::Tool {
                tool_id: "keep".to_string()
            }
        );

        reloaded.reset_tab_order().unwrap();
        let reset_ids: Vec<String> = reloaded
            .snapshot()
            .tools
            .into_iter()
            .map(|t| t.descriptor.id)
            .collect();
        assert_eq!(reset_ids[0], "chat");
        assert_eq!(reset_ids[1], "msgs");
        assert_eq!(reset_ids[2], "keep");

        let _ = fs::remove_dir_all(&dir);
    }
}
