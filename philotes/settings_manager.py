import json
import sys
from pathlib import Path
from philotes.config import (
    CONFIG_DIR,
    ICON_HICOLOR_CHAT,
    ICON_GREYSCALE_CHAT,
    ICON_HICOLOR_MSGS,
    ICON_GREYSCALE_MSGS,
    ICON_HICOLOR_TASKS,
    ICON_GREYSCALE_TASKS,
    ICON_HICOLOR_KEEP,
    ICON_GREYSCALE_KEEP,
    ICON_HICOLOR_WORDLE,
    ICON_GREYSCALE_WORDLE,
)
from philotes.account_manager import AccountManager

SETTINGS_FILE = CONFIG_DIR / "settings.json"

TAB_METADATA = {
    "chat": {
        "id": "chat",
        "name": "Google Chat",
        "short_name": "Chat",
        "provider": "google",
        "icon_active": ICON_HICOLOR_CHAT,
        "icon_inactive": ICON_GREYSCALE_CHAT,
        "badge_style": "count",
        "has_unread": True,
    },
    "msgs": {
        "id": "msgs",
        "name": "Google Messages",
        "short_name": "Messages",
        "provider": "google",
        "icon_active": ICON_HICOLOR_MSGS,
        "icon_inactive": ICON_GREYSCALE_MSGS,
        "badge_style": "count",
        "has_unread": True,
    },
    "tasks": {
        "id": "tasks",
        "name": "Google Tasks",
        "short_name": "Tasks",
        "provider": "google",
        "icon_active": ICON_HICOLOR_TASKS,
        "icon_inactive": ICON_GREYSCALE_TASKS,
        "badge_style": None,
        "has_unread": False,
    },
    "keep": {
        "id": "keep",
        "name": "Google Keep",
        "short_name": "Keep",
        "provider": "google",
        "icon_active": ICON_HICOLOR_KEEP,
        "icon_inactive": ICON_GREYSCALE_KEEP,
        "badge_style": None,
        "has_unread": False,
    },
    "wordle": {
        "id": "wordle",
        "name": "Wordle & NYT Games",
        "short_name": "Wordle",
        "provider": "nytimes",
        "icon_active": ICON_HICOLOR_WORDLE,
        "icon_inactive": ICON_GREYSCALE_WORDLE,
        "badge_style": "dot",
        "fallback_icon": "wayland",
        "has_unread": False,
    },
}

DEFAULT_TAB_ORDER = list(TAB_METADATA.keys())
ALL_VALID_TABS = list(TAB_METADATA.keys())

SERVICE_POOLS = {
    "google": {
        "title": "Google Service Logins",
        "short_title": "Google",
        "description": (
            "GCP OAuth 2.0 PKCE authentication for Google Chat, Google Messages, "
            "Google Keep, Google Tasks, and Workspace services."
        ),
        "tabs_description": "Toggle background memory mounting for individual Google services.",
        "cards_title": "Google Auth Cards",
        "cards_description": "Active card is illuminated. Exactly one card is active per provider pool.",
        "add_button_label": "+ Add Google Auth Card",
        "tabs": [tid for tid, meta in TAB_METADATA.items() if meta.get("provider") == "google"],
    },
    "nytimes": {
        "title": "New York Times Service Logins",
        "short_title": "NYTimes",
        "description": "Authentication & Subscription management for NYTimes Wordle and Games services.",
        "tabs_description": "Toggle background memory mounting for individual NYTimes services.",
        "cards_title": "NYTimes Auth Cards",
        "cards_description": "Manage New York Times authentication and Games subscription status.",
        "add_button_label": "+ Add NYTimes Auth Card",
        "tabs": [tid for tid, meta in TAB_METADATA.items() if meta.get("provider") == "nytimes"],
    },
}


class SettingsManager:
    """
    Central configuration and settings hub for Philotes.

    Coordinates:
      1. Application-wide preferences (settings.json), including top bar tab ordering.
      2. Service Pool / Auth Card identity management (accounts.json) via self.accounts.
    """
    _instance = None

    @classmethod
    def get_instance(cls):
        if cls._instance is None:
            cls._instance = cls()
        return cls._instance

    def __init__(self):
        self._settings = self._load_settings()
        self._portal_sub_id = None
        self._gsettings_interface = None
        self._init_theme_monitoring()

    @property
    def accounts(self) -> AccountManager:
        """Access the AccountManager sub-component for service pool & identity operations."""
        return AccountManager.get_instance()

    def _load_settings(self) -> dict:
        if SETTINGS_FILE.exists():
            try:
                with open(SETTINGS_FILE, "r", encoding="utf-8") as f:
                    data = json.load(f)
                    if isinstance(data, dict):
                        return data
            except Exception as e:
                sys.stderr.write(f"[Philotes SettingsManager] Error loading settings.json: {e}\n")
        return {}

    def _save_settings(self):
        try:
            with open(SETTINGS_FILE, "w", encoding="utf-8") as f:
                json.dump(self._settings, f, indent=2)
        except Exception as e:
            sys.stderr.write(f"[Philotes SettingsManager] Error saving settings.json: {e}\n")

    def _validate_tab_order(self, order) -> list:
        if not isinstance(order, list):
            return list(DEFAULT_TAB_ORDER)

        validated = []
        for tab_id in order:
            if tab_id in ALL_VALID_TABS and tab_id not in validated:
                validated.append(tab_id)

        for tab_id in DEFAULT_TAB_ORDER:
            if tab_id not in validated:
                validated.append(tab_id)

        return validated

    def get_tab_order(self) -> list:
        """
        Returns the sanitized and validated tab order.
        Guarantees all known valid tabs are present, filters unknown tabs,
        and avoids duplicate entries. Falls back to DEFAULT_TAB_ORDER if empty.
        """
        return self._validate_tab_order(self._settings.get("tab_order"))

    def set_tab_order(self, order: list):
        """
        Validates and saves the tab order to settings.json.
        """
        self._settings["tab_order"] = self._validate_tab_order(order)
        self._save_settings()

    def reset_tab_order(self) -> list:
        """
        Resets tab order to DEFAULT_TAB_ORDER and writes to disk.
        """
        self._settings["tab_order"] = list(DEFAULT_TAB_ORDER)
        self._save_settings()
        return list(DEFAULT_TAB_ORDER)

    def get_enabled_tabs(self) -> list:
        """
        Returns the list of currently enabled tab IDs.
        Defaults to all valid tabs if not explicitly configured in settings.json.
        """
        raw = self._settings.get("enabled_tabs")
        if isinstance(raw, list):
            return [t for t in raw if t in ALL_VALID_TABS]
        return list(ALL_VALID_TABS)

    def is_tab_enabled(self, tab_id: str) -> bool:
        """Check whether a specific tab is currently enabled."""
        return tab_id in self.get_enabled_tabs()

    def set_tab_enabled(self, tab_id: str, enabled: bool):
        """
        Enables or disables a specific tab and persists to settings.json.
        """
        if tab_id not in ALL_VALID_TABS:
            return
        enabled_tabs = self.get_enabled_tabs()
        if enabled and tab_id not in enabled_tabs:
            enabled_tabs.append(tab_id)
        elif not enabled and tab_id in enabled_tabs:
            enabled_tabs.remove(tab_id)
        self._settings["enabled_tabs"] = enabled_tabs
        self._save_settings()

    def get_system_double_click_time(self) -> int:
        """
        Reads the system mouse double-click interval (in milliseconds).
        Resolves via:
          1. D-Bus XDG Desktop Portal (org.freedesktop.portal.Settings)
          2. GSettings (org.gnome.desktop.peripherals.mouse:double-click)
          3. Gtk.Settings (gtk-double-click-time)
        Synchronizes resolved interval to Gtk.Settings:gtk-double-click-time.
        """
        import gi
        gi.require_version("Gtk", "4.0")
        from gi.repository import Gtk, Gio, GLib

        double_click_time = None

        # 1. Query D-Bus XDG Desktop Portal Settings
        try:
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            reply = bus.call_sync(
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                "Read",
                GLib.Variant("(ss)", ("org.gnome.desktop.peripherals.mouse", "double-click")),
                None,
                Gio.DBusCallFlags.NONE,
                500,
                None,
            )
            if reply:
                val = reply.unpack()[0]
                if isinstance(val, int) and val > 0:
                    double_click_time = val
        except Exception:
            pass

        # 2. Query GSettings
        if double_click_time is None:
            try:
                source = Gio.SettingsSchemaSource.get_default()
                if source and source.lookup("org.gnome.desktop.peripherals.mouse", False):
                    gsettings = Gio.Settings(schema="org.gnome.desktop.peripherals.mouse")
                    val = gsettings.get_int("double-click")
                    if val > 0:
                        double_click_time = val
            except Exception:
                pass

        # 3. Query Gtk.Settings
        if double_click_time is None:
            try:
                gtk_settings = Gtk.Settings.get_default()
                if gtk_settings:
                    val = gtk_settings.get_property("gtk-double-click-time")
                    if val and val > 0:
                        double_click_time = val
            except Exception:
                pass

        if double_click_time is None or double_click_time <= 0:
            double_click_time = 400

        # Synchronize to Gtk.Settings
        try:
            gtk_settings = Gtk.Settings.get_default()
            if gtk_settings:
                gtk_settings.set_property("gtk-double-click-time", double_click_time)
        except Exception:
            pass

        return double_click_time

    def get_system_color_scheme(self) -> str:
        """
        Reads the system color scheme preference.
        Resolves via:
          1. D-Bus XDG Desktop Portal (org.freedesktop.portal.Settings, org.freedesktop.appearance:color-scheme)
             0 = No preference / default
             1 = Prefer dark
             2 = Prefer light
          2. GSettings (org.gnome.desktop.interface:color-scheme)
             'prefer-dark', 'prefer-light', 'default'
        Returns:
          'dark', 'light', or 'default'
        """
        import gi
        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib

        # 1. Query D-Bus XDG Desktop Portal Settings
        try:
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            reply = bus.call_sync(
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                "Read",
                GLib.Variant("(ss)", ("org.freedesktop.appearance", "color-scheme")),
                None,
                Gio.DBusCallFlags.NONE,
                500,
                None,
            )
            if reply:
                val = reply.unpack()[0]
                if val == 1:
                    return "dark"
                elif val == 2:
                    return "light"
        except Exception:
            pass

        # 2. Query GSettings
        try:
            source = Gio.SettingsSchemaSource.get_default()
            if source and source.lookup("org.gnome.desktop.interface", False):
                gsettings = Gio.Settings(schema="org.gnome.desktop.interface")
                val = gsettings.get_string("color-scheme")
                if val == "prefer-dark":
                    return "dark"
                elif val == "prefer-light":
                    return "light"
        except Exception:
            pass

        return "default"

    def is_system_dark_theme(self) -> bool:
        """
        Determines whether dark theme should be enforced.
        Returns False only if the user explicitly prefers light mode.
        Defaults to True (matching Philotes dark slate design).
        """
        return self.get_system_color_scheme() != "light"

    def sync_system_theme_to_gtk(self) -> bool:
        """
        Resolves the system color scheme and synchronizes it to
        Gtk.Settings:gtk-application-prefer-dark-theme.
        WebKitGTK automatically picks this up for @media (prefers-color-scheme: dark).
        """
        import gi
        gi.require_version("Gtk", "4.0")
        from gi.repository import Gtk

        is_dark = self.is_system_dark_theme()
        try:
            gtk_settings = Gtk.Settings.get_default()
            if gtk_settings:
                gtk_settings.set_property("gtk-application-prefer-dark-theme", is_dark)
        except Exception as e:
            sys.stderr.write(f"[Philotes SettingsManager] Warning syncing theme: {e}\n")
        return is_dark

    def _init_theme_monitoring(self):
        """Sets up D-Bus portal and GSettings dynamic signal monitoring for color scheme changes."""
        import gi
        gi.require_version("Gio", "2.0")
        from gi.repository import Gio
        try:
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            self._portal_sub_id = bus.signal_subscribe(
                "org.freedesktop.portal.Desktop",
                "org.freedesktop.portal.Settings",
                "SettingChanged",
                "/org/freedesktop/portal/desktop",
                None,
                Gio.DBusSignalFlags.NONE,
                self._on_portal_setting_changed,
                None,
            )
        except Exception as e:
            sys.stderr.write(f"[Philotes SettingsManager] Portal signal subscription failed: {e}\n")

        try:
            source = Gio.SettingsSchemaSource.get_default()
            if source and source.lookup("org.gnome.desktop.interface", False):
                self._gsettings_interface = Gio.Settings(schema="org.gnome.desktop.interface")
                self._gsettings_interface.connect("changed::color-scheme", lambda s, k: self.sync_system_theme_to_gtk())
        except Exception:
            pass

    def _on_portal_setting_changed(self, connection, sender_name, object_path, interface_name, signal_name, parameters, user_data=None):
        try:
            if parameters:
                unpacked = parameters.unpack()
                if len(unpacked) >= 2 and unpacked[0] == "org.freedesktop.appearance" and unpacked[1] == "color-scheme":
                    self.sync_system_theme_to_gtk()
        except Exception:
            pass


def init_system_theme_sync() -> bool:
    """Convenience helper for main app and subprocesses to synchronize GTK with system theme."""
    return SettingsManager.get_instance().sync_system_theme_to_gtk()
