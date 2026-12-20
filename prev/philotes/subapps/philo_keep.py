from philotes.config import SUBAPP_KEEP_NAME
from philotes.subapps.base import GoogleSubApp


class PhiloKeepApp(GoogleSubApp):
    APP_ID = "keep"
    SUBAPP_NAME = SUBAPP_KEEP_NAME
    DEFAULT_URL = "https://keep.google.com/u/0/"
    TRACK_UNREAD_COUNT = False
    TRACK_SELECTED_TITLE = False

    def load_google_keep(self):
        """Backward-compatibility alias for load_initial_url."""
        self.load_initial_url()


def run_philo_keep_subprocess(ipc_write_fd=None):
    PhiloKeepApp.run_standalone(ipc_write_fd)


if __name__ == "__main__":
    run_philo_keep_subprocess()
