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
/// Called on the thread the module posted from.
pub trait NotificationSink: Send + Sync {
    /// Shows `notification` as a macOS notification. Called once per key: the first time the
    /// module posts it with [`show_system_notification`](Notification::show_system_notification)
    /// set, and again only once the module has cleared it, people dismissed its Inbox › Setup
    /// item ([`ModuleHost::dismiss_setup_item`](crate::ModuleHost::dismiss_setup_item)), or the
    /// module was turned off.
    fn show(&self, module_id: &ModuleId, notification: &Notification);

    /// The Inbox › Setup items changed.
    fn setup_items_changed(&self) {}

    /// Re-discover stores on a worker after a registration or account change.
    fn secret_providers_changed(&self) {}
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
    posted: Mutex<Posted>,
    sink: RwLock<Option<Arc<dyn NotificationSink>>>,
}

/// What modules posted, by module and key.
#[derive(Default)]
struct Posted {
    items: BTreeMap<(ModuleId, String), Notification>,
    /// The keys shown as a macOS notification since they were last cleared.
    shown: BTreeSet<(ModuleId, String)>,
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

    pub(crate) fn secret_providers_changed(&self) {
        if let Some(sink) = self.sink() {
            sink.secret_providers_changed();
        }
    }

    fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
        self.sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn setup_items(&self) -> Vec<SetupItem> {
        lock(&self.posted)
            .items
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
            let mut posted = lock(&self.posted);
            posted.shown.retain(|(module, _)| module != module_id);
            let before = posted.items.len();
            posted.items.retain(|(module, _), _| module != module_id);
            before != posted.items.len()
        };
        if removed && let Some(sink) = self.sink() {
            sink.setup_items_changed();
        }
    }

    fn post(&self, module_id: &ModuleId, notification: Notification) {
        let key = (module_id.clone(), notification.dedupe_key.clone());
        let sink = self.sink();
        let (changed, show) = {
            let mut posted = lock(&self.posted);
            let changed = if notification.surface_in_inbox_setup {
                posted.items.insert(key.clone(), notification.clone()) != Some(notification.clone())
            } else {
                posted.items.remove(&key).is_some()
            };
            // Once per key: posting it again updates its item, without another notification.
            let show =
                sink.is_some() && notification.show_system_notification && posted.shown.insert(key);
            (changed, show)
        };
        if let Some(sink) = &sink {
            if show {
                sink.show(module_id, &notification);
            }
            if changed {
                sink.setup_items_changed();
            }
        }
    }

    /// Forgets what `module_id` posted with `dedupe_key`: its item goes, and posting it again
    /// shows a macOS notification again.
    pub(crate) fn clear(&self, module_id: &ModuleId, dedupe_key: &str) {
        let key = (module_id.clone(), dedupe_key.to_owned());
        let removed = {
            let mut posted = lock(&self.posted);
            posted.shown.remove(&key);
            posted.items.remove(&key).is_some()
        };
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
        notification.dedupe_key = self.redactors.redact(&notification.dedupe_key);
        if let Some(action) = &mut notification.action {
            action.label = self.redactors.redact(&action.label);
            // Never turn a credential-bearing link into a clickable URL.
            if let ActionTarget::OpenUrl { url } = &action.target
                && self.redactors.redact(url) != *url
            {
                notification.action = None;
            }
        }
        notification.title = self.redactors.redact(&notification.title);
        notification.body = self.redactors.redact(&notification.body);
        self.center.post(&self.module_id, notification);
        Ok(())
    }

    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError> {
        self.center
            .clear(&self.module_id, &self.redactors.redact(dedupe_key));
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
    fn a_key_shows_one_macos_notification_until_it_is_cleared() {
        let center = NotificationCenter::new();
        let sink = Arc::new(CountingSink::default());
        center.set_sink(Some(sink.clone()));
        let service = service(&center, ActiveRedactors::new());
        let shown = || sink.shown.load(Ordering::SeqCst);

        let key = Notification::new("key", "Codex needs a key", "Pick one.").with_inbox_setup(true);
        service.notify(key.clone()).unwrap();
        assert_eq!(shown(), 1);
        // Posted again, as each failing step does, it updates the item and shows nothing more.
        service
            .notify(
                Notification::new("key", "Codex needs a key", "Still none.").with_inbox_setup(true),
            )
            .unwrap();
        assert_eq!(shown(), 1);
        assert_eq!(center.setup_items().len(), 1);
        assert_eq!(center.setup_items()[0].notification.body, "Still none.");

        // Cleared, or dismissed in the Inbox, it shows again the next time it's posted.
        center.clear(&ModuleId::from_static("bruk.codex"), "key");
        assert!(center.setup_items().is_empty());
        service.notify(key.clone()).unwrap();
        assert_eq!(shown(), 2);

        // Turning the module off forgets it too.
        center.clear_module(&ModuleId::from_static("bruk.codex"));
        assert!(center.setup_items().is_empty());
        service.notify(key).unwrap();
        assert_eq!(shown(), 3);

        // A notification that isn't a Setup item shows once per key all the same.
        let done = Notification::new("installed", "Codex 0.173 is installed", "");
        service.notify(done.clone()).unwrap();
        service.notify(done).unwrap();
        assert_eq!(shown(), 4);
        assert_eq!(center.setup_items().len(), 1);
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

        service
            .notify(
                Notification::new("sk-secret-0123456789", "Help", "")
                    .with_inbox_setup(true)
                    .with_action(NotificationAction::new(
                        "Open",
                        ActionTarget::OpenUrl {
                            url: "https://example.test/sk-secret-0123456789".into(),
                        },
                    )),
            )
            .unwrap();
        let posted = center.setup_items();
        assert_eq!(posted.len(), 2);
        assert!(!format!("{posted:?}").contains("sk-secret"));
        assert!(posted.iter().all(|item| item.notification.action.is_none()));
        service.clear("sk-secret-0123456789").unwrap();
        assert_eq!(center.setup_items().len(), 1);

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
