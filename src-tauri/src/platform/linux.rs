use super::{validate_external_url, ColorScheme, DesktopNotificationRequest, PlatformAdapter};
use gtk::{
    gio::{
        self,
        prelude::SettingsExt as GioSettingsExt,
        AppInfo, AppLaunchContext, BusType, Cancellable, DBusCallFlags, SettingsSchemaSource,
    },
    glib::{self, object::Cast, translate::ToGlibPtr},
    prelude::GtkSettingsExt,
};
use javascriptcore::ValueExt;
use std::{
    ffi::{CStr, CString},
    process::Command,
};
use url::Url;
use webkit2gtk::{
    CookieAcceptPolicy, CookieManagerExt, HardwareAccelerationPolicy, NavigationPolicyDecision,
    NavigationPolicyDecisionExt, NavigationType, PolicyDecisionExt, PolicyDecisionType, Settings,
    SettingsExt, URIRequestExt, UserContentInjectedFrames, UserContentManagerExt, UserStyleLevel,
    UserStyleSheet, WebView, WebViewExt, WebsiteDataManagerExt,
};

const LAUNCHER_ENTRY_URI: &str = "application://com.philotes.app.desktop";

#[derive(Debug, Default)]
pub struct LinuxPlatformAdapter;

impl LinuxPlatformAdapter {
    pub fn new() -> Self {
        Self
    }

    /// Applies the detected Linux system color scheme to GTK's default settings so
    /// WebKitGTK evaluates `@media (prefers-color-scheme: dark)` accurately.
    pub fn apply_gtk_theme(&self, scheme: ColorScheme) {
        let prefer_dark = !matches!(scheme, ColorScheme::Light);
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_application_prefer_dark_theme(prefer_dark);
        }
    }

    /// Detects the Linux system color scheme and applies it to GTK's default settings.
    pub fn sync_gtk_theme(&self) -> ColorScheme {
        let scheme = self.detect_color_scheme();
        self.apply_gtk_theme(scheme);
        scheme
    }
}

impl PlatformAdapter for LinuxPlatformAdapter {
    fn platform_name(&self) -> &'static str {
        "linux"
    }

    fn set_process_name(&self, name: &str) -> Result<(), String> {
        let truncated = truncate_linux_comm(name);
        let c_name = CString::new(truncated)
            .map_err(|err| format!("invalid process name '{name}': {err}"))?;
        let rc = unsafe { libc::prctl(libc::PR_SET_NAME, c_name.as_ptr(), 0, 0, 0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("prctl(PR_SET_NAME) failed with code {rc}"))
        }
    }

    fn open_external_url(&self, url: &Url) -> Result<(), String> {
        validate_external_url(url)?;
        if AppInfo::launch_default_for_uri(url.as_str(), AppLaunchContext::NONE).is_ok() {
            return Ok(());
        }
        Command::new("xdg-open")
            .arg(url.as_str())
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("failed to open external browser for {url}: {err}"))
    }

    fn detect_color_scheme(&self) -> ColorScheme {
        if let Some(scheme) = query_portal_color_scheme() {
            return scheme;
        }
        if let Some(scheme) = query_gsettings_color_scheme() {
            return scheme;
        }
        ColorScheme::Dark
    }

    fn deliver_desktop_notification(&self, req: &DesktopNotificationRequest) -> Result<(), String> {
        if send_dbus_notification(req).is_ok() {
            return Ok(());
        }

        let mut cmd = Command::new("notify-send");
        cmd.arg("--app-name")
            .arg(&req.app_name)
            .arg("--icon")
            .arg("philotes")
            .arg(&req.title);
        if let Some(body) = &req.body {
            cmd.arg(body);
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|err| format!("failed to deliver Linux desktop notification: {err}"))
    }

    fn update_taskbar_badge(&self, total_unread: u32, indicator_active: bool) -> Result<(), String> {
        let bus = gio::bus_get_sync(BusType::Session, Cancellable::NONE)
            .map_err(|err| format!("session D-Bus unavailable: {err}"))?;

        let params = build_launcher_entry_params(total_unread, indicator_active);

        bus.emit_signal(
            None,
            "/com/philotes/app",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            Some(&params),
        )
        .map_err(|err| format!("Unity LauncherEntry D-Bus signal failed: {err}"))
    }
}

/// Safely truncates a Linux task `comm` name to at most 15 UTF-8 bytes
/// (matching the Linux kernel `TASK_COMM_LEN - 1` limit for `prctl(PR_SET_NAME)`).
pub fn truncate_linux_comm(name: &str) -> String {
    let mut end = 0;
    for (idx, ch) in name.char_indices() {
        let next_end = idx + ch.len_utf8();
        if next_end > 15 {
            break;
        }
        end = next_end;
    }
    name[..end].to_string()
}

/// Disables a WebKitGTK runtime feature flag by identifier (e.g. `"CSSScrollAnchoring"`
/// for Google Chat on WebKitGTK 2.54+ so Chat's native scroll restoration runs cleanly).
pub fn disable_webkit_feature(settings: &Settings, feature_identifier: &str) -> bool {
    unsafe {
        let list = webkit2gtk_sys::webkit_settings_get_all_features();
        if list.is_null() {
            return false;
        }

        let count = webkit2gtk_sys::webkit_feature_list_get_length(list);
        let mut disabled = false;

        for idx in 0..count {
            let feature = webkit2gtk_sys::webkit_feature_list_get(list, idx);
            if feature.is_null() {
                continue;
            }
            let ident_ptr = webkit2gtk_sys::webkit_feature_get_identifier(feature);
            if ident_ptr.is_null() {
                continue;
            }
            if let Ok(ident) = CStr::from_ptr(ident_ptr).to_str() {
                if ident == feature_identifier {
                    webkit2gtk_sys::webkit_settings_set_feature_enabled(
                        settings.to_glib_none().0,
                        feature,
                        0,
                    );
                    disabled = true;
                    break;
                }
            }
        }

        webkit2gtk_sys::webkit_feature_list_unref(list);
        disabled
    }
}

/// Applies Philotes Linux WebKitGTK tool settings, cookie policy, optional feature
/// mitigations, gesture-aware external-link interception, crash termination hook,
/// and structured script-message IPC channel.
pub fn configure_tool_webview<FNav, FMsg, FCrash>(
    webview: &WebView,
    disable_css_scroll_anchoring: bool,
    enable_media_stream: bool,
    user_stylesheet: Option<(&str, &[&str])>,
    script_message_channel: Option<&str>,
    should_intercept_external: FNav,
    on_script_message: FMsg,
    on_web_process_terminated: FCrash,
) where
    FNav: Fn(Url, bool) -> bool + 'static,
    FMsg: Fn(String) + 'static,
    FCrash: Fn(String) + 'static,
{
    if let Some(data_manager) = WebViewExt::website_data_manager(webview) {
        if let Some(cookie_manager) = data_manager.cookie_manager() {
            cookie_manager.set_accept_policy(CookieAcceptPolicy::Always);
        }
    }

    if let Some(settings) = WebViewExt::settings(webview) {
        settings.set_javascript_can_access_clipboard(true);
        settings.set_enable_smooth_scrolling(true);
        settings.set_enable_html5_local_storage(true);
        settings.set_enable_page_cache(true);
        settings.set_enable_media_stream(enable_media_stream);
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Always);

        if disable_css_scroll_anchoring {
            let applied = disable_webkit_feature(&settings, "CSSScrollAnchoring");
            if !applied {
                eprintln!(
                    "[Philotes Linux] CSSScrollAnchoring feature flag not found in WebKitGTK feature list"
                );
            }
        }
    }

    // Gesture-aware navigation policy so server-side Google SSO redirects and internal
    // iframes load normally while user-clicked external links and popups open in the
    // desktop browser.
    webview.connect_decide_policy(move |_, decision, decision_type| {
        let Some(nav_decision) = decision.dynamic_cast_ref::<NavigationPolicyDecision>() else {
            return false;
        };
        let Some(nav_action) = nav_decision.navigation_action() else {
            return false;
        };

        let is_new_window = match decision_type {
            PolicyDecisionType::NewWindowAction => true,
            PolicyDecisionType::NavigationAction => {
                if nav_action.navigation_type() != NavigationType::LinkClicked
                    || !nav_action.is_user_gesture()
                {
                    return false;
                }
                false
            }
            _ => return false,
        };

        let Some(req) = nav_action.request() else {
            return false;
        };
        let Some(uri) = req.uri() else {
            return false;
        };
        let Ok(url) = Url::parse(uri.as_str()) else {
            return false;
        };

        if should_intercept_external(url, is_new_window) {
            decision.ignore();
            true
        } else {
            false
        }
    });

    if let Some((css, allow_list)) = user_stylesheet {
        if let Some(ucm) = WebViewExt::user_content_manager(webview) {
            let sheet = UserStyleSheet::new(
                css,
                UserContentInjectedFrames::TopFrame,
                UserStyleLevel::User,
                allow_list,
                &[],
            );
            ucm.add_style_sheet(&sheet);
        }
    }

    if let Some(channel) = script_message_channel {
        if let Some(ucm) = WebViewExt::user_content_manager(webview) {
            let registered = ucm.register_script_message_handler(channel);
            if registered {
                ucm.connect_script_message_received(Some(channel), move |_, result| {
                    if let Some(js_val) = result.js_value() {
                        let payload = js_val.to_str().to_string();
                        if !payload.is_empty() {
                            on_script_message(payload);
                        }
                    }
                });
            } else {
                eprintln!(
                    "[Philotes Linux] script message handler '{channel}' was already registered"
                );
            }
        }
    }

    webview.connect_web_process_terminated(move |_, reason| {
        on_web_process_terminated(format!("{reason:?}"));
    });
}

/// Injects an authenticated `NYT-S` session cookie into the shared WebKitGTK `CookieManager`
/// backing the active NYTimes profile (`Domain=.nytimes.com; Path=/; Secure; HttpOnly`),
/// invoking `on_complete` once WebKitNetworkProcess confirms persistence.
pub fn inject_nytimes_session_cookie<F>(
    webview: &WebView,
    nyt_s_value: &str,
    on_complete: F,
) -> Result<(), String>
where
    F: FnOnce(Result<(), String>) + 'static,
{
    let data_manager = WebViewExt::website_data_manager(webview)
        .ok_or_else(|| "WebKit WebsiteDataManager is unavailable".to_string())?;
    let cookie_manager = data_manager
        .cookie_manager()
        .ok_or_else(|| "WebKit CookieManager is unavailable".to_string())?;

    let mut cookie = soup::Cookie::new(
        "NYT-S",
        nyt_s_value,
        ".nytimes.com",
        "/",
        365 * 24 * 60 * 60,
    );
    cookie.set_secure(true);
    cookie.set_http_only(true);
    cookie.set_same_site_policy(soup::SameSitePolicy::Lax);

    cookie_manager.add_cookie(&mut cookie, Cancellable::NONE, move |res| {
        on_complete(res.map_err(|err| err.to_string()));
    });

    Ok(())
}
fn query_portal_color_scheme() -> Option<ColorScheme> {
    let bus = gio::bus_get_sync(BusType::Session, Cancellable::NONE).ok()?;
    let params = glib::Variant::tuple_from_iter([
        glib::Variant::from("org.freedesktop.appearance"),
        glib::Variant::from("color-scheme"),
    ]);

    let reply = bus
        .call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
            Some(&params),
            None,
            DBusCallFlags::NONE,
            250,
            Cancellable::NONE,
        )
        .ok()?;

    // XDG Portal returns `(v)` where the inner variant may wrap another variant containing `u32`.
    let outer = reply.child_value(0);
    let inner = outer.as_variant().unwrap_or(outer);
    let value = inner.as_variant().unwrap_or(inner).get::<u32>()?;

    match value {
        1 => Some(ColorScheme::Dark),
        2 => Some(ColorScheme::Light),
        _ => Some(ColorScheme::NoPreference),
    }
}

fn query_gsettings_color_scheme() -> Option<ColorScheme> {
    let source = SettingsSchemaSource::default()?;
    source.lookup("org.gnome.desktop.interface", false)?;
    let settings = gio::Settings::new("org.gnome.desktop.interface");
    match settings.string("color-scheme").as_str() {
        "prefer-dark" => Some(ColorScheme::Dark),
        "prefer-light" => Some(ColorScheme::Light),
        _ => Some(ColorScheme::NoPreference),
    }
}

fn send_dbus_notification(req: &DesktopNotificationRequest) -> Result<(), String> {
    let bus = gio::bus_get_sync(BusType::Session, Cancellable::NONE)
        .map_err(|err| format!("session D-Bus unavailable: {err}"))?;

    let params = build_dbus_notification_params(req);

    let tuple_ty = glib::VariantTy::new("(u)").ok();

    bus.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(&params),
        tuple_ty,
        DBusCallFlags::NONE,
        500,
        Cancellable::NONE,
    )
    .map(|_| ())
    .map_err(|err| format!("org.freedesktop.Notifications.Notify failed: {err}"))
}

fn build_launcher_entry_params(total_unread: u32, indicator_active: bool) -> glib::Variant {
    let props = glib::VariantDict::new(None);
    props.insert("count", total_unread as i64);
    props.insert("count-visible", total_unread > 0);
    props.insert("urgent", total_unread > 0 || indicator_active);

    glib::Variant::tuple_from_iter([glib::Variant::from(LAUNCHER_ENTRY_URI), props.end()])
}

fn build_dbus_notification_params(req: &DesktopNotificationRequest) -> glib::Variant {
    let actions: Vec<&str> = Vec::new();
    let hints = glib::VariantDict::new(None);
    hints.insert("category", "im.received");
    hints.insert("x-philotes-tool-id", req.tool_id.as_str());
    hints.insert("x-philotes-total-unread", req.total_unread);

    let body = req.body.as_deref().unwrap_or("");
    glib::Variant::tuple_from_iter([
        glib::Variant::from(req.app_name.as_str()),
        glib::Variant::from(0u32),
        glib::Variant::from("philotes"),
        glib::Variant::from(req.title.as_str()),
        glib::Variant::from(body),
        glib::Variant::from(actions),
        hints.end(),
        glib::Variant::from(-1i32),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_linux_comm_safely_at_15_bytes() {
        assert_eq!(truncate_linux_comm("philotes"), "philotes");
        assert_eq!(truncate_linux_comm("philo-chat"), "philo-chat");
        assert_eq!(truncate_linux_comm("abcdefghijklmnopqrst"), "abcdefghijklmno");
        // Multi-byte UTF-8 boundary should never panic or exceed 15 bytes.
        let utf8 = truncate_linux_comm("philotes-🚀-worker");
        assert!(utf8.len() <= 15);
    }

    #[test]
    fn prctl_process_naming_succeeds_on_linux() {
        let adapter = LinuxPlatformAdapter::new();
        assert_eq!(adapter.platform_name(), "linux");
        // Verify prctl succeeds on the current test thread without panicking.
        assert!(adapter.set_process_name("philo-test").is_ok());
    }

    #[test]
    fn builds_valid_dbus_asv_variant_signatures() {
        let launcher = build_launcher_entry_params(5, false);
        assert_eq!(launcher.type_().as_str(), "(sa{sv})");

        let notify = build_dbus_notification_params(&DesktopNotificationRequest {
            app_name: "Philotes".to_string(),
            tool_id: "chat".to_string(),
            title: "Google Chat".to_string(),
            body: Some("5 unread".to_string()),
            tool_unread: 5,
            total_unread: 5,
        });
        assert_eq!(notify.type_().as_str(), "(susssasa{sv}i)");
    }
}
