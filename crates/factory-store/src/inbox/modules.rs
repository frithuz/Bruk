//! Inbox › Setup items and macOS notifications for what modules post through
//! `ctx.notifications()` (BRUK-143).
//!
//! The module host keeps what each module posted, clears it when the module does or is turned
//! off, and tells the window through [`NotificationsToWindow`]. The Inbox shows a copy of the
//! host's Setup items, read again each time they change, and a macOS notification goes out the
//! first time a module posts each key, unless the Inbox's notifications are snoozed.

use std::{collections::BTreeMap, sync::Arc};

use factory_config::{
    AttentionRequest, AttentionRequestBody, AttentionRequestKind, ModuleNoticeDetail,
};
use factory_module_api::{ModuleId, services::Notification};
use factory_modules::{ModuleHost, NotificationSink};
use factory_types::default_provider;
use nsh_core::prelude::*;

use crate::host::{module_host, module_host_slot};
use crate::inbox::setup::{close_notifications, post_mcp_notifications};
use crate::inbox::{Inbox, inbox};
use crate::jobs::{ThreadChannelTx, run_in_background, thread_channel};

/// The id of the Inbox item, and of the macOS notification, for what `module_id` posted with
/// `dedupe_key`.
pub(crate) fn module_notice_id(module_id: &ModuleId, dedupe_key: &str) -> String {
    format!("module:{module_id}:{dedupe_key}")
}

/// The Inbox › Setup item for what a module posted: its title and body, with the module's badge
/// rather than an agent's.
pub(crate) fn module_notice_request(detail: ModuleNoticeDetail) -> AttentionRequest {
    let module = detail.module_name.clone();
    let notification = &detail.notification;
    let subtitle = if notification.body.trim().is_empty() {
        format!("From the {module} module")
    } else {
        notification.body.clone()
    };
    AttentionRequest {
        id: module_notice_id(&detail.module_id, &notification.dedupe_key),
        kind: AttentionRequestKind::Setup,
        agent: default_provider(),
        project_name: String::new(),
        workflow_name: String::new(),
        context_label: module.clone(),
        run_number: 0,
        machine_name: "This Mac".to_owned(),
        inbox_title: notification.title.clone(),
        inbox_subtitle: subtitle,
        menubar_title: notification.title.clone(),
        menubar_subtitle: module.clone(),
        waiting_minutes: 0,
        past_reminder_threshold: false,
        status_pill: "Needs setup".to_owned(),
        why_text: format!("The {module} module asks you to fix this."),
        deadline_badge: None,
        timeout_footer: format!(
            "Clears once {module} sees it fixed, or when the module is turned off."
        ),
        note_placeholder: String::new(),
        body: AttentionRequestBody::ModuleNotice(detail),
    }
}

impl Inbox {
    /// Whether the Inbox's module items are `notices`, as the module host keeps them.
    pub(crate) fn module_notices_match(&self, notices: &[ModuleNoticeDetail]) -> bool {
        let shown: BTreeMap<&str, &ModuleNoticeDetail> = self
            .inbox
            .pending
            .iter()
            .filter_map(|req| match &req.body {
                AttentionRequestBody::ModuleNotice(detail) => Some((req.id.as_str(), detail)),
                _ => None,
            })
            .collect();
        shown.len() == notices.len()
            && notices.iter().all(|notice| {
                shown
                    .get(
                        module_notice_id(&notice.module_id, &notice.notification.dedupe_key)
                            .as_str(),
                    )
                    .is_some_and(|shown| *shown == notice)
            })
    }

    /// Makes the Inbox's module items `notices`, as the module host keeps them: an item posted
    /// again is updated in place, a new one is added first, and one the host no longer keeps is
    /// settled, as `gone_outcome` says for its module. Returns the ids of those that went, so
    /// their macOS notifications can be closed.
    pub(crate) fn sync_module_notices(
        &mut self,
        notices: Vec<ModuleNoticeDetail>,
        gone_outcome: impl Fn(&ModuleId) -> &'static str,
    ) -> Vec<String> {
        let mut wanted: BTreeMap<String, AttentionRequest> = notices
            .into_iter()
            .map(module_notice_request)
            .map(|req| (req.id.clone(), req))
            .collect();
        let gone: Vec<(String, ModuleId)> = self
            .inbox
            .pending
            .iter()
            .filter_map(|req| match &req.body {
                AttentionRequestBody::ModuleNotice(detail) if !wanted.contains_key(&req.id) => {
                    Some((req.id.clone(), detail.module_id.clone()))
                }
                _ => None,
            })
            .collect();
        for (id, module_id) in &gone {
            self.inbox.settle(id, gone_outcome(module_id), None);
        }
        for req in &mut self.inbox.pending {
            if let Some(posted) = wanted.remove(&req.id)
                && posted.body != req.body
            {
                *req = posted;
            }
        }
        let added = !wanted.is_empty();
        for (_, req) in wanted {
            self.inbox.pending.insert(0, req);
        }
        if added || !gone.is_empty() {
            if self.inbox_selected_id.is_none() {
                self.inbox_selected_id = self.inbox.default_selected_id();
            }
            self.sync_inbox_selection_and_drafts();
        }
        gone.into_iter().map(|(id, _)| id).collect()
    }

    /// The macOS notification for what `module_id` posted, unless the Inbox's notifications are
    /// snoozed: then none, as for every other item.
    pub(crate) fn module_notification(
        &self,
        module_id: &ModuleId,
        notification: &Notification,
    ) -> Option<nsh_core::notifications::Notification> {
        if self.inbox.notifications_snoozed_minutes.is_some() {
            return None;
        }
        Some(nsh_core::notifications::Notification::new(
            module_notice_id(module_id, &notification.dedupe_key),
            notification.title.clone(),
            notification.body.clone(),
        ))
    }
}

/// What the module host tells the window about modules' notifications.
enum Delivered {
    Show(ModuleId, Notification),
    SetupItemsChanged,
}

/// Where the module host sends modules' notifications: a channel the window reads on its UI
/// thread ([`start_module_notifications`]).
struct NotificationsToWindow(ThreadChannelTx<Delivered>);

impl NotificationSink for NotificationsToWindow {
    fn show(&self, module_id: &ModuleId, notification: &Notification) {
        self.0
            .send(Delivered::Show(module_id.clone(), notification.clone()));
    }

    fn setup_items_changed(&self) {
        self.0.send(Delivered::SetupItemsChanged);
    }
}

/// Starts taking what modules post, on the UI thread, and gives what the module host sends it
/// to: a change to the Setup items reads them all again into the Inbox, and each notification to
/// show goes out as a macOS notification, unless they're snoozed.
pub(crate) fn start_module_notifications() -> Arc<dyn NotificationSink> {
    let (tx, rx) = thread_channel::<Delivered>();
    Owner::detached().run(|| {
        spawn(async move {
            while let Some(batch) = rx.next_batch().await {
                let mut changed = false;
                let mut shown = Vec::new();
                for delivered in batch {
                    match delivered {
                        Delivered::Show(module_id, notification) => {
                            shown.push((module_id, notification));
                        }
                        Delivered::SetupItemsChanged => changed = true,
                    }
                }
                if changed {
                    refresh_module_notices();
                }
                let notifications = inbox().with_untracked(|inbox| {
                    shown
                        .iter()
                        .filter_map(|(module_id, notification)| {
                            inbox.module_notification(module_id, notification)
                        })
                        .collect::<Vec<_>>()
                });
                post_mcp_notifications(notifications);
            }
        });
    });
    Arc::new(NotificationsToWindow(tx))
}

/// What the modules of `host` keep in Inbox › Setup, with each module's name.
fn module_notices(host: &ModuleHost) -> Vec<ModuleNoticeDetail> {
    let names: BTreeMap<ModuleId, String> = host
        .modules()
        .into_iter()
        .map(|manifest| (manifest.id, manifest.name))
        .collect();
    host.setup_items()
        .into_iter()
        .map(|item| ModuleNoticeDetail {
            module_name: names
                .get(&item.module_id)
                .cloned()
                .unwrap_or_else(|| item.module_id.to_string()),
            module_id: item.module_id,
            notification: item.notification,
        })
        .collect()
}

/// Reads the Setup items of the module host that is up into the Inbox, closing the macOS
/// notifications of those that went.
pub(crate) fn refresh_module_notices() {
    let Some(host) = module_host() else {
        return;
    };
    let notices = module_notices(&host);
    if inbox().with_untracked(|inbox| inbox.module_notices_match(&notices)) {
        return;
    }
    let mut gone = Vec::new();
    inbox().update(|inbox| {
        gone = inbox.sync_module_notices(notices, |module_id| {
            if host
                .module_info(module_id.as_str())
                .is_some_and(|info| info.enabled)
            {
                "Fixed"
            } else {
                "Module turned off"
            }
        });
    });
    close_notifications(gone);
}

/// Reads the modules' Setup items into the Inbox once the module host has started: modules may
/// post them as they load, before the window hears of changes.
pub(crate) fn refresh_module_notices_once_modules_start() {
    let slot = module_host_slot();
    run_in_background(
        move || {
            slot.wait(factory_modules::HOST_START_LIMIT, &|| false)
                .is_ok()
        },
        |started| {
            if started == Ok(true) {
                refresh_module_notices();
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use factory_config::AttentionRequestKind;
    use factory_module_api::{
        AgentProviderId,
        services::{ActionTarget, NotificationAction},
        settings::NoticeTone,
    };

    use super::*;

    fn no_key(body: &str) -> ModuleNoticeDetail {
        ModuleNoticeDetail {
            module_id: ModuleId::from_static("bruk.openrouter"),
            module_name: "OpenRouter".to_owned(),
            notification: Notification::new("no-key", "OpenRouter needs an API key", body)
                .with_tone(NoticeTone::Warning)
                .with_inbox_setup(true)
                .with_action(NotificationAction::new(
                    "Create a Key",
                    ActionTarget::OpenUrl {
                        url: "https://openrouter.ai/settings/keys".to_owned(),
                    },
                )),
        }
    }

    fn node() -> ModuleNoticeDetail {
        ModuleNoticeDetail {
            module_id: ModuleId::from_static("bruk.codex"),
            module_name: "Codex".to_owned(),
            notification: Notification::new("node", "Codex needs Node.js", "")
                .with_inbox_setup(true)
                .with_action(NotificationAction::new(
                    "Open Codex Settings",
                    ActionTarget::OpenAgentSettings {
                        provider: AgentProviderId::from_static("codex"),
                    },
                )),
        }
    }

    fn on(_: &ModuleId) -> &'static str {
        "Fixed"
    }

    #[test]
    fn what_a_module_posts_shows_in_inbox_setup_with_its_badge_and_action() {
        let mut inbox = Inbox::default();
        assert!(inbox.module_notices_match(&[]));
        assert!(
            inbox
                .sync_module_notices(vec![no_key("Pick one."), node()], on)
                .is_empty()
        );
        assert!(inbox.module_notices_match(&[no_key("Pick one."), node()]));
        assert_eq!(inbox.inbox.pending.len(), 2);

        let req = inbox
            .inbox
            .pending_by_id("module:bruk.openrouter:no-key")
            .unwrap();
        assert_eq!(req.kind, AttentionRequestKind::Setup);
        assert_eq!(req.inbox_title, "OpenRouter needs an API key");
        assert_eq!(req.inbox_subtitle, "Pick one.");
        assert_eq!(req.breadcrumb(), "OpenRouter · This Mac");
        // The module's badge, not an agent's.
        assert_eq!(req.badge_agent(), None);
        assert_eq!(req.badge_module(), Some("OpenRouter"));
        assert_eq!(req.primary_action_label(), "Create a Key");
        // Without a body, the row says where it's from.
        let node = inbox.inbox.pending_by_id("module:bruk.codex:node").unwrap();
        assert_eq!(node.inbox_subtitle, "From the Codex module");
        assert_eq!(node.primary_action_label(), "Open Codex Settings");
        assert!(inbox.inbox_selected_id.is_some());
    }

    #[test]
    fn posting_again_replaces_the_item_and_one_the_host_drops_goes() {
        let mut inbox = Inbox::default();
        inbox.sync_module_notices(vec![no_key("Pick one."), node()], on);

        // Posted again with the same key: the same item, updated.
        assert!(!inbox.module_notices_match(&[no_key("Still none."), node()]));
        inbox.sync_module_notices(vec![no_key("Still none."), node()], on);
        assert_eq!(inbox.inbox.pending.len(), 2);
        assert_eq!(
            inbox
                .inbox
                .pending_by_id("module:bruk.openrouter:no-key")
                .unwrap()
                .inbox_subtitle,
            "Still none."
        );

        // Cleared by its module, it goes as fixed; its module turned off, it says so.
        let gone = inbox.sync_module_notices(vec![node()], on);
        assert_eq!(gone, ["module:bruk.openrouter:no-key"]);
        assert_eq!(inbox.inbox.answered_today[0].outcome, "Fixed");
        let gone = inbox.sync_module_notices(Vec::new(), |_| "Module turned off");
        assert_eq!(gone, ["module:bruk.codex:node"]);
        assert_eq!(inbox.inbox.answered_today[0].outcome, "Module turned off");
        assert!(inbox.inbox.pending.is_empty());
        assert!(inbox.inbox_selected_id.is_none());
    }

    #[test]
    fn snoozing_the_inbox_holds_back_modules_macos_notifications() {
        let mut inbox = Inbox::default();
        let posted = no_key("Pick one.");
        let shown = inbox
            .module_notification(&posted.module_id, &posted.notification)
            .unwrap();
        assert_eq!(shown.id, "module:bruk.openrouter:no-key");
        assert_eq!(shown.title, "OpenRouter needs an API key");

        inbox.inbox.toggle_snooze_notifications();
        assert!(
            inbox
                .module_notification(&posted.module_id, &posted.notification)
                .is_none()
        );
        inbox.inbox.toggle_snooze_notifications();
        assert!(
            inbox
                .module_notification(&posted.module_id, &posted.notification)
                .is_some()
        );
    }
}
