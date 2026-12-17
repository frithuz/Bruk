//! System alerts for decisions with one destructive action. More detailed
//! decisions, for example resetting Bruk, use an in-app dialog.

use nsh_base::{AlertDialogOptions, alert_dialog};
use nsh_core::prelude::*;

/// Only an explicit destructive response proceeds. Cancel comes first so
/// platforms that default to the first button have a safe default.
pub fn confirm_destructive(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    action: impl Into<SharedString>,
    on_confirm: impl FnOnce() + 'static,
) {
    let alert = alert_dialog()
        .title(title)
        .description(description)
        .cancel("cancel", "Cancel")
        .destructive("confirm", action);
    show(alert, move |action| {
        if action == "confirm" {
            on_confirm();
        }
    });
}

/// Report why an action cannot proceed without offering that action.
pub fn blocked(title: impl Into<SharedString>, description: impl Into<SharedString>) {
    show(
        alert_dialog()
            .title(title)
            .description(description)
            .cancel("close", "Close"),
        |_| {},
    );
}

/// Dispatch a named action only. Escape, dismissal and dialog errors do nothing.
pub fn show(alert: AlertDialogOptions, on_action: impl FnOnce(&str) + 'static) {
    let answer = alert.close_on_escape(true).show();
    // The triggering view can disappear while we wait (e.g. a module
    // unloaded). Cancel its native prompt with its owner.
    if let Some(closer) = answer.closer() {
        cleanup(move || closer.close());
    }
    spawn(async move {
        if let Ok(result) = answer.await
            && let Some(action) = result.action.as_deref()
        {
            on_action(action);
        }
    });
}
