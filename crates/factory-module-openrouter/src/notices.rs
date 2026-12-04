//! Inbox › Setup items for problems people have to fix before model calls work again.
//!
//! Each problem has its own item, kept per picked key, so a call that works clears only what it
//! proves fixed.

use factory_module_api::{
    ModuleContext,
    services::{ActionTarget, Notification, NotificationAction},
    settings::NoticeTone,
};

use crate::{CREDITS_URL, KEYS_URL};

/// No key is picked, on the settings pane or the step.
const NO_KEY: &str = "no-key";

fn refused(reference: &str) -> String {
    format!("key-refused:{reference}")
}

fn deleted(reference: &str) -> String {
    format!("key-deleted:{reference}")
}

fn out_of_credits(reference: &str) -> String {
    format!("out-of-credits:{reference}")
}

fn post(ctx: &ModuleContext, notification: Notification) {
    if let Err(err) = ctx.notifications().notify(notification) {
        ctx.log().warn(
            "notifications",
            &format!("couldn't post a notification: {err}"),
        );
    }
}

fn setup_item(key: String, title: &str, body: String, action: NotificationAction) -> Notification {
    Notification::new(key, title, body)
        .with_tone(NoticeTone::Warning)
        .with_inbox_setup(true)
        .with_action(action)
}

/// A *Model call* step ran with no key picked.
pub(crate) fn no_key(ctx: &ModuleContext) {
    post(
        ctx,
        setup_item(
            NO_KEY.to_owned(),
            "OpenRouter needs an API key",
            "Model call steps fail until you pick your OpenRouter key under Preferences › Modules › OpenRouter.".to_owned(),
            NotificationAction::new(
                "Create a Key",
                ActionTarget::OpenUrl {
                    url: KEYS_URL.to_owned(),
                },
            ),
        ),
    );
}

/// The key picked as `reference` is no longer among Bruk's secrets.
pub(crate) fn key_deleted(ctx: &ModuleContext, reference: &str) {
    post(
        ctx,
        setup_item(
            deleted(reference),
            "The OpenRouter key was deleted",
            "A Model call step's OpenRouter key is no longer in Preferences › Secrets. Pick another under Preferences › Modules › OpenRouter, or on the step.".to_owned(),
            NotificationAction::new(
                "Manage Keys",
                ActionTarget::OpenUrl {
                    url: KEYS_URL.to_owned(),
                },
            ),
        ),
    );
}

/// OpenRouter refused the key picked as `reference` (HTTP 401).
pub(crate) fn key_refused(ctx: &ModuleContext, reference: &str, message: &str) {
    post(
        ctx,
        setup_item(
            refused(reference),
            "OpenRouter didn't accept an API key",
            format!(
                "{message} Model call steps with this key fail until you pick a working one under Preferences › Modules › OpenRouter, or on the step."
            ),
            NotificationAction::new(
                "Manage Keys",
                ActionTarget::OpenUrl {
                    url: KEYS_URL.to_owned(),
                },
            ),
        ),
    );
}

/// The account or key picked as `reference` is out of credits (HTTP 402).
pub(crate) fn credits_exhausted(ctx: &ModuleContext, reference: &str, message: &str) {
    post(
        ctx,
        setup_item(
            out_of_credits(reference),
            "OpenRouter is out of credits",
            format!(
                "{message} Model call steps with this key fail until the account has credits, or the key's limit is raised."
            ),
            NotificationAction::new(
                "Add Credits",
                ActionTarget::OpenUrl {
                    url: CREDITS_URL.to_owned(),
                },
            ),
        ),
    );
}

fn clear(ctx: &ModuleContext, keys: impl IntoIterator<Item = String>) {
    for key in keys {
        if let Err(err) = ctx.notifications().clear(&key) {
            ctx.log().warn(
                "notifications",
                &format!("couldn't clear a notification: {err}"),
            );
        }
    }
}

/// A key was picked on the settings pane: Model call steps no longer lack one, whether or not
/// OpenRouter takes it, which a call or *Test Connection* shows.
pub(crate) fn key_picked(ctx: &ModuleContext) {
    clear(ctx, [NO_KEY.to_owned()]);
}

/// OpenRouter took the key picked as `reference` (*Test Connection* worked): it is picked, it
/// exists, and OpenRouter accepts it. Whether the account has credits is for a call to show.
pub(crate) fn key_accepted(ctx: &ModuleContext, reference: &str) {
    clear(
        ctx,
        [NO_KEY.to_owned(), deleted(reference), refused(reference)],
    );
}

/// A call with the key picked as `reference` worked: it is picked, it exists, OpenRouter takes
/// it and the account has credits.
pub(crate) fn key_works(ctx: &ModuleContext, reference: &str) {
    clear(
        ctx,
        [
            NO_KEY.to_owned(),
            deleted(reference),
            refused(reference),
            out_of_credits(reference),
        ],
    );
}
