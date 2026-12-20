from philotes.config import SUBAPP_WORDLE_NAME
from philotes.subapps.base import (
    NYTimesSubApp,
    NYTIMES_AD_BLOCK_CSS,
    build_nytimes_game_status_js,
)

WORDLE_URL = "https://www.nytimes.com/games/wordle/index.html"
AD_BLOCK_CSS = NYTIMES_AD_BLOCK_CSS
CHECK_WORDLE_STATUS_JS = build_nytimes_game_status_js("games-state-wordle")


class PhiloWordleApp(NYTimesSubApp):
    APP_ID = "wordle"
    SUBAPP_NAME = SUBAPP_WORDLE_NAME
    DEFAULT_URL = WORDLE_URL
    GAME_STATE_STORAGE_KEY = "games-state-wordle"

    GENERIC_TITLES = NYTimesSubApp.GENERIC_TITLES | {"wordle"}

    @property
    def wordle_completed(self):
        """Backward-compatibility alias for completed."""
        return self.completed

    @wordle_completed.setter
    def wordle_completed(self, value):
        self.completed = value

    def load_wordle(self):
        """Backward-compatibility alias for load_initial_url."""
        self.load_initial_url()


def run_philo_wordle_subprocess(ipc_write_fd=None):
    PhiloWordleApp.run_standalone(ipc_write_fd)


if __name__ == "__main__":
    run_philo_wordle_subprocess()
