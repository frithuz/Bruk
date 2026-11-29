//! Notifications from modules: macOS notifications, and Inbox › Setup items that stay until the
//! module clears them.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, RwLock},
};

use factory_module_api::{
    AgentProviderId, ModuleError, ModuleId,
    services::{ActionTarget, Notification, NotificationService},
};

use crate::{lock, log::ActiveRedactors};

/// Where the host delivers notifications. The app implements it to post macOS notifications and
/// to refresh Inbox › Setup from [`ModuleHost::setup_items`](crate::ModuleHost::setup_items).
pub trait NotificationSink: Send + Sync {
    /// Shows `notification` as a macOS notification. Called when its
    /// [`show_system_notification`](Notification::show_system_notification) is set.
    fn show(&self, module_id: &ModuleId, notification: &Notification);

    /// The Inbox › Setup items changed.
    fn setup_items_changed(&self) {}
}

/// A problem a module asked people to fix, shown in Inbox › Setup until the module clears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupItem {
    pub module_id: ModuleId,
    pub notification: Notification,
}

/// Every module's Inbox › Setup items, and the sink notifications go to.
#[derive(Default)]
pub(crate) struct NotificationCenter {
    items: Mutex<BTreeMap<(ModuleId, String), Notification>>,
    sink: RwLock<Option<Arc<dyn NotificationSink>>>,
}

impl NotificationCenter {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn set_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        *self
            .sink
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sink;
    }

    fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
        self.sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn setup_items(&self) -> Vec<SetupItem> {
        lock(&self.items)
            .iter()
            .map(|((module_id, _), notification)| SetupItem {
                module_id: module_id.clone(),
                notification: notification.clone(),
            })
            .collect()
    }

    /// Drops every item `module_id` posted, when the module is shut down.
    pub(crate) fn clear_module(&self, module_id: &ModuleId) {
        let removed = {
            let mut items = lock(&self.items);
            let before = items.len();
            items.retain(|(module, _), _| module != module_id);
            before != items.len()
        };
        if removed && let Some(sink) = self.sink() {
            sink.setup_items_changed();
        }
    }

    fn post(&self, module_id: &ModuleId, notification: Notification) {
        let key = (module_id.clone(), notification.dedupe_key.clone());
        let changed = {
            let mut items = lock(&self.items);
            if notification.surface_in_inbox_setup {
                items.insert(key, notification.clone()) != Some(notification.clone())
            } else {
                items.remove(&key).is_some()
            }
        };
        let sink = self.sink();
        if let Some(sink) = &sink
            && notification.show_system_notification
        {
            sink.show(module_id, &notification);
        }
        if changed && let Some(sink) = &sink {
            sink.setup_items_changed();
        }
    }

    fn clear(&self, module_id: &ModuleId, dedupe_key: &str) {
        let removed = lock(&self.items)
            .remove(&(module_id.clone(), dedupe_key.to_owned()))
            .is_some();
        if removed && let Some(sink) = self.sink() {
            sink.setup_items_changed();
        }
    }
}

/// [`NotificationService`] for one module.
pub(crate) struct HostNotificationService {
    module_id: ModuleId,
    /// The agents the module contributes, which its notifications may link to.
    providers: BTreeSet<AgentProviderId>,
    center: Arc<NotificationCenter>,
    redactors: Arc<ActiveRedactors>,
}

impl HostNotificationService {
    pub(crate) fn new(
        module_id: ModuleId,
        providers: BTreeSet<AgentProviderId>,
        center: Arc<NotificationCenter>,
        redactors: Arc<ActiveRedactors>,
    ) -> Self {
        Self {
            module_id,
            providers,
            center,
            redactors,
        }
    }
}

impl NotificationService for HostNotificationService {
    fn notify(&self, mut notification: Notification) -> Result<(), ModuleError> {
        if notification.dedupe_key.trim().is_empty() {
            return Err(ModuleError::invalid_input(
                "a notification needs a dedupe key",
            ));
        }
        if notification.title.trim().is_empty() {
            return Err(ModuleError::invalid_input("a notification needs a title"));
        }
        if let Some(action) = &notification.action {
            match &action.target {
                ActionTarget::OpenAgentSettings { provider }
                    if !self.providers.contains(provider) =>
                {
                    return Err(ModuleError::invalid_input(format!(
                        "module `{}` can't link to the settings of `{provider}`, which it doesn't provide",
                        self.module_id
                    )));
                }
                ActionTarget::OpenUrl { url } if !url.starts_with("https://") => {
                    return Err(ModuleError::invalid_input(
                        "a notification can only link to an https:// URL",
                    ));
                }
                _ => {}
            }
        }
        notification.title = self.redactors.redact(&notification.title);
        notification.body = self.redactors.redact(&notification.body);
        self.center.post(&self.module_id, notification);
        Ok(())
    }

    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError> {
        self.center.clear(&self.module_id, dedupe_key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use factory_module_api::services::NotificationAction;
    use factory_secrets::SecretRedactor;

    use super::*;

    #[derive(Default)]
    struct CountingSink {
        shown: AtomicUsize,
        changed: AtomicUsize,
    }

    impl NotificationSink for CountingSink {
        fn show(&self, _module_id: &ModuleId, _notification: &Notification) {
            self.shown.fetch_add(1, Ordering::SeqCst);
        }

        fn setup_items_changed(&self) {
            self.changed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn service(
        center: &Arc<NotificationCenter>,
        redactors: Arc<ActiveRedactors>,
    ) -> HostNotificationService {
        HostNotificationService::new(
            ModuleId::from_static("bruk.codex"),
            [AgentProviderId::from_static("codex")]
                .into_iter()
                .collect(),
            center.clone(),
            redactors,
        )
    }

    #[test]
    fn setup_items_are_deduplicated_and_cleared() {
        let center = NotificationCenter::new();
        let sink = Arc::new(CountingSink::default());
        center.set_sink(Some(sink.clone()));
        let service = service(&center, ActiveRedactors::new());

        let node = Notification::new(
            "node",
            "Codex needs Node.js 20",
            "Install Node.js 20 or later.",
        )
        .with_inbox_setup(true);
        service.notify(node.clone()).unwrap();
        service
            .notify(node.with_system_notification(false))
            .unwrap();
        assert_eq!(center.setup_items().len(), 1);
        assert_eq!(sink.shown.load(Ordering::SeqCst), 1);

        service.clear("node").unwrap();
        assert!(center.setup_items().is_empty());
        assert_eq!(sink.changed.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn notifications_are_redacted_and_checked() {
        let center = NotificationCenter::new();
        let redactors = ActiveRedactors::new();
        let _lease = redactors.register(Arc::new(SecretRedactor::from_raw_pairs([(
            "KEY".to_owned(),
            "sk-secret-0123456789".to_owned(),
        )])));
        let service = service(&center, redactors);
        service
            .notify(
                Notification::new("k", "Bad key", "sk-secret-0123456789 was refused")
                    .with_inbox_setup(true),
            )
            .unwrap();
        assert!(
            !center.setup_items()[0]
                .notification
                .body
                .contains("sk-secret")
        );

        let foreign = Notification::new("x", "Fix it", "").with_action(NotificationAction::new(
            "Open",
            ActionTarget::OpenAgentSettings {
                provider: AgentProviderId::from_static("claude"),
            },
        ));
        assert!(service.notify(foreign).is_err());
        assert!(service.notify(Notification::new(" ", "t", "b")).is_err());
    }
}
