//! NYTimes Wordle Archive vertical tool adapter slice (`wordle_archive`, `nytimes` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `wordle_archive` / `tool-wordle-archive` /
//!   `philo-w-arch` (12 bytes; fits within the Linux 15-byte `prctl(PR_SET_NAME)` limit).
//! - **Provider Pool**: `ProviderId::Nytimes` (`nytimes`).
//! - **URL & Auth**:
//!   - Entry / Target URL: `https://www.nytimes.com/games/wordle/archive`.
//!   - Authentication: NYTimes account sign-in (`myaccount.nytimes.com/auth*`, `/login*`) and
//!     optional Google OAuth SSO (`accounts.google.com`); Wordle Archive access also requires an
//!     active NYTimes Games subscription, so subscription/paywall redirects (`/subscription`,
//!     `/subscribe`, `/paywall`) report `AdapterHealth::AuthRequired`.
//!   - User-Agent: modern Chrome Desktop UA to maintain compatibility with Google OAuth and
//!     NYTimes web app checks.
//!   - Non-destructive CSS ad hiding: `AD_BLOCK_CSS` hides NYTimes ad containers without altering
//!     gameplay DOM or relying on fragile text scraping.
//!   - Session storage: isolated per active NYTimes Auth Card via
//!     `SessionBroker::profile_webview_data_dir` (shared across `nytimes` pool tools via
//!     Tauri/WRY's `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-wordle-archive` and clears
//!     adapter state without affecting sibling `nytimes` pool tools.
//!   - Zero active NYTimes accounts -> `Unauthenticated` (shell renders Splash View, webview
//!     unmounted).
//!   - Switching active NYTimes account -> tears down old webview, clears old source state,
//!     remounts for new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash
//!     counter, and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling
//!     adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles
//!     settle.
//! - **Notification Capabilities**:
//!   - `badge_style: BadgeStyle::None`, `supports_notifications: false`.
//!   - Archive browsing has no daily completion badge, no unread counting, no speculative DOM
//!     scraping, and zero localized UI string or fragile title string matching.
//!   - Lifecycle and health state transitions flow only through the approved `NotificationEvent`
//!     contract (`AdapterState`, `Cleared`); never invokes OS desktop notifications or taskbar
//!     APIs directly.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK; `CSSScrollAnchoring` left at default (`false`); media stream
//!     disabled (`false`); `PROCESS_NAME` stays `<= 15` bytes for `prctl(PR_SET_NAME)`; external
//!     links and popups route to the default desktop browser.
//!   - Windows: WebView2 verification explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationSource},
    session_broker::ProviderId,
};
use url::Url;

pub const TOOL_ID: &str = "wordle_archive";
pub const PROCESS_NAME: &str = "philo-w-arch";
pub const WEBVIEW_LABEL: &str = "tool-wordle-archive";
pub const DEFAULT_URL: &str = "https://www.nytimes.com/games/wordle/archive";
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

/// Non-destructive NYTimes ad-element hiding stylesheet carried over from `NYTIMES_AD_BLOCK_CSS`.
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
        display_name: "Wordle Archive".to_string(),
        short_name: "W. Archive".to_string(),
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

/// Builds the NYTimes Wordle Archive entry URL.
pub fn build_entry_url() -> Url {
    Url::parse(DEFAULT_URL).expect("valid static NYTimes Wordle Archive URL")
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Classifies a top-level navigation or popup URL for NYTimes Wordle Archive.
///
/// Internal hosts (`nytimes.com`, `accounts.google.com`, and their subdomains) stay inside the
/// tool webview; external hosts and new-window popups route out to the default desktop browser.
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

    if host_matches(&host, "myaccount.nytimes.com")
        && (path.starts_with("/auth") || path.starts_with("/login"))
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
    fn descriptor_matches_wordle_archive_contract() {
        let desc = descriptor();
        assert_eq!(desc.id, TOOL_ID);
        assert_eq!(desc.id, "wordle_archive");
        assert_eq!(desc.display_name, "Wordle Archive");
        assert_eq!(desc.short_name, "W. Archive");
        assert_eq!(desc.process_name, PROCESS_NAME);
        assert_eq!(desc.process_name, "philo-w-arch");
        assert!(
            PROCESS_NAME.len() <= 15,
            "Linux prctl(PR_SET_NAME) requires <= 15 bytes"
        );
        assert_eq!(desc.webview_label, WEBVIEW_LABEL);
        assert_eq!(desc.webview_label, "tool-wordle-archive");
        assert_eq!(desc.provider, ProviderId::Nytimes);
        assert_eq!(desc.badge_style, BadgeStyle::None);
        assert!(!desc.supports_notifications);
        assert!(!DISABLE_CSS_SCROLL_ANCHORING);
        assert!(!ENABLE_MEDIA_STREAM);
        assert_eq!(MAX_AUTO_CRASH_RELOADS, 3);
        assert!(CHROME_DESKTOP_USER_AGENT.contains("Chrome/"));
        assert!(AD_BLOCK_CSS.contains("display: none !important;"));
        assert!(AD_BLOCK_CSS.contains("#portal-editorial-ad"));

        let src = notification_source("nytimes_1");
        assert_eq!(src.tool_id, "wordle_archive");
        assert_eq!(src.provider, ProviderId::Nytimes);
        assert_eq!(src.account_id, "nytimes_1");
    }

    #[test]
    fn builds_wordle_archive_entry_url() {
        let url = build_entry_url();
        assert_eq!(url.as_str(), DEFAULT_URL);
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("www.nytimes.com"));
        assert_eq!(url.path(), "/games/wordle/archive");
    }

    #[test]
    fn classifies_internal_external_popup_and_blocked_navigations() {
        let archive_url = Url::parse("https://www.nytimes.com/games/wordle/archive").unwrap();
        assert_eq!(
            classify_navigation(&archive_url, false),
            NavigationDisposition::AllowInternal
        );

        let root_nytimes =
            Url::parse("https://nytimes.com/games/wordle/archive/2021-06-19").unwrap();
        assert_eq!(
            classify_navigation(&root_nytimes, false),
            NavigationDisposition::AllowInternal
        );

        let myaccount = Url::parse("https://myaccount.nytimes.com/auth/login").unwrap();
        assert_eq!(
            classify_navigation(&myaccount, false),
            NavigationDisposition::AllowInternal
        );

        let google_oauth = Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap();
        assert_eq!(
            classify_navigation(&google_oauth, false),
            NavigationDisposition::AllowInternal
        );

        let google_oauth_sub = Url::parse("https://sub.accounts.google.com/signin").unwrap();
        assert_eq!(
            classify_navigation(&google_oauth_sub, false),
            NavigationDisposition::AllowInternal
        );

        let about_blank = Url::parse("about:blank").unwrap();
        assert_eq!(
            classify_navigation(&about_blank, false),
            NavigationDisposition::AllowInternal
        );

        // New-window popups always open externally, even for internal hosts.
        assert_eq!(
            classify_navigation(&archive_url, true),
            NavigationDisposition::OpenExternal(archive_url)
        );
        assert_eq!(
            classify_navigation(&google_oauth, true),
            NavigationDisposition::OpenExternal(google_oauth)
        );

        // External and spoofed hosts open in the desktop browser.
        let external = Url::parse("https://example.com/article").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external)
        );

        let spoof_prefix = Url::parse("https://evilnytimes.com/games/wordle/archive").unwrap();
        assert_eq!(
            classify_navigation(&spoof_prefix, false),
            NavigationDisposition::OpenExternal(spoof_prefix)
        );

        let spoof_suffix = Url::parse("https://nytimes.com.evil.com/games/wordle/archive").unwrap();
        assert_eq!(
            classify_navigation(&spoof_suffix, false),
            NavigationDisposition::OpenExternal(spoof_suffix)
        );

        // Non-http(s) schemes (except about:blank) are blocked.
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

        let mailto_scheme = Url::parse("mailto:help@nytimes.com").unwrap();
        assert_eq!(
            classify_navigation(&mailto_scheme, false),
            NavigationDisposition::Block
        );
    }

    #[test]
    fn derives_adapter_health_from_url_structure_without_ui_strings() {
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/wordle/archive").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://nytimes.com/games/wordle/archive/2022-01-15").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/seg/account").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );

        // Google OAuth and NYTimes auth/login routes require authentication.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://sub.accounts.google.com/signin").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/auth/enter-email").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://myaccount.nytimes.com/login").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/Auth/Login").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );

        // Subscription and paywall paths on nytimes.com (+ subdomains) report AuthRequired.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/subscription/games").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://nytimes.com/games/subscribe").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/wordle/paywall").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/seg/subscription").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );

        // External, spoofed, and non-http(s) URLs return None.
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://example.com/").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://evilnytimes.com/games/wordle/archive").unwrap()
            ),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("about:blank").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("ftp://www.nytimes.com/games/wordle/archive").unwrap()
            ),
            None
        );
    }
}
