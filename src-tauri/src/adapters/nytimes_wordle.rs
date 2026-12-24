//! NYTimes Wordle vertical tool adapter slice (`wordle`, `nytimes` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `wordle` / `tool-wordle` / `philo-wordle`.
//! - **Provider Pool**: `ProviderId::Nytimes` (`nytimes`).
//! - **URL & Auth**:
//!   - Target & Entry URL: `https://www.nytimes.com/games/wordle/index.html`
//!   - Supports NYTimes account login (`myaccount.nytimes.com/auth`, `/login`) and Google SSO
//!     (`accounts.google.com`) inside the tool webview; subscription/paywall paths
//!     (`/subscription`, `/subscribe`, `/paywall`) surface explicit `AdapterHealth::AuthRequired`.
//!   - User-Agent: modern Chrome Desktop UA (`CHROME_DESKTOP_USER_AGENT`).
//!   - Session storage: isolated per active NYTimes Auth Card via `SessionBroker::profile_webview_data_dir`
//!     (shared across `nytimes` pool tools via Tauri/WRY's `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-wordle` and clears `wordle`
//!     indicator state without affecting sibling `nytimes` pool tools.
//!   - Zero active NYTimes accounts -> `Unauthenticated` (shell renders Splash View, webview unmounted).
//!   - Switching active NYTimes account -> tears down old webview, clears old source indicator state,
//!     and remounts for the new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash counter,
//!     and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - `badge_style: BadgeStyle::Dot`, `supports_notifications: true`.
//!   - Emits canonical `NotificationEvent`s only (`Indicator`, `AdapterState`, `Cleared`).
//!   - Uses only the empirically verified `games-state-wordle` `localStorage` schema (`val.states[]`,
//!     `st.printDate === YYYY-MM-DD` local date, `status === 'WIN' || status === 'FAIL'` or
//!     `currentRowIndex >= 6`) — zero localized UI text or fragile title string matching.
//!   - Indicator dot is active (`true`) while today's Wordle puzzle is incomplete and cleared (`false`)
//!     once finished.
//!   - Never invokes OS desktop notifications or taskbar APIs directly; `NotificationWorker` owns
//!     aggregation and routing.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5`; `CSSScrollAnchoring` left at default (`false`); media stream
//!     disabled (`false`); non-destructive `AD_BLOCK_CSS` user stylesheet injected; external links and
//!     popups routed to the default desktop browser.
//!   - Windows: WebView2 verification explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationEvent, NotificationSource},
    session_broker::ProviderId,
};
use serde::{Deserialize, Serialize};
use url::Url;

pub const TOOL_ID: &str = "wordle";
pub const PROCESS_NAME: &str = "philo-wordle";
pub const WEBVIEW_LABEL: &str = "tool-wordle";
pub const SCRIPT_MESSAGE_CHANNEL: &str = "philotes_wordle";
pub const DEFAULT_URL: &str = "https://www.nytimes.com/games/wordle/index.html";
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

/// Non-destructive ad-hiding user stylesheet for NYTimes Games pages.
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

/// Structured `localStorage` completion observer injected into NYTimes Wordle.
///
/// Inspects only the empirically verified `games-state-wordle` `localStorage` schema
/// (`val.states[]`, `st.printDate === YYYY-MM-DD` local date, `status === 'WIN' || status === 'FAIL'`
/// or `currentRowIndex >= 6`) without parsing localized UI labels or title text, and posts typed JSON
/// over the dedicated `philotes_wordle` WebKit script message channel.
pub const WORDLE_OBSERVER_JS: &str = r#"
(function() {
  function isWordlePuzzlePage() {
    const host = (window.location.hostname || '').toLowerCase();
    if (host !== 'www.nytimes.com' && host !== 'nytimes.com') {
      return false;
    }
    const path = (window.location.pathname || '').toLowerCase();
    if (!path.startsWith('/games/wordle')) {
      return false;
    }
    if (path.startsWith('/games/wordle/archive')) {
      return false;
    }
    if (
      path.indexOf('/auth') !== -1 ||
      path.indexOf('/login') !== -1 ||
      path.indexOf('/subscription') !== -1 ||
      path.indexOf('/subscribe') !== -1 ||
      path.indexOf('/paywall') !== -1
    ) {
      return false;
    }
    return true;
  }

  // Bail out immediately on login/challenge/non-Wordle pages before setting any globals
  // or observers so DataDome / NYTimes auth integrity checks see an untouched page.
  if (!isWordlePuzzlePage()) return;
  if (window.__philotesWordleObserverInstalled) return;
  window.__philotesWordleObserverInstalled = true;

  const STORAGE_KEY_TOKEN = 'games-state-wordle';
  let debounceTimer = null;
  let lastCompleted = null;
  let seq = 0;

  function localTodayString() {
    const now = new Date();
    const y = now.getFullYear();
    const mNum = now.getMonth() + 1;
    const m = mNum < 10 ? '0' + mNum : String(mNum);
    const dNum = now.getDate();
    const d = dNum < 10 ? '0' + dNum : String(dNum);
    return y + '-' + m + '-' + d;
  }

  function computeCompletion() {
    try {
      const localTodayStr = localTodayString();
      const storage = window.localStorage;
      if (!storage) {
        return null;
      }

      for (let i = 0; i < storage.length; i++) {
        const key = storage.key(i);
        if (!key || key.indexOf(STORAGE_KEY_TOKEN) === -1) {
          continue;
        }
        const raw = storage.getItem(key);
        if (!raw) {
          continue;
        }

        let val = null;
        try {
          val = JSON.parse(raw);
        } catch (_) {
          continue;
        }
        if (!val || !Array.isArray(val.states) || val.states.length === 0) {
          continue;
        }

        for (let j = 0; j < val.states.length; j++) {
          const st = val.states[j];
          if (!st || !st.data || !st.printDate) {
            continue;
          }
          if (st.printDate !== localTodayStr) {
            continue;
          }

          const stateData = st.data;
          const status = String(stateData.status || '').toUpperCase();
          let isFinished = status === 'WIN' || status === 'FAIL';
          const rowIndex = Number(stateData.currentRowIndex || 0);
          if (rowIndex >= 6) {
            isFinished = true;
          }
          if (isFinished) {
            return true;
          }
        }
      }

      return false;
    } catch (_) {
      return null;
    }
  }

  function postPayload(payload) {
    try {
      const raw = JSON.stringify(payload);
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.philotes_wordle
      ) {
        window.webkit.messageHandlers.philotes_wordle.postMessage(raw);
      }
    } catch (_) {}
  }

  function evaluateAndPost() {
    try {
      if (!isWordlePuzzlePage()) {
        return;
      }
      const completed = computeCompletion();
      if (completed === null) {
        return;
      }
      if (completed !== lastCompleted) {
        lastCompleted = completed;
        seq += 1;
        postPayload({
          kind: 'completion',
          completed: completed,
          sequence: seq
        });
      }
    } catch (_) {}
  }

  function scheduleCheck() {
    if (debounceTimer) return;
    debounceTimer = setTimeout(function() {
      debounceTimer = null;
      evaluateAndPost();
    }, 200);
  }

  const observer = new MutationObserver(scheduleCheck);

  function startObserving() {
    const root = document.body || document.documentElement;
    if (root) {
      observer.observe(root, {
        childList: true,
        subtree: true,
        attributes: true,
        characterData: true
      });
      evaluateAndPost();
    }
  }

  if (document.body) {
    startObserving();
  } else {
    window.addEventListener('DOMContentLoaded', startObserving, { once: true });
  }

  window.addEventListener('load', scheduleCheck);
  window.addEventListener('popstate', scheduleCheck);
  window.addEventListener('hashchange', scheduleCheck);
  window.addEventListener('click', scheduleCheck, true);
  window.addEventListener('keyup', scheduleCheck, true);
  setInterval(scheduleCheck, 30000);
})();
"#;

/// Strict JSON message contract posted by `WORDLE_OBSERVER_JS`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WordleBridgePayload {
    Completion { completed: bool, sequence: u64 },
}

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "NYT Wordle".to_string(),
        short_name: "Wordle".to_string(),
        process_name: PROCESS_NAME.to_string(),
        webview_label: WEBVIEW_LABEL.to_string(),
        provider: ProviderId::Nytimes,
        badge_style: BadgeStyle::Dot,
        supports_notifications: true,
    }
}

pub fn notification_source(account_id: impl Into<String>) -> NotificationSource {
    NotificationSource::new(TOOL_ID, ProviderId::Nytimes, account_id)
}

/// Returns the NYTimes Wordle entry URL.
pub fn build_entry_url() -> Url {
    Url::parse(DEFAULT_URL).expect("valid static NYTimes Wordle URL")
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Classifies a top-level navigation or popup URL for NYTimes Wordle.
///
/// Internal hosts (`nytimes.com` and subdomains, plus `accounts.google.com` for Google SSO)
/// stay inside the tool webview; popups and external web URLs route out to the default browser.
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

/// Translates a strictly-typed bridge payload from NYTimes Wordle into the approved
/// shared `NotificationEvent` contract.
///
/// The indicator dot is active when today's puzzle is not yet completed (`!completed`)
/// and cleared once completed (`completed == true`).
pub fn parse_bridge_payload(account_id: &str, raw_json: &str) -> Result<NotificationEvent, String> {
    let payload: WordleBridgePayload = serde_json::from_str(raw_json)
        .map_err(|err| format!("invalid NYTimes Wordle bridge payload: {err}"))?;

    match payload {
        WordleBridgePayload::Completion {
            completed,
            sequence,
        } => Ok(NotificationEvent::indicator(
            notification_source(account_id),
            !completed,
            sequence,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::NotificationEventKind;

    #[test]
    fn descriptor_matches_wordle_contract() {
        let desc = descriptor();
        assert_eq!(desc.id, TOOL_ID);
        assert_eq!(desc.id, "wordle");
        assert_eq!(desc.display_name, "NYT Wordle");
        assert_eq!(desc.short_name, "Wordle");
        assert_eq!(desc.process_name, PROCESS_NAME);
        assert_eq!(desc.process_name, "philo-wordle");
        assert_eq!(desc.webview_label, WEBVIEW_LABEL);
        assert_eq!(desc.webview_label, "tool-wordle");
        assert_eq!(desc.provider, ProviderId::Nytimes);
        assert_eq!(desc.badge_style, BadgeStyle::Dot);
        assert!(desc.supports_notifications);
        assert_eq!(SCRIPT_MESSAGE_CHANNEL, "philotes_wordle");
        assert!(!DISABLE_CSS_SCROLL_ANCHORING);
        assert!(!ENABLE_MEDIA_STREAM);
        assert_eq!(MAX_AUTO_CRASH_RELOADS, 3);
        assert!(AD_BLOCK_CSS.contains("#portal-editorial-ad"));
        assert!(WORDLE_OBSERVER_JS.contains("games-state-wordle"));
        assert!(WORDLE_OBSERVER_JS.contains("philotes_wordle"));

        let src = notification_source("nyt_1");
        assert_eq!(src.tool_id, "wordle");
        assert_eq!(src.provider, ProviderId::Nytimes);
        assert_eq!(src.account_id, "nyt_1");
    }

    #[test]
    fn builds_wordle_entry_url() {
        let url = build_entry_url();
        assert_eq!(url.as_str(), DEFAULT_URL);
        assert_eq!(url.host_str(), Some("www.nytimes.com"));
        assert_eq!(url.path(), "/games/wordle/index.html");
    }

    #[test]
    fn classifies_internal_auth_external_popup_and_unsafe_urls() {
        let wordle_internal =
            Url::parse("https://www.nytimes.com/games/wordle/index.html").unwrap();
        assert_eq!(
            classify_navigation(&wordle_internal, false),
            NavigationDisposition::AllowInternal
        );

        let root_nyt = Url::parse("https://nytimes.com/games/wordle").unwrap();
        assert_eq!(
            classify_navigation(&root_nyt, false),
            NavigationDisposition::AllowInternal
        );

        let nyt_auth = Url::parse("https://myaccount.nytimes.com/auth/enter-email").unwrap();
        assert_eq!(
            classify_navigation(&nyt_auth, false),
            NavigationDisposition::AllowInternal
        );

        let google_sso = Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap();
        assert_eq!(
            classify_navigation(&google_sso, false),
            NavigationDisposition::AllowInternal
        );

        let blank = Url::parse("about:blank").unwrap();
        assert_eq!(
            classify_navigation(&blank, false),
            NavigationDisposition::AllowInternal
        );

        // Popups always open externally, even for internal hosts.
        assert_eq!(
            classify_navigation(&wordle_internal, true),
            NavigationDisposition::OpenExternal(wordle_internal)
        );

        let external = Url::parse("https://rust-lang.org/").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external)
        );

        let lookalike = Url::parse("https://evilnytimes.com/games/wordle").unwrap();
        assert_eq!(
            classify_navigation(&lookalike, false),
            NavigationDisposition::OpenExternal(lookalike)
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
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/wordle/index.html").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://nytimes.com/games/wordle").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://myaccount.nytimes.com/seg/account").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );

        // Google SSO and NYT auth/login paths require authentication.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://sub.accounts.google.com/ServiceLogin").unwrap()
            ),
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

        // Subscription and paywall paths on NYTimes hosts require authentication.
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/subscription/games").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://www.nytimes.com/subscribe/games").unwrap()),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://www.nytimes.com/games/wordle/paywall").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );

        // Non-NYT / non-auth URLs return None.
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://example.com/").unwrap()),
            None
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("about:blank").unwrap()),
            None
        );
    }

    #[test]
    fn parses_bridge_payload_into_canonical_indicator_event() {
        // Incomplete puzzle activates the indicator dot.
        let incomplete = parse_bridge_payload(
            "nyt_1",
            r#"{"kind":"completion","completed":false,"sequence":1}"#,
        )
        .unwrap();
        assert_eq!(incomplete.source, notification_source("nyt_1"));
        assert_eq!(incomplete.sequence, 1);
        assert_eq!(
            incomplete.kind,
            NotificationEventKind::Indicator { active: true }
        );

        // Completed puzzle clears the indicator dot.
        let completed = parse_bridge_payload(
            "nyt_1",
            r#"{"kind":"completion","completed":true,"sequence":2}"#,
        )
        .unwrap();
        assert_eq!(completed.source, notification_source("nyt_1"));
        assert_eq!(completed.sequence, 2);
        assert_eq!(
            completed.kind,
            NotificationEventKind::Indicator { active: false }
        );

        // Malformed or unexpected payloads are rejected cleanly.
        assert!(parse_bridge_payload("nyt_1", r#"{"completed":true}"#).is_err());
        assert!(parse_bridge_payload(
            "nyt_1",
            r#"{"kind":"unread_count","unread_count":1,"sequence":3}"#
        )
        .is_err());
        assert!(parse_bridge_payload("nyt_1", "not-json").is_err());
    }
}
