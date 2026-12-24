//! NYTimes Connections vertical tool adapter slice (`connections`, `nytimes` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `connections` / `tool-connections` /
//!   `philo-connect` (13 bytes, within Linux's 15-byte `prctl(PR_SET_NAME)` limit).
//! - **Provider Pool**: `ProviderId::Nytimes` (`nytimes`).
//! - **URL & Auth**:
//!   - Target / Entry URL: `https://www.nytimes.com/games/connections`
//!   - Authentication: NYTimes direct account login (`myaccount.nytimes.com`) and optional
//!     Sign in with Google (`accounts.google.com`).
//!   - User-Agent: modern Chrome Desktop UA (`CHROME_DESKTOP_USER_AGENT`) to support Google OAuth
//!     handoffs and prevent `403 disallowed_useragent` or unsupported-browser rejections.
//!   - Session storage: isolated per active NYTimes Auth Card via
//!     `SessionBroker::profile_webview_data_dir` (shared across `nytimes` pool tools via Tauri/WRY's
//!     `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-connections` and clears adapter
//!     state without affecting sibling `nytimes` pool tools.
//!   - Zero active NYTimes accounts -> `Unauthenticated` (shell renders Splash View, webview
//!     unmounted).
//!   - Switching active NYTimes account -> tears down old webview, clears old source state, and
//!     remounts for the new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash
//!     counter, and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling
//!     adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - `badge_style: BadgeStyle::None`, `supports_notifications: false`.
//!   - Daily completion dot detection is explicitly deferred rather than speculated until the live
//!     `games-state-connections` `localStorage` schema is empirically verified against a real
//!     NYTimes session, per `.agents/AGENTS.md` §7.1 (No Speculative API Response Fallbacks).
//!   - Zero localized UI string or fragile title string matching (`.agents/AGENTS.md` §7.2);
//!     adapter health transitions are derived strictly from URL structure via
//!     `health_from_loaded_url`.
//!   - Lifecycle and health state transitions flow only through the approved `NotificationEvent`
//!     contract (`AdapterState`, `Cleared`); never invokes OS desktop notifications or taskbar APIs
//!     directly.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5`; `CSSScrollAnchoring` left at default (`false`); media
//!     stream disabled (`false`); non-destructive `AD_BLOCK_CSS` hides ad containers without
//!     altering game DOM; external links and popups route to the default desktop browser.
//!   - Windows: WebView2 verification is explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationSource},
    session_broker::ProviderId,
};
use url::Url;

pub const TOOL_ID: &str = "connections";
pub const PROCESS_NAME: &str = "philo-connect";
pub const WEBVIEW_LABEL: &str = "tool-connections";
pub const DEFAULT_URL: &str = "https://www.nytimes.com/games/connections";
pub const DISABLE_CSS_SCROLL_ANCHORING: bool = false;
pub const ENABLE_MEDIA_STREAM: bool = false;
pub const MAX_AUTO_CRASH_RELOADS: u32 = 3;
pub const AD_BLOCK_ALLOW_LIST: &[&str] = &["https://www.nytimes.com/games/*"];

const ALLOWED_INTERNAL_HOSTS: &[&str] = &[
    "nytimes.com",
    "accounts.google.com",
    "appleid.apple.com",
    "captcha-delivery.com",
];

#[cfg(target_os = "windows")]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(not(target_os = "windows"))]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Non-destructive ad-hiding stylesheet matching legacy `NYTIMES_AD_BLOCK_CSS`.
pub const AD_BLOCK_CSS: &str = r#"
/* NYTimes Games & Editorial Ad Block & Element Hiding */
[id^="ad-"], [id*="-ad-"], [id*="dfp-ad"], [class*="ad-slot"], [class*="Ad-module"],
[class*="ad-container"], [class*="AdContainer"], iframe[src*="doubleclick"],
iframe[src*="googlesyndication"], div[id^="google_ads"], div[class*="ad-wrapper"],
#bottom-ad, #top-ad, .place-ad, #dfp-ad-top, #dfp-ad-bottom, #portal-editorial-ad,
.ad-unit, [data-testid^="ad-"], [data-testid*="-ad-"] {
    display: none !important;
    visibility: hidden !important;
    height: 0px !important;
    max-height: 0px !important;
    min-height: 0px !important;
    margin: 0px !important;
    padding: 0px !important;
    overflow: hidden !important;
    pointer-events: none !important;
    opacity: 0 !important;
}
"#;

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "NYT Connections".to_string(),
        short_name: "Connections".to_string(),
        process_name: PROCESS_NAME.to_string(),
        webview_label: WEBVIEW_LABEL.to_string(),
        provider: ProviderId::Nytimes,
        badge_style: BadgeStyle::None,
        supports_notifications: false,
    }
}

pub fn notification_source(account_id: impl Into<String>) -> NotificationSource {
    NotificationSource::new(TOOL_ID, ProviderId::Nytimes, account_id)
}

/// Builds the NYTimes Connections entry URL.
pub fn build_entry_url() -> Url {
    Url::parse(DEFAULT_URL).expect("valid static NYTimes Connections URL")
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Classifies a top-level navigation or popup URL for NYTimes Connections.
///
/// Internal hosts (`nytimes.com`, `accounts.google.com`, and their subdomains) stay inside the
/// tool webview; popups and external hosts open in the default desktop browser; non-http(s)
/// schemes other than `about:blank` are blocked.
pub fn classify_navigation(url: &Url, is_new_window: bool) -> NavigationDisposition {
    if url.as_str() == "about:blank" {
        return NavigationDisposition::AllowInternal;
    }

    if !matches!(url.scheme(), "http" | "https") {
        return NavigationDisposition::Block;
    }

    if is_new_window {
        return NavigationDisposition::OpenExternal(url.clone());
    }

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let is_internal = ALLOWED_INTERNAL_HOSTS
        .iter()
        .any(|allowed| host_matches(&host, allowed));

    if is_internal {
        NavigationDisposition::AllowInternal
    } else {
        NavigationDisposition::OpenExternal(url.clone())
    }
}

/// Determines explicit adapter health from loaded URL structure only (never from UI strings).
pub fn health_from_loaded_url(url: &Url) -> Option<AdapterHealth> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }

    let host = url.host_str()?.to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();

    if host_matches(&host, "accounts.google.com") {
        return Some(AdapterHealth::AuthRequired);
    }

    if host == "myaccount.nytimes.com" && (path.starts_with("/auth") || path.starts_with("/login"))
    {
        return Some(AdapterHealth::AuthRequired);
    }

    if host_matches(&host, "nytimes.com") {
        if path.contains("/subscription")
            || path.contains("/subscribe")
            || path.contains("/paywall")
        {
            return Some(AdapterHealth::AuthRequired);
        }
        return Some(AdapterHealth::Ready);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_matches_nytimes_connections_contract() {
        let desc = descriptor();
        assert_eq!(desc.id, TOOL_ID);
        assert_eq!(desc.id, "connections");
        assert_eq!(desc.display_name, "NYT Connections");
        assert_eq!(desc.short_name, "Connections");
        assert_eq!(desc.process_name, PROCESS_NAME);
        assert_eq!(desc.process_name, "philo-connect");
        assert!(PROCESS_NAME.len() <= 15);
        assert_eq!(desc.webview_label, WEBVIEW_LABEL);
        assert_eq!(desc.webview_label, "tool-connections");
        assert_eq!(desc.provider, ProviderId::Nytimes);
        assert_eq!(desc.badge_style, BadgeStyle::None);
        assert!(!desc.supports_notifications);
        assert!(!DISABLE_CSS_SCROLL_ANCHORING);
        assert!(!ENABLE_MEDIA_STREAM);
        assert_eq!(MAX_AUTO_CRASH_RELOADS, 3);
        assert!(CHROME_DESKTOP_USER_AGENT.contains("Chrome/"));
        assert!(AD_BLOCK_CSS.contains("#portal-editorial-ad"));
        assert!(AD_BLOCK_CSS.contains("display: none !important;"));

        let src = notification_source("nytimes_1");
        assert_eq!(src.tool_id, "connections");
        assert_eq!(src.provider, ProviderId::Nytimes);
        assert_eq!(src.account_id, "nytimes_1");
    }

    #[test]
    fn builds_direct_connections_entry_url() {
        let entry = build_entry_url();
        assert_eq!(entry.as_str(), DEFAULT_URL);
        assert_eq!(entry.scheme(), "https");
        assert_eq!(entry.host_str(), Some("www.nytimes.com"));
        assert_eq!(entry.path(), "/games/connections");
    }

    #[test]
    fn classifies_internal_auth_external_popup_and_blocked_navigations() {
        let about_blank = Url::parse("about:blank").unwrap();
        assert_eq!(
            classify_navigation(&about_blank, false),
            NavigationDisposition::AllowInternal
        );

        let connections_page = Url::parse("https://www.nytimes.com/games/connections").unwrap();
        assert_eq!(
            classify_navigation(&connections_page, false),
            NavigationDisposition::AllowInternal
        );

        let bare_nyt = Url::parse("https://nytimes.com/games/connections").unwrap();
        assert_eq!(
            classify_navigation(&bare_nyt, false),
            NavigationDisposition::AllowInternal
        );

        let nyt_login = Url::parse("https://myaccount.nytimes.com/auth/enter-email").unwrap();
        assert_eq!(
            classify_navigation(&nyt_login, false),
            NavigationDisposition::AllowInternal
        );

        let google_oauth =
            Url::parse("https://accounts.google.com/o/oauth2/v2/auth?client_id=nyt").unwrap();
        assert_eq!(
            classify_navigation(&google_oauth, false),
            NavigationDisposition::AllowInternal
        );

        let google_sub = Url::parse("https://sub.accounts.google.com/v3/signin").unwrap();
        assert_eq!(
            classify_navigation(&google_sub, false),
            NavigationDisposition::AllowInternal
        );

        // Popups always open externally, even for internal hosts.
        assert_eq!(
            classify_navigation(&connections_page, true),
            NavigationDisposition::OpenExternal(connections_page.clone())
        );
        assert_eq!(
            classify_navigation(&google_oauth, true),
            NavigationDisposition::OpenExternal(google_oauth)
        );

        // External and suffix-spoofed hosts route to the default browser.
        let external = Url::parse("https://example.com/share").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external)
        );

        let spoofed_nyt = Url::parse("https://evilnytimes.com/games/connections").unwrap();
        assert_eq!(
            classify_navigation(&spoofed_nyt, false),
            NavigationDisposition::OpenExternal(spoofed_nyt)
        );

        let spoofed_google = Url::parse("https://notaccounts.google.com/signin").unwrap();
        assert_eq!(
            classify_navigation(&spoofed_google, false),
            NavigationDisposition::OpenExternal(spoofed_google)
        );

        // Non-http(s) schemes are blocked.
        for blocked in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:help@nytimes.com",
            "data:text/html,<h1>hi</h1>",
        ] {
            let url = Url::parse(blocked).unwrap();
            assert_eq!(
                classify_navigation(&url, false),
                NavigationDisposition::Block
            );
            assert_eq!(
                classify_navigation(&url, true),
                NavigationDisposition::Block
            );
        }
    }

    #[test]
    fn derives_adapter_health_from_url_structure_without_ui_strings() {
        // Ready states on NYTimes hosts.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/connections").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://nytimes.com/games/connections").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://myaccount.nytimes.com/account").unwrap()),
            Some(AdapterHealth::Ready)
        );

        // Google OAuth sign-in states.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://sub.accounts.google.com/signin").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );

        // NYTimes login paths on myaccount.nytimes.com.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/auth/enter-email").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://MYACCOUNT.NYTIMES.COM/Login?redirect_uri=games").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );

        // NYTimes subscription / paywall paths.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/subscription/games").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/subscribe?campaignId=1").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://nytimes.com/games/connections/paywall").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );

        // Unknown, spoofed, and non-http(s) URLs yield None.
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://example.com/").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://evilnytimes.com/games/connections").unwrap()
            ),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("about:blank").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("file:///games/connections").unwrap()),
            None
        );
    }
}
