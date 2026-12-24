//! Google Tasks vertical tool adapter slice (`tasks`, `google` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `tasks` / `tool-tasks` / `philo-tasks`.
//! - **Provider Pool**: `ProviderId::Google` (`google`).
//! - **URL & Auth**:
//!   - Target URL: `https://tasks.google.com/u/0/`
//!   - Entry URL: `https://accounts.google.com/ServiceLogin?service=mail&continue=https%3A%2F%2Ftasks.google.com%2Fu%2F0%2F`
//!     (with `&Email=<username>` when the active Google Auth Card provides a username).
//!   - User-Agent: modern Chrome Desktop UA to avoid Google OAuth `403 disallowed_useragent`.
//!   - Session storage: isolated per active Google Auth Card via `SessionBroker::profile_webview_data_dir`
//!     (shared across `google` pool tools via Tauri/WRY's `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-tasks` without affecting
//!     other `google` pool tools.
//!   - Zero active Google accounts -> `Unauthenticated` (shell renders Splash View, webview unmounted).
//!   - Switching active Google account -> tears down old webview and remounts for the new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash counter,
//!     and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - `BadgeStyle::None`, `supports_notifications: false` (Google Tasks does not track unread counts
//!     or emit desktop notification alerts; matches legacy `TRACK_UNREAD_COUNT = False` and
//!     `TRACK_SELECTED_TITLE = False`).
//!   - Emits explicit adapter health transitions only via URL structure (`health_from_loaded_url`);
//!     zero localized UI text or fragile title string matching.
//!   - Never invokes OS desktop notifications or taskbar APIs directly; `NotificationWorker` owns routing.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5`; `CSSScrollAnchoring` left at default (`false`);
//!     media stream disabled (`ENABLE_MEDIA_STREAM = false`); external links and Google `/url`
//!     redirects are unwrapped to the default desktop browser. Dark mode on Linux relies on
//!     `LinuxPlatformAdapter::sync_gtk_theme()` setting `gtk-application-prefer-dark-theme` so
//!     WebKitGTK evaluates `@media (prefers-color-scheme: dark)` natively.
//!   - Windows: WebView2 verification is explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::AdapterHealth,
    session_broker::ProviderId,
};
use url::Url;

pub const TOOL_ID: &str = "tasks";
pub const PROCESS_NAME: &str = "philo-tasks";
pub const WEBVIEW_LABEL: &str = "tool-tasks";
pub const DEFAULT_URL: &str = "https://tasks.google.com/u/0/";
pub const SERVICE_LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin";
pub const DISABLE_CSS_SCROLL_ANCHORING: bool = false;
pub const ENABLE_MEDIA_STREAM: bool = false;
pub const MAX_AUTO_CRASH_RELOADS: u32 = 3;

const ALLOWED_INTERNAL_HOSTS: &[&str] = &["tasks.google.com", "accounts.google.com"];

#[cfg(target_os = "windows")]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(not(target_os = "windows"))]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "Google Tasks".to_string(),
        short_name: "Tasks".to_string(),
        process_name: PROCESS_NAME.to_string(),
        webview_label: WEBVIEW_LABEL.to_string(),
        provider: ProviderId::Google,
        badge_style: BadgeStyle::None,
        supports_notifications: false,
    }
}

/// Builds the Google Tasks entry URL using Google's `ServiceLogin` handoff so
/// account switching binds reliably to the active Google Auth Card.
pub fn build_entry_url(username: Option<&str>) -> Url {
    let mut url = Url::parse(SERVICE_LOGIN_URL).expect("valid static Google ServiceLogin URL");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("service", "mail");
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

/// Classifies a top-level navigation or popup URL for Google Tasks.
///
/// Internal hosts (`tasks.google.com`, `accounts.google.com`) stay inside the tool webview;
/// popups, Google `/url` redirects, and external web URLs route out to the default desktop browser.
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
    if host == "tasks.google.com" || host.ends_with(".tasks.google.com") {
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
    fn descriptor_matches_google_tasks_contract() {
        let desc = descriptor();
        assert_eq!(desc.id, "tasks");
        assert_eq!(desc.display_name, "Google Tasks");
        assert_eq!(desc.short_name, "Tasks");
        assert_eq!(desc.process_name, "philo-tasks");
        assert_eq!(desc.webview_label, "tool-tasks");
        assert_eq!(desc.provider, ProviderId::Google);
        assert_eq!(desc.badge_style, BadgeStyle::None);
        assert!(!desc.supports_notifications);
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
        assert!(params.contains(&("service".to_string(), "mail".to_string())));
        assert!(params.contains(&("continue".to_string(), DEFAULT_URL.to_string())));
        assert!(params.contains(&("Email".to_string(), "alice+work@example.com".to_string())));

        let without_email = build_entry_url(None);
        assert!(without_email.query_pairs().all(|(k, _)| k != "Email"));

        let blank_email = build_entry_url(Some("   "));
        assert!(blank_email.query_pairs().all(|(k, _)| k != "Email"));
    }

    #[test]
    fn unwraps_google_redirects_and_routes_external_links_to_browser() {
        let tasks_internal = Url::parse("https://tasks.google.com/u/0/lists/abc").unwrap();
        assert_eq!(
            classify_navigation(&tasks_internal, false),
            NavigationDisposition::AllowInternal
        );

        let tasks_subdomain = Url::parse("https://sub.tasks.google.com/u/0/").unwrap();
        assert_eq!(
            classify_navigation(&tasks_subdomain, false),
            NavigationDisposition::AllowInternal
        );

        let auth_internal = Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap();
        assert_eq!(
            classify_navigation(&auth_internal, false),
            NavigationDisposition::AllowInternal
        );

        let blank = Url::parse("about:blank").unwrap();
        assert_eq!(
            classify_navigation(&blank, false),
            NavigationDisposition::AllowInternal
        );

        let redirect_q =
            Url::parse("https://www.google.com/url?q=https%3A%2F%2Frust-lang.org%2F&sa=D").unwrap();
        assert_eq!(
            classify_navigation(&redirect_q, false),
            NavigationDisposition::OpenExternal(Url::parse("https://rust-lang.org/").unwrap())
        );

        let redirect_url =
            Url::parse("https://google.com/url?url=https%3A%2F%2Fdocs.rs%2Ftauri").unwrap();
        assert_eq!(
            classify_navigation(&redirect_url, false),
            NavigationDisposition::OpenExternal(Url::parse("https://docs.rs/tauri").unwrap())
        );

        let external = Url::parse("https://docs.rs/tauri").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external.clone())
        );

        // New-window popups always open externally, even for internal hosts.
        assert_eq!(
            classify_navigation(&tasks_internal, true),
            NavigationDisposition::OpenExternal(tasks_internal)
        );
        assert_eq!(
            classify_navigation(&redirect_q, true),
            NavigationDisposition::OpenExternal(Url::parse("https://rust-lang.org/").unwrap())
        );

        let unsafe_file = Url::parse("file:///etc/passwd").unwrap();
        assert_eq!(
            classify_navigation(&unsafe_file, false),
            NavigationDisposition::Block
        );

        let unsafe_js = Url::parse("javascript:alert(1)").unwrap();
        assert_eq!(
            classify_navigation(&unsafe_js, false),
            NavigationDisposition::Block
        );
    }

    #[test]
    fn derives_adapter_health_from_url_structure_without_ui_strings() {
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://tasks.google.com/u/0/").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://sub.tasks.google.com/").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/ServiceLogin").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.accounts.google.com/signin").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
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
