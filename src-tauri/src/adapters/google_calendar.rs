//! Google Calendar vertical tool adapter slice (`calendar`, `google` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `calendar` / `tool-calendar` / `philo-calendar`.
//! - **Provider Pool**: `ProviderId::Google` (`google`).
//! - **URL & Auth**:
//!   - Target URL: `https://calendar.google.com/calendar/u/0/r`
//!   - Entry URL: `https://accounts.google.com/ServiceLogin?service=cl&continue=https%3A%2F%2Fcalendar.google.com%2Fcalendar%2Fu%2F0%2Fr`
//!     (with `&Email=<username>` when the active Google Auth Card provides a non-empty username).
//!   - User-Agent: modern Chrome Desktop UA to avoid Google OAuth `403 disallowed_useragent`.
//!   - Session storage: isolated per active Google Auth Card via `SessionBroker::profile_webview_data_dir`
//!     (shared across `google` pool tools via Tauri/WRY's `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-calendar` and clears adapter state
//!     without affecting sibling `google` pool tools.
//!   - Zero active Google accounts -> `Unauthenticated` (shell renders Splash View, webview unmounted).
//!   - Switching active Google account -> tears down old webview, clears old source state, remounts for new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash counter,
//!     and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - `badge_style: BadgeStyle::None`, `supports_notifications: false`.
//!   - No unread badge counting, no speculative DOM scraping, and zero localized UI string or
//!     fragile title string matching.
//!   - Lifecycle and health state transitions flow only through the approved `NotificationEvent`
//!     contract (`AdapterState`, `Cleared`); never invokes OS desktop notifications or taskbar APIs directly.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5`; `CSSScrollAnchoring` left at default (`false`); media stream
//!     disabled (`false`); external links (e.g., Google Meet `meet.google.com`, Zoom, attachments),
//!     Google `/url` redirects, and popups are unwrapped and routed to the default desktop browser.
//!   - Windows: WebView2 verification explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationSource},
    session_broker::ProviderId,
};
use url::Url;

pub const TOOL_ID: &str = "calendar";
pub const PROCESS_NAME: &str = "philo-calendar";
pub const WEBVIEW_LABEL: &str = "tool-calendar";
pub const DEFAULT_URL: &str = "https://calendar.google.com/calendar/u/0/r";
pub const SERVICE_LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin";
pub const DISABLE_CSS_SCROLL_ANCHORING: bool = false;
pub const ENABLE_MEDIA_STREAM: bool = false;
pub const MAX_AUTO_CRASH_RELOADS: u32 = 3;

const ALLOWED_INTERNAL_HOSTS: &[&str] = &["calendar.google.com", "accounts.google.com"];

#[cfg(target_os = "windows")]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(not(target_os = "windows"))]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "Google Calendar".to_string(),
        short_name: "Calendar".to_string(),
        process_name: PROCESS_NAME.to_string(),
        webview_label: WEBVIEW_LABEL.to_string(),
        provider: ProviderId::Google,
        badge_style: BadgeStyle::None,
        supports_notifications: false,
    }
}

pub fn notification_source(account_id: impl Into<String>) -> NotificationSource {
    NotificationSource::new(TOOL_ID, ProviderId::Google, account_id)
}

/// Builds the Google Calendar entry URL using Google's `ServiceLogin` handoff (`service=cl`)
/// so account switching binds reliably to the active Google Auth Card.
pub fn build_entry_url(username: Option<&str>) -> Url {
    let mut url = Url::parse(SERVICE_LOGIN_URL).expect("valid static Google ServiceLogin URL");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("service", "cl");
        pairs.append_pair("continue", DEFAULT_URL);
        if let Some(email) = username.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("Email", email);
        }
    }
    url
}

/// Unwraps Google outbound redirect wrappers (`https://www.google.com/url?q=...` or `url=...`).
pub fn unwrap_google_redirect(url: &Url) -> Url {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if matches!(host.as_str(), "google.com" | "www.google.com") && url.path() == "/url" {
        for (key, value) in url.query_pairs() {
            if key == "q" || key == "url" {
                if let Ok(target) = Url::parse(&value) {
                    if matches!(target.scheme(), "http" | "https") {
                        return target;
                    }
                }
            }
        }
    }
    url.clone()
}

/// Classifies a top-level navigation or popup URL for Google Calendar.
///
/// Internal hosts (`calendar.google.com`, `accounts.google.com`) stay inside the tool webview;
/// external links (e.g. Google Meet, Zoom, attachments), Google `/url` redirects, and popups
/// route out to the default desktop browser.
pub fn classify_navigation(url: &Url, is_new_window: bool) -> NavigationDisposition {
    if url.as_str() == "about:blank" {
        return NavigationDisposition::AllowInternal;
    }

    if !matches!(url.scheme(), "http" | "https") {
        return NavigationDisposition::Block;
    }

    let unwrapped = unwrap_google_redirect(url);
    if is_new_window {
        return NavigationDisposition::OpenExternal(unwrapped);
    }

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if matches!(host.as_str(), "google.com" | "www.google.com") && url.path() == "/url" {
        return NavigationDisposition::OpenExternal(unwrapped);
    }

    let is_internal = ALLOWED_INTERNAL_HOSTS
        .iter()
        .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")));

    if is_internal {
        NavigationDisposition::AllowInternal
    } else {
        NavigationDisposition::OpenExternal(unwrapped)
    }
}

/// Determines explicit adapter health from loaded URL structure only (never from UI strings).
pub fn health_from_loaded_url(url: &Url) -> Option<AdapterHealth> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host == "calendar.google.com" || host.ends_with(".calendar.google.com") {
        Some(AdapterHealth::Ready)
    } else if host == "accounts.google.com" || host.ends_with(".accounts.google.com") {
        Some(AdapterHealth::AuthRequired)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_matches_google_calendar_contract() {
        let desc = descriptor();
        assert_eq!(desc.id, TOOL_ID);
        assert_eq!(desc.id, "calendar");
        assert_eq!(desc.display_name, "Google Calendar");
        assert_eq!(desc.short_name, "Calendar");
        assert_eq!(desc.process_name, PROCESS_NAME);
        assert_eq!(desc.process_name, "philo-calendar");
        assert_eq!(desc.webview_label, WEBVIEW_LABEL);
        assert_eq!(desc.webview_label, "tool-calendar");
        assert_eq!(desc.provider, ProviderId::Google);
        assert_eq!(desc.badge_style, BadgeStyle::None);
        assert!(!desc.supports_notifications);
        assert!(!DISABLE_CSS_SCROLL_ANCHORING);
        assert!(!ENABLE_MEDIA_STREAM);
        assert_eq!(MAX_AUTO_CRASH_RELOADS, 3);

        let src = notification_source("google_1");
        assert_eq!(src.tool_id, "calendar");
        assert_eq!(src.provider, ProviderId::Google);
        assert_eq!(src.account_id, "google_1");
    }

    #[test]
    fn builds_service_login_entry_url_with_optional_email() {
        let with_email = build_entry_url(Some("  alice+work@example.com  "));
        assert_eq!(with_email.host_str(), Some("accounts.google.com"));
        assert_eq!(with_email.path(), "/ServiceLogin");
        let params: Vec<(String, String)> = with_email
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(params.contains(&("service".to_string(), "cl".to_string())));
        assert!(params.contains(&("continue".to_string(), DEFAULT_URL.to_string())));
        assert!(params.contains(&("Email".to_string(), "alice+work@example.com".to_string())));

        let without_email = build_entry_url(None);
        let without_params: Vec<(String, String)> = without_email
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(without_params.contains(&("service".to_string(), "cl".to_string())));
        assert!(without_params.contains(&("continue".to_string(), DEFAULT_URL.to_string())));
        assert!(without_params.iter().all(|(k, _)| k != "Email"));

        let blank_email = build_entry_url(Some("   "));
        assert!(blank_email.query_pairs().all(|(k, _)| k != "Email"));
    }

    #[test]
    fn unwraps_google_redirects_and_routes_external_links_to_browser() {
        let calendar_internal =
            Url::parse("https://calendar.google.com/calendar/u/0/r/week").unwrap();
        assert_eq!(
            classify_navigation(&calendar_internal, false),
            NavigationDisposition::AllowInternal
        );

        let auth_internal = Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap();
        assert_eq!(
            classify_navigation(&auth_internal, false),
            NavigationDisposition::AllowInternal
        );

        let about_blank = Url::parse("about:blank").unwrap();
        assert_eq!(
            classify_navigation(&about_blank, false),
            NavigationDisposition::AllowInternal
        );

        let redirect_q = Url::parse(
            "https://www.google.com/url?q=https%3A%2F%2Fmeet.google.com%2Fabc-defg-hij&sa=D",
        )
        .unwrap();
        assert_eq!(
            classify_navigation(&redirect_q, false),
            NavigationDisposition::OpenExternal(
                Url::parse("https://meet.google.com/abc-defg-hij").unwrap()
            )
        );

        let redirect_url =
            Url::parse("https://google.com/url?url=https%3A%2F%2Fzoom.us%2Fj%2F123456789").unwrap();
        assert_eq!(
            classify_navigation(&redirect_url, false),
            NavigationDisposition::OpenExternal(Url::parse("https://zoom.us/j/123456789").unwrap())
        );

        let meet_link = Url::parse("https://meet.google.com/abc-defg-hij").unwrap();
        assert_eq!(
            classify_navigation(&meet_link, false),
            NavigationDisposition::OpenExternal(meet_link)
        );

        let zoom_link = Url::parse("https://us02web.zoom.us/j/987654321").unwrap();
        assert_eq!(
            classify_navigation(&zoom_link, false),
            NavigationDisposition::OpenExternal(zoom_link)
        );

        let attachment_link = Url::parse("https://drive.google.com/file/d/abc123/view").unwrap();
        assert_eq!(
            classify_navigation(&attachment_link, false),
            NavigationDisposition::OpenExternal(attachment_link)
        );

        // New-window popups always open externally, even for calendar links or wrapped redirects.
        assert_eq!(
            classify_navigation(&calendar_internal, true),
            NavigationDisposition::OpenExternal(calendar_internal)
        );
        assert_eq!(
            classify_navigation(&redirect_q, true),
            NavigationDisposition::OpenExternal(
                Url::parse("https://meet.google.com/abc-defg-hij").unwrap()
            )
        );

        let file_scheme = Url::parse("file:///etc/passwd").unwrap();
        assert_eq!(
            classify_navigation(&file_scheme, false),
            NavigationDisposition::Block
        );

        let js_scheme = Url::parse("javascript:alert(1)").unwrap();
        assert_eq!(
            classify_navigation(&js_scheme, false),
            NavigationDisposition::Block
        );
    }

    #[test]
    fn derives_adapter_health_from_url_structure_without_ui_strings() {
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://calendar.google.com/calendar/u/0/r").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://sub.calendar.google.com/").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/ServiceLogin").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://sub.accounts.google.com/signin").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://meet.google.com/abc-defg-hij").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://example.com/").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("about:blank").unwrap()),
            None
        );
    }
}
