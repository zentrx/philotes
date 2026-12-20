import os
from pathlib import Path

APP_NAME = "philotes"
SUBAPP_CHAT_NAME = "philo-chat"
SUBAPP_MSGS_NAME = "philo-msgs"
SUBAPP_WORDLE_NAME = "philo-wordle"
SUBAPP_KEEP_NAME = "philo-keep"
SUBAPP_TASKS_NAME = "philo-tasks"

USER_AGENT = (
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36"
)

BASE_DIR = Path(__file__).resolve().parent.parent

CONFIG_DIR = Path(os.path.expanduser("~/.config/philotes"))
CACHE_DIR = Path(os.path.expanduser("~/.cache/philotes"))

CONFIG_DIR.mkdir(parents=True, exist_ok=True)
CACHE_DIR.mkdir(parents=True, exist_ok=True)


def _resolve_asset_path(rel_path: str) -> Path:
    # 1. Workspace / relative to BASE_DIR
    local_path = BASE_DIR / rel_path
    if local_path.exists():
        return local_path
    # 2. Installed system paths (/opt/philotes, /usr/share/philotes)
    for prefix in [Path("/opt/philotes"), Path("/usr/share/philotes")]:
        sys_path = prefix / rel_path
        if sys_path.exists():
            return sys_path
    return local_path


def get_icon_pair(icon_filename: str) -> tuple[Path, Path]:
    """Return (hicolor_path, greyscale_path) for a given icon filename."""
    return (
        _resolve_asset_path(f"icons/hicolor/{icon_filename}"),
        _resolve_asset_path(f"icons/greyscale/{icon_filename}"),
    )


ICON_HICOLOR_CHAT, ICON_GREYSCALE_CHAT = get_icon_pair("chat.svg")
ICON_HICOLOR_MSGS, ICON_GREYSCALE_MSGS = get_icon_pair("messages.svg")
ICON_HICOLOR_WORDLE, ICON_GREYSCALE_WORDLE = get_icon_pair("wordle.svg")
ICON_HICOLOR_KEEP, ICON_GREYSCALE_KEEP = get_icon_pair("keep.svg")
ICON_HICOLOR_TASKS, ICON_GREYSCALE_TASKS = get_icon_pair("tasks.svg")
ICON_HICOLOR_PHILOTES, ICON_GREYSCALE_PHILOTES = get_icon_pair("philotes.svg")

THEME_CSS_PATH = _resolve_asset_path("styles/dark-sharp.css")
