import os
import re
import json
import webbrowser
import urllib.parse
import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
gi.require_version("WebKit", "6.0")
from gi.repository import Gtk, Gdk, Gio, WebKit

from philotes.config import USER_AGENT
from philotes.process_utils import set_process_name
from philotes.session_manager import SessionManager
from philotes.settings_manager import init_system_theme_sync


def _build_observer_user_script(extract_js: str) -> str:
    """
    Wraps a sub-application's DOM extraction expression in an event-driven
    MutationObserver + interaction listener that posts changes over WebKit's
    UserContentManager script message channel only when the state changes.
    """
    return f"""
    (function() {{
        if (window.__philotesObserverInstalled) return;
        window.__philotesObserverInstalled = true;

        let debounceTimer = null;
        let lastPayloadJson = null;

        function evaluateAndPost() {{
            try {{
                const rawResult = ({extract_js.strip()});
                if (rawResult === undefined || rawResult === null) return;
                const payloadJson = (typeof rawResult === 'string')
                    ? rawResult
                    : JSON.stringify(rawResult);
                if (payloadJson !== lastPayloadJson) {{
                    lastPayloadJson = payloadJson;
                    if (
                        window.webkit &&
                        window.webkit.messageHandlers &&
                        window.webkit.messageHandlers.philotes
                    ) {{
                        window.webkit.messageHandlers.philotes.postMessage(payloadJson);
                    }}
                }}
            }} catch (err) {{}}
        }}

        function scheduleCheck() {{
            if (debounceTimer) return;
            debounceTimer = setTimeout(function() {{
                debounceTimer = null;
                evaluateAndPost();
            }}, 200);
        }}

        const observer = new MutationObserver(scheduleCheck);

        function startObserving() {{
            const root = document.body || document.documentElement;
            if (root) {{
                observer.observe(root, {{
                    childList: true,
                    subtree: true,
                    attributes: true,
                    characterData: true
                }});
                evaluateAndPost();
            }}
        }}

        if (document.body) {{
            startObserving();
        }} else {{
            window.addEventListener('DOMContentLoaded', startObserving, {{ once: true }});
        }}

        try {{
            const origSetItem = Storage.prototype.setItem;
            if (origSetItem) {{
                Storage.prototype.setItem = function() {{
                    const res = origSetItem.apply(this, arguments);
                    scheduleCheck();
                    return res;
                }};
            }}
        }} catch (err) {{}}

        window.addEventListener('load', scheduleCheck);
        window.addEventListener('popstate', scheduleCheck);
        window.addEventListener('hashchange', scheduleCheck);
        window.addEventListener('keyup', scheduleCheck, true);
        window.addEventListener('click', scheduleCheck, true);
        setInterval(scheduleCheck, 30000);
    }})();
    """


NYTIMES_AD_BLOCK_CSS = """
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
"""


def build_nytimes_game_status_js(storage_key: str) -> str:
    """
    Builds a JavaScript snippet that inspects NYTimes Games localStorage entries
    matching `storage_key` (e.g. 'games-state-wordle', 'games-state-connections')
    for today's local date and returns JSON completion status.
    """
    return f"""
(function() {{
    try {{
        var now = new Date();
        var y = now.getFullYear();
        var m = now.getMonth() + 1;
        if (m < 10) {{ m = '0' + m; }}
        var d = now.getDate();
        if (d < 10) {{ d = '0' + d; }}
        var localTodayStr = y + '-' + m + '-' + d;

        var foundTodayState = null;

        for (var i = 0; i < localStorage.length; i++) {{
            var key = localStorage.key(i);
            if (!key || key.indexOf('{storage_key}') === -1) {{
                continue;
            }}
            var raw = localStorage.getItem(key);
            if (!raw) {{ continue; }}
            var val = null;
            try {{
                val = JSON.parse(raw);
            }} catch (e) {{
                continue;
            }}
            if (!val) {{ continue; }}

            if (!Array.isArray(val.states) || val.states.length === 0) {{
                continue;
            }}

            for (var j = 0; j < val.states.length; j++) {{
                var st = val.states[j];
                if (!st || !st.data) {{ continue; }}
                var stateData = st.data;
                var printDate = st.printDate;
                if (!printDate) {{ continue; }}

                var status = String(stateData.status || '').toUpperCase();
                var isFinished = (status === 'WIN' || status === 'FAIL');

                var rowIndex = stateData.currentRowIndex || 0;
                var board = stateData.boardState || [];
                var hasGuesses = Array.isArray(board) && board.some(function(b) {{
                    return typeof b === 'string' && b.trim().length > 0;
                }});

                if (rowIndex >= 6) {{
                    isFinished = true;
                }}

                var evaluated = {{
                    completed: isFinished,
                    state: isFinished
                        ? 'FINISHED'
                        : ((status === 'IN_PROGRESS' && (rowIndex > 0 || hasGuesses)) ? 'STARTED_UNFINISHED' : 'NOT_STARTED'),
                    status: status || 'UNKNOWN',
                    printDate: printDate
                }};

                if (printDate === localTodayStr) {{
                    if (isFinished) {{
                        return JSON.stringify(evaluated);
                    }}
                    if (!foundTodayState || evaluated.state === 'STARTED_UNFINISHED') {{
                        foundTodayState = evaluated;
                    }}
                }}
            }}
        }}

        if (foundTodayState) {{
            return JSON.stringify(foundTodayState);
        }}
    }} catch(e) {{}}

    return JSON.stringify({{ completed: false, state: 'NOT_STARTED', status: 'UNKNOWN' }});
}})()
"""


class BaseSubApp:
    """
    Standardized base class for all Philotes WebKitGTK 6.0 sub-applications.
    Handles network session binding, WebKit settings, UserContentManager scripts
    and stylesheets, clipboard image paste, popup redirection, crash recovery,
    and IPC messaging.
    """

    APP_ID: str = ""
    SUBAPP_NAME: str = ""
    PROVIDER: str = "google"
    DEFAULT_URL: str = ""

    ENABLE_MEDIA_STREAM: bool = True
    DISABLE_CSS_SCROLL_ANCHORING: bool = False
    OPEN_EXTERNAL_LINKS_IN_BROWSER: bool = False
    ALLOWED_INTERNAL_HOSTS: tuple[str, ...] = ()
    USER_STYLESHEETS: tuple[str, ...] = ()
    DOM_EXTRACT_JS: str | None = None

    def __init__(self, ipc_write_fd=None, profile_id="default", username=None):
        self._init_state(ipc_write_fd, profile_id, username)
        self._init_network_session()
        self._init_webkit_settings()
        self._init_webview()
        self._init_user_content()
        self._init_signals()
        self.load_initial_url()

    def _init_state(self, ipc_write_fd, profile_id, username):
        self.ipc_write_fd = ipc_write_fd
        self.profile_id = profile_id
        self.username = username
        self.unread_count = 0
        self.selected_title = None
        print(f"{self.SUBAPP_NAME}: initializing (profile={profile_id}, user={username})", flush=True)

    def _init_network_session(self):
        self.network_session = SessionManager.get_instance().get_network_session(
            provider=self.PROVIDER,
            profile_id=self.profile_id,
        )

    def _init_webkit_settings(self):
        self.settings = WebKit.Settings()
        self.settings.set_user_agent(USER_AGENT)
        self.settings.set_enable_javascript(True)
        self.settings.set_javascript_can_access_clipboard(True)
        self.settings.set_enable_developer_extras(True)
        self.settings.set_enable_page_cache(True)
        self.settings.set_enable_html5_local_storage(True)
        self.settings.set_enable_smooth_scrolling(True)
        self.settings.set_hardware_acceleration_policy(WebKit.HardwareAccelerationPolicy.ALWAYS)

        if self.ENABLE_MEDIA_STREAM:
            self.settings.set_enable_webrtc(True)
            self.settings.set_enable_media_stream(True)
            self.settings.set_enable_encrypted_media(True)

        if self.DISABLE_CSS_SCROLL_ANCHORING:
            try:
                feature_list = WebKit.Settings.get_all_features()
                for i in range(feature_list.get_length()):
                    feature = feature_list.get(i)
                    if feature.get_identifier() == "CSSScrollAnchoring":
                        self.settings.set_feature_enabled(feature, False)
                        break
            except Exception as e:
                print(f"{self.SUBAPP_NAME}: failed to configure CSSScrollAnchoring feature: {e}", flush=True)

    def _init_webview(self):
        self.web_view = WebKit.WebView(network_session=self.network_session)
        self.web_view.set_settings(self.settings)

        try:
            rgba = Gdk.RGBA()
            rgba.parse("#1a1b26")
            self.web_view.set_background_color(rgba)
        except Exception as e:
            print(f"{self.SUBAPP_NAME}: failed to set background color: {e}", flush=True)

    def _init_user_content(self):
        self.user_content_manager = self.web_view.get_user_content_manager()

        for css in self.USER_STYLESHEETS:
            style_sheet = WebKit.UserStyleSheet.new(
                css,
                WebKit.UserContentInjectedFrames.ALL_FRAMES,
                WebKit.UserStyleLevel.USER,
                None,
                None,
            )
            self.user_content_manager.add_style_sheet(style_sheet)

        extract_js = self._get_dom_extract_js()
        if extract_js:
            self.user_content_manager.connect(
                "script-message-received::philotes",
                self._on_script_message_received,
            )
            self.user_content_manager.register_script_message_handler("philotes", None)

            observer_source = _build_observer_user_script(extract_js)
            user_script = WebKit.UserScript.new(
                observer_source,
                WebKit.UserContentInjectedFrames.TOP_FRAME,
                WebKit.UserScriptInjectionTime.END,
                None,
                None,
            )
            self.user_content_manager.add_script(user_script)

    def _get_dom_extract_js(self) -> str | None:
        return self.DOM_EXTRACT_JS

    def _init_signals(self):
        self.web_view.connect("create", self._on_create_window)
        self.web_view.connect("decide-policy", self._on_decide_policy)
        self.web_view.connect("notify::title", self._on_title_changed)
        self.web_view.connect("load-changed", self._on_load_changed)
        self.web_view.connect("load-failed", self._on_load_failed)
        self.web_view.connect("web-process-terminated", self._on_web_process_terminated)

    def _on_load_changed(self, web_view, load_event):
        if load_event == WebKit.LoadEvent.FINISHED and self._get_dom_extract_js():
            self._evaluate_dom_once()

    def _evaluate_dom_once(self):
        extract_js = self._get_dom_extract_js()
        if not self.web_view or not extract_js:
            return
        try:
            self.web_view.evaluate_javascript(
                extract_js,
                -1,
                None,
                None,
                None,
                self._on_dom_evaluated_once,
                None,
            )
        except Exception:
            pass

    def _on_dom_evaluated_once(self, web_view, result, user_data=None):
        try:
            js_val = web_view.evaluate_javascript_finish(result)
            self._dispatch_js_value(js_val)
        except Exception:
            pass

    def _on_script_message_received(self, ucm, js_val):
        self._dispatch_js_value(js_val)

    def _dispatch_js_value(self, js_val):
        if not js_val:
            return
        try:
            if js_val.is_number():
                self._on_dom_payload(int(js_val.to_double()))
            elif js_val.is_string():
                raw = js_val.to_string()
                try:
                    parsed = json.loads(raw)
                except Exception:
                    parsed = raw
                self._on_dom_payload(parsed)
        except Exception as e:
            print(f"{self.SUBAPP_NAME}: DOM payload error: {e}", flush=True)

    def _on_dom_payload(self, payload):
        """Hook for subclasses to process extracted DOM state."""
        pass

    def _get_target_url(self) -> str:
        return self.DEFAULT_URL

    def load_initial_url(self):
        target_url = self._get_target_url()
        print(f"{self.SUBAPP_NAME}: loading {target_url}", flush=True)
        self.web_view.load_uri(target_url)

    def reload(self):
        if getattr(self, "web_view", None):
            print(f"{self.SUBAPP_NAME}: reloading {self.DEFAULT_URL}", flush=True)
            self.web_view.load_uri(self.DEFAULT_URL)

    def cleanup(self):
        if getattr(self, "user_content_manager", None):
            try:
                self.user_content_manager.remove_all_scripts()
                self.user_content_manager.remove_all_style_sheets()
                if self._get_dom_extract_js():
                    self.user_content_manager.unregister_script_message_handler("philotes", None)
            except Exception:
                pass
            self.user_content_manager = None

        if getattr(self, "web_view", None):
            try:
                self.web_view.stop_loading()
                self.web_view.load_uri("about:blank")
            except Exception:
                pass
            self.web_view = None

        if self.ipc_write_fd is not None:
            try:
                os.close(self.ipc_write_fd)
            except Exception:
                pass
            self.ipc_write_fd = None

    def get_widget(self):
        return self.web_view

    def _on_web_process_terminated(self, web_view, reason):
        print(f"{self.SUBAPP_NAME}: web process crashed (reason={reason}), reloading", flush=True)
        web_view.reload()

    def _on_load_failed(self, web_view, load_event, failing_uri, error):
        print(f"{self.SUBAPP_NAME}: load failed for {failing_uri}: {error.message}", flush=True)
        return False

    def _unwrap_redirect_uri(self, uri: str) -> str:
        try:
            parsed = urllib.parse.urlparse(uri)
            if parsed.hostname in ("www.google.com", "google.com") and parsed.path == "/url":
                qs = urllib.parse.parse_qs(parsed.query)
                target = (qs.get("q") or qs.get("url") or [None])[0]
                if target and target.startswith(("http://", "https://")):
                    return target
        except Exception:
            pass
        return uri

    def _open_uri_in_default_browser(self, uri: str):
        target_uri = self._unwrap_redirect_uri(uri)
        print(f"{self.SUBAPP_NAME}: opening external link in default browser ({target_uri})", flush=True)
        try:
            Gio.AppInfo.launch_default_for_uri(target_uri, None)
        except Exception:
            try:
                webbrowser.open(target_uri)
            except Exception as e:
                print(f"{self.SUBAPP_NAME}: failed to open external link ({target_uri}): {e}", flush=True)

    def _is_internal_uri(self, uri: str) -> bool:
        if not self.ALLOWED_INTERNAL_HOSTS:
            return False
        try:
            parsed = urllib.parse.urlparse(uri)
            host = (parsed.hostname or "").lower()
            if host in ("www.google.com", "google.com") and parsed.path == "/url":
                return False
            return any(host == allowed or host.endswith(f".{allowed}") for allowed in self.ALLOWED_INTERNAL_HOSTS)
        except Exception:
            return False

    def _on_decide_policy(self, web_view, decision, decision_type):
        if not self.OPEN_EXTERNAL_LINKS_IN_BROWSER:
            return False

        if decision_type == WebKit.PolicyDecisionType.NEW_WINDOW_ACTION:
            nav_action = decision.get_navigation_action()
            request = nav_action.get_request() if nav_action else None
            uri = request.get_uri() if request else None
            if uri and uri.startswith(("http://", "https://")):
                decision.ignore()
                self._open_uri_in_default_browser(uri)
                return True

        elif decision_type == WebKit.PolicyDecisionType.NAVIGATION_ACTION:
            nav_action = decision.get_navigation_action()
            if (
                nav_action
                and nav_action.get_navigation_type() == WebKit.NavigationType.LINK_CLICKED
                and nav_action.is_user_gesture()
            ):
                request = nav_action.get_request()
                uri = request.get_uri() if request else None
                if uri and uri.startswith(("http://", "https://")) and not self._is_internal_uri(uri):
                    decision.ignore()
                    self._open_uri_in_default_browser(uri)
                    return True

        return False

    def _on_create_window(self, web_view, navigation_action):
        request = navigation_action.get_request()
        uri = request.get_uri() if request else None
        if uri:
            if self.OPEN_EXTERNAL_LINKS_IN_BROWSER and uri.startswith(("http://", "https://")):
                self._open_uri_in_default_browser(uri)
            else:
                print(f"{self.SUBAPP_NAME}: redirecting popup to main view ({uri})", flush=True)
                web_view.load_uri(uri)
        return None

    def _parse_selected_title(self, raw_title: str) -> str | None:
        if not getattr(self, "TRACK_SELECTED_TITLE", True) or not raw_title:
            return None

        clean = re.sub(r"^\(\d+\)\s*", "", raw_title).strip()

        for suffix in getattr(self, "TITLE_SUFFIXES", ()):
            if clean.endswith(suffix):
                clean = clean[:-len(suffix)].strip()
                break

        for prefix in getattr(self, "TITLE_PREFIXES", ()):
            if clean.startswith(prefix):
                clean = clean[len(prefix):].strip()
                break

        if clean.lower() in getattr(self, "GENERIC_TITLES", ()):
            return None
        return clean if clean else None

    def _on_title_changed(self, web_view, param):
        pass

    def _send_ipc_msg(self, msg_dict: dict):
        if self.ipc_write_fd is not None:
            try:
                line = json.dumps(msg_dict) + "\n"
                os.write(self.ipc_write_fd, line.encode("utf-8"))
            except Exception as e:
                print(f"{self.SUBAPP_NAME}: IPC write error: {e}", flush=True)

    def _broadcast_status(self):
        self._send_ipc_msg({
            "type": "status_update",
            "app": self.APP_ID,
            "count": self.unread_count,
            "title": self.selected_title,
        })

    @classmethod
    def run_standalone(cls, ipc_write_fd=None):
        set_process_name(cls.SUBAPP_NAME)
        init_system_theme_sync()
        app_id = f"com.philotes.{cls.SUBAPP_NAME.replace('-', '_')}"
        app = Gtk.Application(application_id=app_id)

        def on_activate(gtk_app):
            subapp = cls(ipc_write_fd=ipc_write_fd)
            window = Gtk.ApplicationWindow(application=gtk_app, title=cls.SUBAPP_NAME)
            window.set_child(subapp.get_widget())
            window.set_default_size(900, 700)
            window.present()

        app.connect("activate", on_activate)
        app.run(None)


class GoogleSubApp(BaseSubApp):
    """
    Base class for Google Workspace / Google account sub-applications
    (Chat, Messages, Keep, Tasks). Standardizes Google ServiceLogin URLs,
    title parsing, and unread/title status updates.
    """

    PROVIDER = "google"
    USE_SERVICE_LOGIN: bool = True
    SERVICE_LOGIN_SERVICE: str | None = None
    ALWAYS_USE_SERVICE_LOGIN: bool = False

    TRACK_UNREAD_COUNT: bool = True
    TRACK_SELECTED_TITLE: bool = True

    TITLE_PREFIXES: tuple[str, ...] = ()
    TITLE_SUFFIXES: tuple[str, ...] = ()
    GENERIC_TITLES: frozenset[str] = frozenset({
        "google",
        "sign in - google accounts",
        "accounts",
    })

    def _get_target_url(self) -> str:
        if not self.USE_SERVICE_LOGIN:
            return self.DEFAULT_URL

        if self.username or self.ALWAYS_USE_SERVICE_LOGIN:
            params = []
            if self.SERVICE_LOGIN_SERVICE:
                params.append(f"service={self.SERVICE_LOGIN_SERVICE}")
            params.append(f"continue={self.DEFAULT_URL}")
            if self.username:
                params.append(f"Email={urllib.parse.quote(self.username)}")
            return f"https://accounts.google.com/ServiceLogin?{'&'.join(params)}"

        return self.DEFAULT_URL

    def _on_title_changed(self, web_view, param):
        if not self.TRACK_UNREAD_COUNT and not self.TRACK_SELECTED_TITLE:
            return

        title = web_view.get_title()
        if not title:
            return

        changed = False

        if self.TRACK_UNREAD_COUNT:
            match = re.search(r"^\((\d+)\)", title)
            if match:
                new_count = int(match.group(1))
                if new_count != self.unread_count:
                    self.unread_count = new_count
                    changed = True

        if self.TRACK_SELECTED_TITLE:
            new_title = self._parse_selected_title(title)
            if new_title != self.selected_title:
                self.selected_title = new_title
                changed = True

        if changed:
            print(
                f"{self.SUBAPP_NAME}: status updated (unread={self.unread_count}, title='{self.selected_title}')",
                flush=True,
            )
            self._broadcast_status()

    def _on_dom_payload(self, payload):
        changed = False

        if isinstance(payload, int):
            if self.TRACK_UNREAD_COUNT and payload != self.unread_count:
                self.unread_count = payload
                print(f"{self.SUBAPP_NAME}: unread count updated -> {self.unread_count}", flush=True)
                changed = True
        elif isinstance(payload, dict):
            if self.TRACK_UNREAD_COUNT and payload.get("hasList", True):
                new_count = int(payload.get("unreadCount", self.unread_count))
                if new_count != self.unread_count:
                    self.unread_count = new_count
                    print(f"{self.SUBAPP_NAME}: unread count updated -> {self.unread_count}", flush=True)
                    changed = True

            if self.TRACK_SELECTED_TITLE and "title" in payload:
                clean = self._parse_selected_title(payload.get("title", ""))
                if clean != self.selected_title:
                    self.selected_title = clean
                    print(
                        f"{self.SUBAPP_NAME}: active conversation title updated -> '{self.selected_title}'",
                        flush=True,
                    )
                    changed = True

        if changed:
            self._broadcast_status()


class NYTimesSubApp(BaseSubApp):
    """
    Base class for New York Times sub-applications (Wordle, Connections,
    Strands, Spelling Bee, Crossword, etc.) sharing the 'nytimes' service pool.
    Standardizes non-destructive ad-blocking CSS, subscription/login URI guards,
    daily puzzle completion tracking via localStorage, and title parsing.
    """

    PROVIDER = "nytimes"
    ENABLE_MEDIA_STREAM: bool = False
    USER_STYLESHEETS: tuple[str, ...] = (NYTIMES_AD_BLOCK_CSS,)

    GAME_STATE_STORAGE_KEY: str | None = None
    TRACK_COMPLETION: bool = True
    TRACK_SELECTED_TITLE: bool = True

    TITLE_PREFIXES: tuple[str, ...] = ()
    TITLE_SUFFIXES: tuple[str, ...] = (
        " - The New York Times",
        " — The New York Times",
        " | The New York Times",
        " - NYTimes.com",
    )
    GENERIC_TITLES: frozenset[str] = frozenset({
        "the new york times",
        "new york times",
        "nytimes",
        "games",
        "new york times games",
        "nyt games",
    })

    PAYWALL_URI_TOKENS: tuple[str, ...] = ("subscription", "subscribe", "paywall")
    LOGIN_URI_TOKENS: tuple[str, ...] = ("login", "accounts.nytimes.com", "myaccount.nytimes.com/auth")

    def _init_state(self, ipc_write_fd, profile_id, username):
        super()._init_state(ipc_write_fd, profile_id, username)
        self.completed = None

    def _get_dom_extract_js(self) -> str | None:
        if not self.TRACK_COMPLETION:
            return None
        if self.DOM_EXTRACT_JS:
            return self.DOM_EXTRACT_JS
        if self.GAME_STATE_STORAGE_KEY:
            return build_nytimes_game_status_js(self.GAME_STATE_STORAGE_KEY)
        return None

    def _init_signals(self):
        super()._init_signals()
        self.web_view.connect("notify::uri", self._on_uri_changed)

    def _broadcast_status(self):
        msg = {
            "type": "status_update",
            "app": self.APP_ID,
            "title": self.selected_title,
        }
        if self.TRACK_COMPLETION and self.completed is not None:
            msg["completed"] = self.completed
        self._send_ipc_msg(msg)

    def _on_dom_payload(self, payload):
        if not self.TRACK_COMPLETION or not isinstance(payload, dict):
            return
        is_completed = bool(payload.get("completed", False))
        if is_completed != self.completed:
            self.completed = is_completed
            print(f"{self.SUBAPP_NAME}: completion status updated -> {self.completed}", flush=True)
            self._broadcast_status()

    def _on_uri_changed(self, web_view, param):
        uri = web_view.get_uri()
        if not uri:
            return
        uri_lower = uri.lower()
        if any(token in uri_lower for token in self.PAYWALL_URI_TOKENS):
            print(f"{self.SUBAPP_NAME}: paywall/subscription URL detected ({uri})", flush=True)
            self._send_ipc_msg({
                "type": "auth_error",
                "app": self.APP_ID,
                "reason": "subscription_required",
            })
        elif any(token in uri_lower for token in self.LOGIN_URI_TOKENS):
            print(f"{self.SUBAPP_NAME}: login URL detected ({uri})", flush=True)
            self._send_ipc_msg({
                "type": "auth_error",
                "app": self.APP_ID,
                "reason": "no_auth_card",
            })

    def _on_title_changed(self, web_view, param):
        if not self.TRACK_SELECTED_TITLE:
            return
        title = web_view.get_title()
        if not title:
            return
        new_title = self._parse_selected_title(title)
        if new_title != self.selected_title:
            self.selected_title = new_title
            self._broadcast_status()
