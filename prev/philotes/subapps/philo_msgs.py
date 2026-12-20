from philotes.config import SUBAPP_MSGS_NAME
from philotes.subapps.base import GoogleSubApp

MSGS_STATUS_DOM_JS = """
(function() {
    // A. Count unread conversations via structural data-e2e-is-unread attribute
    let allConvItems = document.querySelectorAll('[data-e2e-is-unread]');
    let hasList = allConvItems.length > 0;
    let unreadEls = document.querySelectorAll('[data-e2e-is-unread="true"]');
    let unreadHrefs = new Set();
    for (let i = 0; i < unreadEls.length; i++) {
        let el = unreadEls[i];
        let key = el.getAttribute('href') || el.id || ('idx_' + i);
        unreadHrefs.add(key);
    }

    // B. Check active conversation title
    let activeTitle = "";
    // 1. Check selected conversation item's structural [data-e2e-conversation-name] first
    let selectedConv = document.querySelector(
        'a[data-e2e-conversation][aria-selected="true"], ' +
        'a[data-e2e-conversation].selected, ' +
        'mws-conversation-list-item[selected], ' +
        'mws-conversation-list-item[aria-selected="true"]'
    );
    if (selectedConv) {
        let nameNode = selectedConv.querySelector('[data-e2e-conversation-name]');
        if (nameNode) {
            let txt = (nameNode.textContent || '').trim();
            if (txt) {
                activeTitle = txt.split('\\n')[0].trim();
            }
        }
    }

    // 2. Fallback to conversation header in right pane
    if (!activeTitle) {
        let headerCandidates = document.querySelectorAll(
            'mws-conversation-header [data-e2e-header-title], ' +
            'mws-conversation-header .title, ' +
            'mws-conversation-header h1, ' +
            'mws-conversation-header [role="heading"], ' +
            'mws-conversation-header-container [role="heading"], ' +
            '[data-test-id="conversation-title"], ' +
            '.conversation-title'
        );
        for (let el of headerCandidates) {
            let txt = (el.innerText || el.textContent || '').trim();
            if (txt) {
                let firstLine = txt.split('\\n')[0].trim();
                if (firstLine && firstLine.length < 80) {
                    activeTitle = firstLine;
                    break;
                }
            }
        }
    }

    return JSON.stringify({
        hasList: hasList,
        unreadCount: unreadHrefs.size,
        title: activeTitle
    });
})()
"""


class PhiloMsgsApp(GoogleSubApp):
    APP_ID = "msgs"
    SUBAPP_NAME = SUBAPP_MSGS_NAME
    PROVIDER = "google"
    DEFAULT_URL = "https://messages.google.com/web"
    USE_SERVICE_LOGIN = False

    TITLE_SUFFIXES = (
        " - Google Messages for web: Conversations",
        ": Conversations",
        " - Google Messages for web",
        " - Messages for web",
        " - Messages",
        " - Google Messages",
    )
    GENERIC_TITLES = GoogleSubApp.GENERIC_TITLES | {
        "messages",
        "messages for web",
        "google messages",
        "google messages for web",
        "google messages for web: conversations",
        "conversations",
        "start chat",
    }

    DOM_EXTRACT_JS = MSGS_STATUS_DOM_JS

    def load_google_msgs(self):
        """Backward-compatibility alias for load_initial_url."""
        self.load_initial_url()


def run_philo_msgs_subprocess(ipc_write_fd=None):
    PhiloMsgsApp.run_standalone(ipc_write_fd)


if __name__ == "__main__":
    run_philo_msgs_subprocess()
