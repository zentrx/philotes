from philotes.subapps.base import BaseSubApp, GoogleSubApp, NYTimesSubApp
from philotes.subapps.philo_chat import PhiloChatApp
from philotes.subapps.philo_msgs import PhiloMsgsApp
from philotes.subapps.philo_keep import PhiloKeepApp
from philotes.subapps.philo_tasks import PhiloTasksApp
from philotes.subapps.philo_wordle import PhiloWordleApp

SUBAPP_CLASSES = {
    "chat": PhiloChatApp,
    "msgs": PhiloMsgsApp,
    "tasks": PhiloTasksApp,
    "keep": PhiloKeepApp,
    "wordle": PhiloWordleApp,
}

__all__ = [
    "BaseSubApp",
    "GoogleSubApp",
    "NYTimesSubApp",
    "PhiloChatApp",
    "PhiloMsgsApp",
    "PhiloKeepApp",
    "PhiloTasksApp",
    "PhiloWordleApp",
    "SUBAPP_CLASSES",
]
