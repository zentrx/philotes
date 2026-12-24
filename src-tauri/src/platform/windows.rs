use super::{validate_external_url, ColorScheme, DesktopNotificationRequest, PlatformAdapter};
use url::Url;

/// Placeholder Windows platform adapter.
///
/// Windows deployment is required eventually, but Windows runtime implementation
/// and QA are explicitly deferred until a Windows machine is available.
#[derive(Debug, Default)]
pub struct WindowsDeferredPlatformAdapter;

impl WindowsDeferredPlatformAdapter {
    pub fn new() -> Self {
        Self
    }
}

impl PlatformAdapter for WindowsDeferredPlatformAdapter {
    fn platform_name(&self) -> &'static str {
        "windows-deferred"
    }

    fn set_process_name(&self, _name: &str) -> Result<(), String> {
        Err("Windows process naming is deferred until a Windows host is available".to_string())
    }

    fn open_external_url(&self, url: &Url) -> Result<(), String> {
        validate_external_url(url)?;
        Err("Windows external browser handoff is deferred until a Windows host is available".to_string())
    }

    fn detect_color_scheme(&self) -> ColorScheme {
        ColorScheme::Dark
    }

    fn deliver_desktop_notification(&self, _req: &DesktopNotificationRequest) -> Result<(), String> {
        Err("Windows toast notification delivery is deferred until a Windows host is available".to_string())
    }

    fn update_taskbar_badge(&self, _total_unread: u32, _indicator_active: bool) -> Result<(), String> {
        Err("Windows taskbar badge presentation is deferred until a Windows host is available".to_string())
    }
}
