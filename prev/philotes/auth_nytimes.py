import sys
import os
import re
import json
import time
import urllib.parse
import gi

gi.require_version("Gtk", "4.0")
gi.require_version("WebKit", "6.0")
from gi.repository import Gtk, WebKit, GLib
from philotes.session_manager import SessionManager
from philotes.config import CONFIG_DIR, USER_AGENT

NYTIMES_LOGIN_URL = "https://myaccount.nytimes.com/auth/login?redirect_uri=https%3A%2F%2Fwww.nytimes.com%2Faccount"
NYTIMES_GRAPHQL_URL = "https://samizdat-graphql.nytimes.com/graphql/v2"
NYTIMES_GRAPHQL_TOKEN = (
    "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAs+/oUCTBmD/cLdmcecrnBMHiU/pxQCn2DDyaPKUOXxi4"
    "p0uUSZQzsuq1pJ1m5z1i0YGPd1U1OeGHAChWtqoxC7bFMCXcwnE1oyui9G1uobgpm1GdhtwkR7ta7akVTcsF8zxi"
    "Xx7DNXIPd2nIJFH83rmkZueKrC4JVaNzjvD+Z03piLn5bHWU6+w+rA+kyJtGgZNTXKyPh6EC6o5N+rknNMG5+CdT"
    "q35p8f99WjFawSvYgP9V64kgckbTbtdJ6YhVP58TnuYgr12urtwnIqWP9KSJ1e5vmgf3tunMqWNm6+AnsqNj8mCL"
    "dCuc5cEB74CwUeQcP2HQQmbCddBy2y0mEwIDAQAB"
)

USER_QUERY_GQL = """query UserQuery {
  user {
    __typename
    profile {
      displayName
      email
      givenName
      familyName
    }
    userInfo {
      regiId
      entitlements
    }
    subscriptionDetails {
      bundleType
      status
      hasActiveEntitlements
      entitlements
      subscriptionName
      subscriptionProducts
      subscriptionLabels
    }
  }
}"""

FETCH_USER_QUERY_JS = f"""
const cfg = (window.__preloadedData && window.__preloadedData.config) || {{}};
const url = cfg.gqlUrlClient || {json.dumps(NYTIMES_GRAPHQL_URL)};
const baseHeaders = cfg.gqlRequestHeaders || {{
    "nyt-app-type": "project-vi",
    "nyt-app-version": "0.0.5",
    "nyt-token": {json.dumps(NYTIMES_GRAPHQL_TOKEN)}
}};
const resp = await fetch(url, {{
    method: "POST",
    credentials: "include",
    headers: Object.assign({{
        "Content-Type": "application/json",
        "Accept": "application/json"
    }}, baseHeaders),
    body: JSON.stringify({{
        operationName: "UserQuery",
        variables: {{}},
        query: {json.dumps(USER_QUERY_GQL)}
    }})
}});
const payload = await resp.json();
return JSON.stringify(payload);
"""


def parse_nytimes_user_response(resp_data: dict) -> dict | None:
    """
    Parses the NYTimes samizdat-graphql UserQuery response into user profile and subscription fields.
    Returns None if the session is unauthenticated (profile is null).
    """
    if not isinstance(resp_data, dict):
        return None

    user = (resp_data.get("data") or {}).get("user")
    if not isinstance(user, dict):
        return None

    profile = user.get("profile")
    user_info = user.get("userInfo") or {}
    if not isinstance(profile, dict):
        return None

    email = profile.get("email")
    if not email:
        return None

    given_name = (profile.get("givenName") or "").strip()
    family_name = (profile.get("familyName") or "").strip()
    full_name = f"{given_name} {family_name}".strip()
    display_name = full_name or profile.get("displayName") or email

    entitlements = user_info.get("entitlements") or []
    sub_details = user.get("subscriptionDetails") or []

    subscribed = ("XWD" in entitlements) or ("AAA" in entitlements)
    if not subscribed and isinstance(sub_details, list):
        for sub in sub_details:
            if isinstance(sub, dict) and sub.get("hasActiveEntitlements") is True:
                products = sub.get("subscriptionProducts") or []
                sub_ents = sub.get("entitlements") or []
                if "GAMES" in products or "XWD" in sub_ents or "AAA" in sub_ents:
                    subscribed = True
                    break

    return {
        "username": email,
        "display_name": display_name,
        "regi_id": user_info.get("regiId"),
        "subscribed": subscribed,
    }


class NYTimesLoginWindow(Gtk.Window):
    def __init__(self, parent_window=None, on_success_cb=None):
        super().__init__(title="New York Times Login")
        self.set_default_size(560, 720)
        self.set_transient_for(parent_window)
        self.set_modal(True)
        self.on_success_cb = on_success_cb
        self.auth_completed = False

        self.card_id = f"nytimes_{int(time.time() * 1000)}"
        self.profile_dir_name = f"nytimes-{self.card_id}"
        self.network_session = SessionManager.get_instance().get_network_session(
            provider="nytimes",
            profile_id=self.profile_dir_name,
        )

        main_vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=0)

        # Header Info & Action Bar
        info_bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
        info_bar.set_margin_start(12)
        info_bar.set_margin_end(12)
        info_bar.set_margin_top(8)
        info_bar.set_margin_bottom(8)

        info_label = Gtk.Label(label="Log in to your NYTimes account below:")
        info_label.set_hexpand(True)
        info_label.set_halign(Gtk.Align.START)

        self.complete_btn = Gtk.Button(label="Complete Login ✓")
        self.complete_btn.add_css_class("add-account-btn")
        self.complete_btn.connect("clicked", lambda w: self._check_authentication(force=True))

        cancel_btn = Gtk.Button(label="Cancel")
        cancel_btn.connect("clicked", lambda w: self.close())

        info_bar.append(info_label)
        info_bar.append(self.complete_btn)
        info_bar.append(cancel_btn)
        main_vbox.append(info_bar)

        # Status Notification Line
        self.status_label = Gtk.Label(label="Please enter your email and password on the NYTimes page.")
        self.status_label.add_css_class("section-desc")
        self.status_label.set_margin_start(12)
        self.status_label.set_margin_bottom(6)
        self.status_label.set_halign(Gtk.Align.START)
        main_vbox.append(self.status_label)

        # WebKit WebView
        self.settings = WebKit.Settings()
        self.settings.set_user_agent(USER_AGENT)
        self.settings.set_enable_javascript(True)
        self.settings.set_enable_html5_local_storage(True)
        self.settings.set_hardware_acceleration_policy(WebKit.HardwareAccelerationPolicy.ALWAYS)

        self.web_view = WebKit.WebView(network_session=self.network_session)
        self.web_view.set_settings(self.settings)
        self.web_view.set_hexpand(True)
        self.web_view.set_vexpand(True)

        self.web_view.connect("load-changed", self._on_load_changed)
        self.web_view.connect("notify::uri", self._on_uri_changed)

        main_vbox.append(self.web_view)
        self.set_child(main_vbox)

        self.web_view.load_uri(NYTIMES_LOGIN_URL)

    def _on_uri_changed(self, web_view, param):
        uri = web_view.get_uri()
        if not uri or self.auth_completed:
            return
        
        # Only attempt auto-check if user navigated away from /auth/ to main NYTimes or Games site
        if "nytimes.com" in uri and "/auth/" not in uri:
            GLib.timeout_add(1000, self._check_authentication)

    def _on_load_changed(self, web_view, load_event):
        if load_event == WebKit.LoadEvent.FINISHED and not self.auth_completed:
            uri = web_view.get_uri() or ""
            if "nytimes.com" in uri and "/auth/" not in uri:
                self._check_authentication()

    def _check_authentication(self, force=False):
        if self.auth_completed:
            return False

        def on_js_finished(web_view, result):
            try:
                val = web_view.call_async_javascript_function_finish(result)
                if not val:
                    if force:
                        self.status_label.set_text("Unable to retrieve NYTimes account profile yet. Please log in first.")
                    return

                resp_data = json.loads(val.to_string())
                user_data = parse_nytimes_user_response(resp_data)

                if user_data:
                    self.auth_completed = True
                    user_data["profile_dir"] = self.profile_dir_name
                    if self.on_success_cb:
                        self.on_success_cb(user_data)
                    self.close()
                elif force:
                    self.status_label.set_text("Login not completed yet. Please finish entering your credentials.")
            except Exception as e:
                sys.stderr.write(f"[NYTimes Auth] UserQuery evaluation error: {e}\n")
                if force:
                    self.status_label.set_text("Could not verify NYTimes session yet. Please wait for the page to finish loading.")

        self.web_view.call_async_javascript_function(
            FETCH_USER_QUERY_JS,
            -1,
            None,
            None,
            None,
            None,
            on_js_finished,
        )
        return False
