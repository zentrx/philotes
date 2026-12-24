//! Google Chat vertical tool adapter slice (`chat`, `google` service pool).
//!
//! ## Pre-Implementation Contract Spec
//! - **Tool ID / WebView / Interim Process Name**: `chat` / `tool-chat` / `philo-chat`.
//! - **Provider Pool**: `ProviderId::Google` (`google`).
//! - **URL & Auth**:
//!   - Target URL: `https://chat.google.com/`
//!   - Entry URL: `https://accounts.google.com/ServiceLogin?service=mail&continue=https%3A%2F%2Fchat.google.com%2F`
//!     (with `&Email=<username>` when active Google Auth Card provides a username).
//!   - User-Agent: modern Chrome Desktop UA to avoid Google OAuth `403 disallowed_useragent`.
//!   - Session storage: isolated per active Google Auth Card via `SessionBroker::profile_webview_data_dir`.
//! - **Lifecycle**:
//!   - Independent enable/disable toggle; disabling tears down webview and clears unread state.
//!   - Zero active Google accounts -> `Unauthenticated` (shell renders Splash View, webview unmounted).
//!   - Switching active Google account -> tears down old webview, clears old source count, remounts for new profile.
//!   - Crash recovery: `web-process-terminated` emits `AdapterHealth::Crashed`, increments crash counter,
//!     and triggers bounded auto-reload (`MAX_AUTO_CRASH_RELOADS`).
//!   - UI suspension is intentionally NOT implemented in this slice until adapter lifecycles settle.
//! - **Notification Capabilities**:
//!   - Emits canonical `NotificationEvent`s only (`UnreadCount`, `AdapterState`, `Cleared`).
//!   - Uses structural DOM attributes (`data-is-unread`, `data-group-id`, numeric badge spans) —
//!     zero localized UI text or fragile title string matching.
//!   - Never invokes OS desktop notifications or taskbar APIs directly; `NotificationWorker` owns routing.
//! - **Platform Constraints**:
//!   - Linux (primary): WebKitGTK `2.54.5` requires disabling `CSSScrollAnchoring` so Google Chat's
//!     native `dynamite.StreamController` scroll-to-bottom runs cleanly; clipboard image paste and
//!     media stream enabled; external links + Google `/url` redirects unwrapped to default browser.
//!   - Windows: WebView2 verification explicitly deferred until a Windows host is available.

use crate::{
    adapters::{BadgeStyle, NavigationDisposition, ToolDescriptor},
    notification::{AdapterHealth, NotificationAlert, NotificationEvent, NotificationSource},
    session_broker::ProviderId,
};
use serde::{Deserialize, Serialize};
use url::Url;

pub const TOOL_ID: &str = "chat";
pub const PROCESS_NAME: &str = "philo-chat";
pub const WEBVIEW_LABEL: &str = "tool-chat";
pub const SCRIPT_MESSAGE_CHANNEL: &str = "philotes_chat";
pub const DEFAULT_URL: &str = "https://chat.google.com/";
pub const SERVICE_LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin";
pub const DISABLE_CSS_SCROLL_ANCHORING: bool = true;
pub const ENABLE_MEDIA_STREAM: bool = true;
pub const MAX_AUTO_CRASH_RELOADS: u32 = 3;

const ALLOWED_INTERNAL_HOSTS: &[&str] = &["chat.google.com", "accounts.google.com"];

#[cfg(target_os = "windows")]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(not(target_os = "windows"))]
pub const CHROME_DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Structured DOM observer injected into Google Chat.
///
/// Observes structural unread markers (`[data-is-unread="true"]`, `[data-group-id]`,
/// numeric badge spans) without parsing localized UI labels or title text, and posts
/// typed JSON over the dedicated `philotes_chat` WebKit script message channel.
pub const GOOGLE_CHAT_OBSERVER_JS: &str = r#"
(function() {
  if (window.__philotesChatObserverInstalled) return;
  window.__philotesChatObserverInstalled = true;

  let debounceTimer = null;
  let lastCount = null;
  let seq = 0;

  function computeUnreadCount() {
    const groupCounts = new Map();

    const unreadEls = document.querySelectorAll('[data-is-unread="true"]');
    for (let i = 0; i < unreadEls.length; i++) {
      const el = unreadEls[i];
      const groupId = el.getAttribute('data-group-id') || el.id || ('idx_' + i);
      let itemCount = 1;
      const badgeSpans = el.querySelectorAll('span[aria-hidden="true"]:not([data-absolute-timestamp])');
      for (let j = 0; j < badgeSpans.length; j++) {
        const txt = (badgeSpans[j].textContent || '').trim();
        if (/^\d+\+?$/.test(txt)) {
          const parsed = parseInt(txt, 10);
          if (!isNaN(parsed) && parsed > itemCount) {
            itemCount = parsed;
          }
        }
      }
      const prev = groupCounts.get(groupId) || 0;
      if (itemCount > prev) {
        groupCounts.set(groupId, itemCount);
      }
    }

    const badgeNodes = document.querySelectorAll('[data-group-id] span.SaMfhe[aria-hidden="true"]:not([data-absolute-timestamp])');
    for (let i = 0; i < badgeNodes.length; i++) {
      const badgeEl = badgeNodes[i];
      const txt = (badgeEl.textContent || '').trim();
      if (/^\d+\+?$/.test(txt)) {
        const parsed = parseInt(txt, 10);
        if (!isNaN(parsed) && parsed > 0) {
          const parentGroup = badgeEl.closest('[data-group-id]');
          const groupId = parentGroup ? parentGroup.getAttribute('data-group-id') : ('badge_' + i);
          const prev = groupCounts.get(groupId) || 0;
          if (parsed > prev) {
            groupCounts.set(groupId, parsed);
          }
        }
      }
    }

    let total = 0;
    groupCounts.forEach(function(val) {
      total += val;
    });
    return total;
  }

  function postPayload(payload) {
    try {
      const raw = JSON.stringify(payload);
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.philotes_chat
      ) {
        window.webkit.messageHandlers.philotes_chat.postMessage(raw);
      }
    } catch (_) {}
  }

  function evaluateAndPost() {
    try {
      if (window.location.hostname !== 'chat.google.com') {
        return;
      }
      const count = computeUnreadCount();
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
  setInterval(scheduleCheck, 30000);
})();
"#;

/// Strict JSON message contract posted by `GOOGLE_CHAT_OBSERVER_JS`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatBridgePayload {
    UnreadCount { unread_count: u32, sequence: u64 },
}

pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        id: TOOL_ID.to_string(),
        display_name: "Google Chat".to_string(),
        short_name: "Chat".to_string(),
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

/// Builds the Google Chat entry URL using Google's `ServiceLogin` handoff so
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

/// Classifies a top-level navigation or popup URL for Google Chat.
///
/// Internal hosts (`chat.google.com`, `accounts.google.com`) stay inside the tool webview;
/// Google `/url` redirects and external web URLs route out to the default desktop browser.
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
    if host == "chat.google.com" || host.ends_with(".chat.google.com") {
        Some(AdapterHealth::Ready)
    } else if host == "accounts.google.com" || host.ends_with(".accounts.google.com") {
        Some(AdapterHealth::AuthRequired)
    } else {
        None
    }
}

/// Translates a strictly-typed bridge payload from Google Chat into the approved
/// shared `NotificationEvent` contract.
pub fn parse_bridge_payload(
    account_id: &str,
    raw_json: &str,
    previous_unread: u32,
) -> Result<NotificationEvent, String> {
    let payload: ChatBridgePayload = serde_json::from_str(raw_json)
        .map_err(|err| format!("invalid Google Chat bridge payload: {err}"))?;

    match payload {
        ChatBridgePayload::UnreadCount {
            unread_count,
            sequence,
        } => {
            let alert = if unread_count > previous_unread {
                let delta = unread_count - previous_unread;
                let body = if delta == 1 {
                    format!("{unread_count} unread in Google Chat")
                } else {
                    format!("{delta} new ({unread_count} total unread) in Google Chat")
                };
                Some(NotificationAlert {
                    title: "Google Chat".to_string(),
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
    fn builds_service_login_entry_url_with_optional_email() {
        let with_email = build_entry_url(Some("alice+work@example.com"));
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
    }

    #[test]
    fn unwraps_google_redirects_and_routes_external_links_to_browser() {
        let chat_internal = Url::parse("https://chat.google.com/u/0/#chat/dm/abc").unwrap();
        assert_eq!(
            classify_navigation(&chat_internal, false),
            NavigationDisposition::AllowInternal
        );

        let auth_internal = Url::parse("https://accounts.google.com/v3/signin/identifier").unwrap();
        assert_eq!(
            classify_navigation(&auth_internal, false),
            NavigationDisposition::AllowInternal
        );

        let redirect =
            Url::parse("https://www.google.com/url?q=https%3A%2F%2Frust-lang.org%2F&sa=D").unwrap();
        assert_eq!(
            classify_navigation(&redirect, false),
            NavigationDisposition::OpenExternal(Url::parse("https://rust-lang.org/").unwrap())
        );

        let external = Url::parse("https://docs.rs/tauri").unwrap();
        assert_eq!(
            classify_navigation(&external, false),
            NavigationDisposition::OpenExternal(external.clone())
        );

        // New-window popups always open externally, even for chat links if popped out.
        assert_eq!(
            classify_navigation(&chat_internal, true),
            NavigationDisposition::OpenExternal(chat_internal)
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
            health_from_loaded_url(&Url::parse("https://chat.google.com/u/0/").unwrap()),
            Some(AdapterHealth::Ready)
        );
        assert_eq!(
            health_from_loaded_url(&Url::parse("https://accounts.google.com/ServiceLogin").unwrap()),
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
            r#"{"kind":"unread_count","unread_count":3,"sequence":7}"#,
            1,
        )
        .unwrap();

        assert_eq!(evt.source, notification_source("google_1"));
        assert_eq!(evt.sequence, 7);
        match evt.kind {
            NotificationEventKind::UnreadCount { count, alert } => {
                assert_eq!(count, 3);
                let alert = alert.expect("alert emitted when unread count increases");
                assert_eq!(alert.title, "Google Chat");
                assert!(alert.body.unwrap().contains("3 total unread"));
            }
            other => panic!("unexpected event kind: {other:?}"),
        }

        // Decreasing or unchanged count emits no desktop alert.
        let decreased = parse_bridge_payload(
            "google_1",
            r#"{"kind":"unread_count","unread_count":1,"sequence":8}"#,
            3,
        )
        .unwrap();
        match decreased.kind {
            NotificationEventKind::UnreadCount { count, alert } => {
                assert_eq!(count, 1);
                assert!(alert.is_none());
            }
            other => panic!("unexpected event kind: {other:?}"),
        }

        // Unknown / malformed payload is rejected cleanly (no speculative fallbacks).
        assert!(parse_bridge_payload("google_1", r#"{"count":5}"#, 0).is_err());
    }
}
