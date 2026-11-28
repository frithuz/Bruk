//! Telling people about something that needs them.

use serde::{Deserialize, Serialize};

use crate::{AgentProviderId, ModuleError, settings::NoticeTone};

/// Where a notification's button takes people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActionTarget {
    /// The settings page of one of the module's agents.
    OpenAgentSettings {
        provider: AgentProviderId,
    },
    OpenUrl {
        url: String,
    },
}

/// A button on a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NotificationAction {
    pub label: String,
    pub target: ActionTarget,
}

impl NotificationAction {
    pub fn new(label: impl Into<String>, target: ActionTarget) -> Self {
        Self {
            label: label.into(),
            target,
        }
    }
}

/// Something to tell people: a macOS notification, an Inbox › Setup item, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Notification {
    /// Posting again with the same key replaces the earlier notification;
    /// [`NotificationService::clear`] removes it. Keys are per module.
    pub dedupe_key: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tone: NoticeTone,
    /// Show a macOS notification. On by default.
    #[serde(default = "default_true")]
    pub show_system_notification: bool,
    /// Keep an item in Inbox › Setup until it is cleared, for problems people have to fix.
    #[serde(default)]
    pub surface_in_inbox_setup: bool,
    #[serde(default)]
    pub action: Option<NotificationAction>,
}

fn default_true() -> bool {
    true
}

impl Notification {
    pub fn new(
        dedupe_key: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            dedupe_key: dedupe_key.into(),
            title: title.into(),
            body: body.into(),
            tone: NoticeTone::Info,
            show_system_notification: true,
            surface_in_inbox_setup: false,
            action: None,
        }
    }
}

setters!(Notification {
    with_tone(tone): exact NoticeTone;
    with_system_notification(show_system_notification): exact bool;
    with_inbox_setup(surface_in_inbox_setup): exact bool;
    with_action(action): some_exact NotificationAction;
});

/// Posts and clears notifications. Requires
/// [`Capability::Notifications`](crate::Capability::Notifications).
pub trait NotificationService: Send + Sync {
    fn notify(&self, notification: Notification) -> Result<(), ModuleError>;

    /// Removes the notification posted with `dedupe_key`, if any, once its cause is fixed.
    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError>;
}
