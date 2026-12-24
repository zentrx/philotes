//! Google Messages vertical tool adapter slice (`msgs`, `google` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `msgs` / `tool-msgs` / `philo-msgs`.
//! - **Provider Pool**: `ProviderId::Google` (`google`).
//! - **URL & Auth**:
//!   - Target & Entry URL: `https://messages.google.com/web`
//!   - Unlike Google Chat, Google Messages does NOT force a `ServiceLogin?service=mail` wrapper
//!     so both Google account pairing (via shared pool cookies) and QR-code device pairing work cleanly.
//!   - User-Agent: modern Chrome Desktop UA to avoid Google OAuth `403 disallowed_useragent`.
//!   - Session storage: isolated per active Google Auth Card via `SessionBroker::profile_webview_data_dir`
//!     (shared across `google` pool tools via Tauri/WRY's `WebContextStore` keyed by `data_directory`).
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down `tool-msgs` and clears `msgs` unread state
//!     without affecting other `google` pool tools.
//!   - Zero active Google accounts -> `Unauthenticated` (shell renders Splash View, webview unmounted).
//!   - Switching active Google account -> tears down old webview, clears old source count, remounts for new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash counter,
//!     and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`), isolated from sibling adapters.
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - Emits canonical `NotificationEvent`s only (`UnreadCount`, `AdapterState`, `Cleared`).
//!   - Uses structural DOM attributes (`[data-e2e-is-unread]` and `[data-e2e-is-unread="true"]`) —
//!     zero localized UI text or fragile title string matching.
//!   - Never invokes OS desktop notifications or taskbar APIs directly; `NotificationWorker` owns routing.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5`; `CSSScrollAnchoring` left at default (`false`); clipboard image
//!     paste and media stream enabled; external links + Google `/url` redirects unwrapped to default browser.
//!   - Windows: WebView2 verification explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationAlert, NotificationEvent, NotificationSource},
    session_broker::ProviderId,
};
use serde::{Deserialize, Serialize};
use url::Url;

pub const TOOL_ID: &str = "msgs";
pub const PROCESS_NAME: &str = "philo-msgs";
pub const WEBVIEW_LABEL: &str = "tool-msgs";
pub const SCRIPT_MESSAGE_CHANNEL: &str = "philotes_msgs";
pub const DEFAULT_URL: &str = "https://messages.google.com/web";
pub const DISABLE_CSS_SCROLL_ANCHORING: bool = false;
pub const ENABLE_MEDIA_STREAM: bool = true;
pub const MAX_AUTO_CRASH_RELOADS: u32 = 3;

const ALLOWED_INTERNAL_HOSTS: &[&str] = &["messages.google.com", "accounts.google.com"];

#[cfg(target_os = "windows")]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(not(target_os = "windows"))]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Structured DOM observer injected into Google Messages for Web.
///
/// Observes structural unread conversation attributes (`[data-e2e-is-unread]` /
/// `[data-e2e-is-unread="true"]`) without parsing localized UI labels or title text,
/// and posts typed JSON over the dedicated `philotes_msgs` WebKit script message channel.
pub const GOOGLE_MESSAGES_OBSERVER_JS: &str = r#"
(function() {
  if (window.__philotesMsgsObserverInstalled) return;
  window.__philotesMsgsObserverInstalled = true;

  let debounceTimer = null;
  let lastCount = null;
  let seq = 0;

  function computeUnreadCount() {
    const allConvItems = document.querySelectorAll('[data-e2e-is-unread]');
    if (allConvItems.length === 0) {
      return null;
    }

    const unreadEls = document.querySelectorAll('[data-e2e-is-unread="true"]');
    const unreadKeys = new Set();
    for (let i = 0; i < unreadEls.length; i++) {
      const el = unreadEls[i];
      const key = el.getAttribute('href') || el.id || ('idx_' + i);
      unreadKeys.add(key);
    }
    return unreadKeys.size;
  }

  function postPayload(payload) {
    try {
      const raw = JSON.stringify(payload);
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.philotes_msgs
      ) {
        window.webkit.messageHandlers.philotes_msgs.postMessage(raw);
      }
    } catch (_) {}
  }

  function evaluateAndPost() {
    try {
      if (window.location.hostname !== 'messages.google.com') {
        return;
      }
      const count = computeUnreadCount();
      if (count === null) {
        return;
      }
      if (count !== lastCount) {
        lastCount = count;
        seq += 1;
        postPayload({
          kind: 'unread_count',
          unread_count: count,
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
  setInterval(scheduleCheck, 30000);
})();
"#;

/// Strict JSON message contract posted by `GOOGLE_MESSAGES_OBSERVER_JS`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessagesBridgePayload {
    UnreadCount { unread_count: u32, sequence: u64 },
}

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "Google Messages".to_string(),
        short_name: "Messages".to_string(),
        process_name: PROCESS_NAME.to_string(),
        webview_label: WEBVIEW_LABEL.to_string(),
        provider: ProviderId::Google,
        badge_style: BadgeStyle::Count,
        supports_notifications: true,
    }
}

pub fn notification_source(account_id: impl Into<String>) -> NotificationSource {
    NotificationSource::new(TOOL_ID, ProviderId::Google, account_id)
}

/// Returns the direct Google Messages for Web entry URL (supporting both shared Google
/// account cookies and QR-code device pairing without forcing `ServiceLogin`).
pub fn build_entry_url() -> Url {
    Url::parse(DEFAULT_URL).expect("valid static Google Messages URL")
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

/// Classifies a top-level navigation or popup URL for Google Messages.
///
/// Internal hosts (`messages.google.com`, `accounts.google.com`) stay inside the tool webview;
/// Google `/url` redirects, popups, and external web URLs route out to the default desktop browser.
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
    if host == "accounts.google.com" || host.ends_with(".accounts.google.com") {
        return Some(AdapterHealth::AuthRequired);
    }
    if host == "messages.google.com" || host.ends_with(".messages.google.com") {
        if url.path().starts_with("/web/authentication") {
            return Some(AdapterHealth::AuthRequired);
        }
        return Some(AdapterHealth::Ready);
    }
    None
}

/// Translates a strictly-typed bridge payload from Google Messages into the approved
/// shared `NotificationEvent` contract.
pub fn parse_bridge_payload(
    account_id: &str,
    raw_json: &str,
    previous_unread: u32,
) -> Result<NotificationEvent, String> {
    let payload: MessagesBridgePayload = serde_json::from_str(raw_json)
        .map_err(|err| format!("invalid Google Messages bridge payload: {err}"))?;

    match payload {
        MessagesBridgePayload::UnreadCount {
            unread_count,
            sequence,
        } => {
            let alert = if unread_count > previous_unread {
                let delta = unread_count - previous_unread;
                let body = if delta == 1 {
                    format!("{unread_count} unread in Google Messages")
                } else {
                    format!("{delta} new ({unread_count} total unread) in Google Messages")
                };
                Some(NotificationAlert {
                    title: "Google Messages".to_string(),
                    body: Some(body),
                    dedupe_key: None,
                })
            } else {
                None
            };

            Ok(NotificationEvent::unread_count(
                notification_source(account_id),
                unread_count,
                sequence,
                alert,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::NotificationEventKind;

    #[test]
    fn builds_direct_messages_web_entry_url() {
        let url = build_entry_url();
        assert_eq!(url.as_str(), DEFAULT_URL);
        assert_eq!(url.host_str(), Some("messages.google.com"));
        assert_eq!(url.path(), "/web");
    }

    #[test]
    fn unwraps_google_redirects_and_routes_external_links_to_browser() {
        let msgs_internal =
            Url::parse("https://messages.google.com/web/conversations/42").unwrap();
        assert_eq!(
            classify_navigation(&msgs_internal, false),
            NavigationDisposition::AllowInternal
        );

        let pairing_internal =
            Url::parse("https://messages.google.com/web/authentication").unwrap();
        assert_eq!(
            classify_navigation(&pairing_internal, false),
            NavigationDisposition::AllowInternal
        );

        let auth_internal =
            Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap();
        assert_eq!(
            classify_navigation(&auth_internal, false),
            NavigationDisposition::AllowInternal
        );

        let redirect =
            Url::parse("https://www.google.com/url?q=https%3A%2F%2Fexample.org%2Fmsg&sa=D")
                .unwrap();
        assert_eq!(
            classify_navigation(&redirect, false),
            NavigationDisposition::OpenExternal(Url::parse("https://example.org/msg").unwrap())
        );

        let external = Url::parse("https://rust-lang.org/").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external)
        );

        // New-window popups always open externally.
        assert_eq!(
            classify_navigation(&msgs_internal, true),
            NavigationDisposition::OpenExternal(msgs_internal)
        );

        let unsafe_scheme = Url::parse("file:///etc/passwd").unwrap();
        assert_eq!(
            classify_navigation(&unsafe_scheme, false),
            NavigationDisposition::Block
        );
    }

    #[test]
    fn derives_adapter_health_from_url_structure_without_ui_strings() {
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://messages.google.com/web/conversations").unwrap()
            ),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://messages.google.com/web/authentication").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(
                &Url::parse("https://accounts.google.com/ServiceLogin").unwrap()
            ),
            Some(AdapterHealth::AuthRequired)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://example.com/").unwrap()),
            None
        );
    }

    #[test]
    fn parses_bridge_payload_into_canonical_notification_event() {
        let evt = parse_bridge_payload(
            "google_1",
            r#"{"kind":"unread_count","unread_count":2,"sequence":4}"#,
            0,
        )
        .unwrap();

        assert_eq!(evt.source, notification_source("google_1"));
        assert_eq!(evt.sequence, 4);
        match evt.kind {
            NotificationEventKind::UnreadCount { count, alert } => {
                assert_eq!(count, 2);
                let alert = alert.expect("alert emitted when unread count increases");
                assert_eq!(alert.title, "Google Messages");
                assert!(alert.body.unwrap().contains("2 total unread"));
            }
            other => panic!("unexpected event kind: {other:?}"),
        }

        // Decreasing or unchanged count emits no desktop alert.
        let decreased = parse_bridge_payload(
            "google_1",
            r#"{"kind":"unread_count","unread_count":1,"sequence":5}"#,
            2,
        )
        .unwrap();
        match decreased.kind {
            NotificationEventKind::UnreadCount { count, alert } => {
                assert_eq!(count, 1);
                assert!(alert.is_none());
            }
            other => panic!("unexpected event kind: {other:?}"),
        }

        // Reject malformed or speculative payloads cleanly.
        assert!(parse_bridge_payload("google_1", r#"{"unread":3}"#, 0).is_err());
    }
}
