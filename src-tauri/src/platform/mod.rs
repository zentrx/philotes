use crate::notification::{DesktopAlertDispatch, NotificationSink, NotificationState};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use url::Url;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub mod unsupported;
#[cfg(target_os = "windows")]
pub mod windows;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    Dark,
    Light,
    NoPreference,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesktopNotificationRequest {
    pub app_name: String,
    pub tool_id: String,
    pub title: String,
    pub body: Option<String>,
    pub tool_unread: u32,
    pub total_unread: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeferredQaItem {
    pub id: String,
    pub platform: String,
    pub area: String,
    pub test_plan: String,
    pub status: String,
}

/// Platform boundary owning OS desktop notification delivery, taskbar badge presentation,
/// external browser handoff, color-scheme detection, and interim process naming.
pub trait PlatformAdapter: Send + Sync {
    fn platform_name(&self) -> &'static str;
    fn set_process_name(&self, name: &str) -> Result<(), String>;
    fn open_external_url(&self, url: &Url) -> Result<(), String>;
    fn detect_color_scheme(&self) -> ColorScheme;
    fn deliver_desktop_notification(&self, req: &DesktopNotificationRequest) -> Result<(), String>;
    fn update_taskbar_badge(&self, total_unread: u32, indicator_active: bool) -> Result<(), String>;
}

/// NotificationWorker sink that routes authoritative state changes and alerts
/// to the active OS platform adapter. Tool adapters never invoke presentation directly.
pub struct PlatformNotificationSink {
    platform: Arc<dyn PlatformAdapter>,
}

impl PlatformNotificationSink {
    pub fn new(platform: Arc<dyn PlatformAdapter>) -> Self {
        Self { platform }
    }
}

impl NotificationSink for PlatformNotificationSink {
    fn on_state_changed(&self, state: &NotificationState) {
        if let Err(err) = self
            .platform
            .update_taskbar_badge(state.total_unread, state.any_indicator)
        {
            eprintln!("[Philotes Platform] taskbar badge update skipped: {err}");
        }
    }

    fn on_desktop_alert(&self, alert: &DesktopAlertDispatch) {
        let req = DesktopNotificationRequest {
            app_name: "Philotes".to_string(),
            tool_id: alert.source.tool_id.clone(),
            title: alert.title.clone(),
            body: alert.body.clone(),
            tool_unread: alert.tool_unread,
            total_unread: alert.total_unread,
        };
        if let Err(err) = self.platform.deliver_desktop_notification(&req) {
            eprintln!("[Philotes Platform] desktop notification skipped: {err}");
        }
    }
}

pub fn default_platform_adapter() -> Arc<dyn PlatformAdapter> {
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxPlatformAdapter::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsDeferredPlatformAdapter::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Arc::new(unsupported::UnsupportedPlatformAdapter)
    }
}

/// Restricts external-browser launches strictly to http/https URLs.
pub fn validate_external_url(url: &Url) -> Result<(), String> {
    match url.scheme() {
        "http" | "https" => Ok(()),
        other => Err(format!(
            "refused to open non-web external URL scheme: {other}"
        )),
    }
}

/// Explicit deferred Windows QA matrix maintained until a Windows host is available.
/// Never mark these items complete from Linux-only runs.
pub fn windows_deferred_qa_checklist() -> Vec<DeferredQaItem> {
    vec![
        DeferredQaItem {
            id: "win-webview2-session-pool".to_string(),
            platform: "windows".to_string(),
            area: "WebView2 Session Isolation & Swapping".to_string(),
            test_plan: "Verify WebView2 user_data_folder isolation per account profile, persistent Google Chat login across restarts, and clean teardown/reload on Google account swap.".to_string(),
            status: "deferred_no_windows_host".to_string(),
        },
        DeferredQaItem {
            id: "win-toast-taskbar-parity".to_string(),
            platform: "windows".to_string(),
            area: "Windows Toast & Taskbar Badge Parity".to_string(),
            test_plan: "Verify Windows toast delivery and taskbar overlay badge counts match NotificationWorker authoritative total_unread across tab badges and alerts.".to_string(),
            status: "deferred_no_windows_host".to_string(),
        },
        DeferredQaItem {
            id: "win-suspended-ui-notifications".to_string(),
            platform: "windows".to_string(),
            area: "Suspended UI Notification Delivery".to_string(),
            test_plan: "Once UI suspension is enabled, verify NotificationWorker continues receiving Google Chat messages and delivering Windows toasts/taskbar badges while main UI is suspended.".to_string(),
            status: "deferred_no_windows_host".to_string(),
        },
        DeferredQaItem {
            id: "win-links-clipboard-scroll".to_string(),
            platform: "windows".to_string(),
            area: "External Links, Clipboard Image Paste & Chat Rendering".to_string(),
            test_plan: "Verify Google redirect unwrapping opens default Windows browser, clipboard image paste works in Google Chat, double-click tab refresh reloads cleanly, and stream scrolling has no WebView2 artifacts.".to_string(),
            status: "deferred_no_windows_host".to_string(),
        },
        DeferredQaItem {
            id: "win-packaging-process-identity".to_string(),
            platform: "windows".to_string(),
            area: "Windows Packaging & Process Identity".to_string(),
            test_plan: "Build Windows installer (NSIS/MSI), record startup time, RSS footprint, crash recovery, and Task Manager / audio mixer process identification.".to_string(),
            status: "deferred_no_windows_host".to_string(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        notification::{NotificationAlert, NotificationEvent, NotificationSource, NotificationWorker},
        session_broker::ProviderId,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockPlatform {
        badge_updates: Mutex<Vec<(u32, bool)>>,
        alerts: Mutex<Vec<DesktopNotificationRequest>>,
    }

    impl PlatformAdapter for MockPlatform {
        fn platform_name(&self) -> &'static str {
            "mock"
        }

        fn set_process_name(&self, _name: &str) -> Result<(), String> {
            Ok(())
        }

        fn open_external_url(&self, url: &Url) -> Result<(), String> {
            validate_external_url(url)
        }

        fn detect_color_scheme(&self) -> ColorScheme {
            ColorScheme::Dark
        }

        fn deliver_desktop_notification(&self, req: &DesktopNotificationRequest) -> Result<(), String> {
            self.alerts.lock().unwrap().push(req.clone());
            Ok(())
        }

        fn update_taskbar_badge(&self, total_unread: u32, indicator_active: bool) -> Result<(), String> {
            self.badge_updates
                .lock()
                .unwrap()
                .push((total_unread, indicator_active));
            Ok(())
        }
    }

    #[test]
    fn external_url_validation_rejects_non_web_schemes() {
        assert!(validate_external_url(&Url::parse("https://example.com").unwrap()).is_ok());
        assert!(validate_external_url(&Url::parse("http://example.com").unwrap()).is_ok());
        assert!(validate_external_url(&Url::parse("file:///etc/passwd").unwrap()).is_err());
        assert!(validate_external_url(&Url::parse("javascript:alert(1)").unwrap()).is_err());
    }

    #[test]
    fn platform_sink_routes_worker_counts_to_taskbar_and_desktop_notifications() {
        let mock = Arc::new(MockPlatform::default());
        let sink = Arc::new(PlatformNotificationSink::new(
            Arc::clone(&mock) as Arc<dyn PlatformAdapter>
        ));
        let worker = NotificationWorker::start_with_sink(sink);

        let src = NotificationSource::new("chat", ProviderId::Google, "acct-1");
        worker
            .emit(NotificationEvent::unread_count(
                src,
                3,
                1,
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
                    body: Some("3 unread conversations".to_string()),
                    dedupe_key: None,
                }),
            ))
            .unwrap();

        let state = worker.flush().unwrap();
        assert_eq!(state.total_unread, 3);
        assert_eq!(*mock.badge_updates.lock().unwrap(), vec![(3, false)]);

        let alerts = mock.alerts.lock().unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].tool_id, "chat");
        assert_eq!(alerts[0].tool_unread, 3);
        assert_eq!(alerts[0].total_unread, 3);
    }

    #[test]
    fn windows_qa_checklist_remains_explicitly_deferred() {
        let items = windows_deferred_qa_checklist();
        assert!(!items.is_empty());
        assert!(items.iter().all(|item| item.status.contains("deferred")));
    }
}
