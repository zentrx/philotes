from philotes.config import SUBAPP_TASKS_NAME
from philotes.subapps.base import GoogleSubApp


class PhiloTasksApp(GoogleSubApp):
    APP_ID = "tasks"
    SUBAPP_NAME = SUBAPP_TASKS_NAME
    DEFAULT_URL = "https://tasks.google.com/u/0/"
    TRACK_UNREAD_COUNT = False
    TRACK_SELECTED_TITLE = False

    def load_google_tasks(self):
        """Backward-compatibility alias for load_initial_url."""
        self.load_initial_url()


def run_philo_tasks_subprocess(ipc_write_fd=None):
    PhiloTasksApp.run_standalone(ipc_write_fd)


if __name__ == "__main__":
    run_philo_tasks_subprocess()
