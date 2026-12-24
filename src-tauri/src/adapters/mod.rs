pub mod google_calendar;
pub mod google_chat;
pub mod google_keep;
pub mod google_messages;
pub mod google_tasks;
pub mod nytimes_connections;
pub mod nytimes_connections_archive;
pub mod nytimes_wordle;
pub mod nytimes_wordle_archive;

use crate::session_broker::ProviderId;
use serde::{Deserialize, Serialize};

/// Badge presentation style declared by a tool adapter.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BadgeStyle {
    Count,
    Dot,
    None,
}

/// Static descriptor for an implemented tool adapter slice.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolDescriptor {
    pub id: String,
    pub display_name: String,
    pub short_name: String,
    pub process_name: String,
    pub webview_label: String,
    pub provider: ProviderId,
    pub badge_style: BadgeStyle,
    pub supports_notifications: bool,
}

/// Runtime navigation decision for a tool adapter's webview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationDisposition {
    AllowInternal,
    OpenExternal(url::Url),
    Block,
}

/// Returns descriptors for currently implemented tool adapter slices.
///
/// Registered slices are added one at a time without premature unification.
pub fn registered_tools() -> Vec<ToolDescriptor> {
    vec![
        google_chat::descriptor(),
        google_messages::descriptor(),
        google_keep::descriptor(),
        google_tasks::descriptor(),
        google_calendar::descriptor(),
        nytimes_wordle::descriptor(),
        nytimes_wordle_archive::descriptor(),
        nytimes_connections::descriptor(),
        nytimes_connections_archive::descriptor(),
    ]
}
