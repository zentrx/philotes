use super::{validate_external_url, ColorScheme, DesktopNotificationRequest, PlatformAdapter};
use url::Url;

#[derive(Debug, Default)]
pub struct UnsupportedPlatformAdapter;

impl PlatformAdapter for UnsupportedPlatformAdapter {
    fn platform_name(&self) -> &'static str {
        "unsupported"
    }

    fn set_process_name(&self, _name: &str) -> Result<(), String> {
        Ok(())
    }

    fn open_external_url(&self, url: &Url) -> Result<(), String> {
        validate_external_url(url)?;
        Err("external URL launch is not implemented for this platform".to_string())
    }

    fn detect_color_scheme(&self) -> ColorScheme {
        ColorScheme::Dark
    }

    fn deliver_desktop_notification(&self, _req: &DesktopNotificationRequest) -> Result<(), String> {
        Err("desktop notifications are not implemented for this platform".to_string())
    }

    fn update_taskbar_badge(&self, _total_unread: u32, _indicator_active: bool) -> Result<(), String> {
        Ok(())
    }
}
