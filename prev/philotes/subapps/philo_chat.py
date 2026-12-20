from philotes.config import SUBAPP_CHAT_NAME
from philotes.subapps.base import GoogleSubApp

CHAT_UNREAD_DOM_JS = """
(function() {
    let groupCounts = new Map();

    // 1. Check all conversation/space items marked with data-is-unread="true"
    let unreadEls = document.querySelectorAll('[data-is-unread="true"]');
    for (let i = 0; i < unreadEls.length; i++) {
        let el = unreadEls[i];
        let groupId = el.getAttribute('data-group-id') || el.id || ('idx_' + i);
        let itemCount = 1;
        let badgeSpans = el.querySelectorAll('span[aria-hidden="true"]:not([data-absolute-timestamp])');
        for (let j = 0; j < badgeSpans.length; j++) {
            let txt = (badgeSpans[j].textContent || '').trim();
            if (/^\\d+\\+?$/.test(txt)) {
                let parsed = parseInt(txt, 10);
                if (!isNaN(parsed) && parsed > itemCount) {
                    itemCount = parsed;
                }
            }
        }
        let prev = groupCounts.get(groupId) || 0;
        if (itemCount > prev) {
            groupCounts.set(groupId, itemCount);
        }
    }

    // 2. Also check any [data-group-id] container with a numeric .SaMfhe badge
    let badgeNodes = document.querySelectorAll('[data-group-id] span.SaMfhe[aria-hidden="true"]:not([data-absolute-timestamp])');
    for (let i = 0; i < badgeNodes.length; i++) {
        let badgeEl = badgeNodes[i];
        let txt = (badgeEl.textContent || '').trim();
        if (/^\\d+\\+?$/.test(txt)) {
            let parsed = parseInt(txt, 10);
            if (!isNaN(parsed) && parsed > 0) {
                let parentGroup = badgeEl.closest('[data-group-id]');
                let groupId = parentGroup ? parentGroup.getAttribute('data-group-id') : ('badge_' + i);
                let prev = groupCounts.get(groupId) || 0;
                if (parsed > prev) {
                    groupCounts.set(groupId, parsed);
                }
            }
        }
    }

    let total = 0;
    groupCounts.forEach(function(val) {
        total += val;
    });
    return total;
})()
"""


class PhiloChatApp(GoogleSubApp):
    APP_ID = "chat"
    SUBAPP_NAME = SUBAPP_CHAT_NAME
    DEFAULT_URL = "https://chat.google.com/"
    SERVICE_LOGIN_SERVICE = "mail"
    ALWAYS_USE_SERVICE_LOGIN = True
    DISABLE_CSS_SCROLL_ANCHORING = True
    OPEN_EXTERNAL_LINKS_IN_BROWSER = True
    ALLOWED_INTERNAL_HOSTS = ("chat.google.com", "accounts.google.com")

    TITLE_SUFFIXES = (" - Google Chat", " - Chat")
    TITLE_PREFIXES = ("Google Chat - ", "Chat - ")
    GENERIC_TITLES = GoogleSubApp.GENERIC_TITLES | {"google chat", "chat"}

    DOM_EXTRACT_JS = CHAT_UNREAD_DOM_JS

    def load_google_chat(self):
        """Backward-compatibility alias for load_initial_url."""
        self.load_initial_url()


def run_philo_chat_subprocess(ipc_write_fd=None):
    PhiloChatApp.run_standalone(ipc_write_fd)


if __name__ == "__main__":
    run_philo_chat_subprocess()
