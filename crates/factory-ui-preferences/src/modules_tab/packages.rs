//! Local package controls. This page uses static discovery and the profile’s
//! access decision. Only the store can change or launch an installation.

use factory_store::{self as store, ModuleInfo, ModulesPage, PackageStatus, RestartStatus};
use factory_ui_common::settings_form::{
    action_button, card, card_divider, primary_button, secondary_button,
};
use factory_ui_kit::{long_text::wrapping_mono_block, palette};
use nsh_core::prelude::*;

use super::{capabilities_card, id};

pub(super) fn find<'a>(page: &'a ModulesPage, module: &ModuleInfo) -> Option<&'a PackageStatus> {
    page.packages
        .iter()
        .find(|p| p.package.id() == &module.manifest.id)
}

/// The switch reflects the saved choice even while an approved executable
/// is starting or has failed. It can never be a shortcut past a review.
pub(super) fn switch_state(p: &PackageStatus) -> Option<bool> {
    let state = p.state.as_ref()?;
    (state.approved.is_some() && p.additional.is_empty()).then_some(state.enabled)
}

pub(super) fn status(p: &PackageStatus) -> &'static str {
    if let Some(restart) = p.restart {
        restart_label(restart)
    } else if p.running {
        "Running"
    } else if p.error.is_some() {
        "Failed"
    } else {
        match switch_state(p) {
            Some(true) => "Starting…",
            Some(false) => "Off",
            None if p.state.as_ref().is_some_and(|s| s.approved.is_none()) => "Declined",
            None => "Pending review",
        }
    }
}

fn restart_label(restart: RestartStatus) -> &'static str {
    match restart {
        RestartStatus::Scheduled { .. } => "Restart scheduled",
        RestartStatus::Starting => "Restarting…",
        RestartStatus::Stopped => "Stopped",
    }
}

fn restart_message(restart: RestartStatus, error: Option<&str>) -> String {
    let label = restart_label(restart);
    let summary = match restart {
        RestartStatus::Scheduled {
            attempt,
            delay_secs,
        } => {
            let unit = if delay_secs == 1 { "second" } else { "seconds" };
            format!("{label} · Attempt {attempt} of 3 after {delay_secs} {unit}")
        }
        _ => label.to_owned(),
    };
    match error {
        Some(reason) => format!("{summary} · {reason}"),
        None => summary,
    }
}

pub(super) fn status_message(p: &PackageStatus, busy: bool) -> View {
    let module = p.package.id().as_str();
    let (message, color) = if let Some(restart) = p.restart {
        let color = if restart == RestartStatus::Stopped {
            palette::destructive_text()
        } else {
            palette::warning_text()
        };
        (restart_message(restart, p.error.as_deref()), color)
    } else if let Some(error) = &p.error {
        (
            format!(
                "{} · {error} Try Rescan after resolving the problem.",
                status(p)
            ),
            palette::destructive_text(),
        )
    } else if let Some(enabled) = switch_state(p) {
        let message = if !enabled {
            "Off · Bruk keeps this module’s settings and approval. Turn it on to use it again."
        } else if p.running {
            "Running · Available to all projects in this profile."
        } else {
            "Starting…"
        };
        (message.to_owned(), palette::text_secondary())
    } else {
        let message = match p.state.as_ref() {
            Some(s) if s.approved.is_some() && !s.enabled => {
                "This update requests more access. The module will stay off after approval."
            }
            Some(s) if s.approved.is_some() => {
                "This update requests more access. The module can’t run until you approve it."
            }
            _ => "Review access below. The module stays off until you approve it.",
        };
        (
            format!("{} · {message}", status(p)),
            palette::warning_text(),
        )
    };
    let row = view().child(
        text(message)
            .test_id(&id(module, "status"))
            .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(color),
    );
    if p.restart == Some(RestartStatus::Stopped) {
        let module_id = p.package.id().clone();
        let revision = p.revision;
        row.test_id(&id(module, "error")).gap(px(8.0)).child(
            actions().child(
                primary_button("Restart Module".into(), move || {
                    store::restart_module(&module_id, revision)
                })
                .test_id(&id(module, "restart"))
                .accessibility_label("Restart Module")
                .disabled(busy),
            ),
        )
    } else if p.error.is_some() {
        row.test_id(&id(module, "error"))
    } else if !p.running && switch_state(p) != Some(true) {
        row.test_id(&id(module, "off"))
    } else {
        row
    }
}

fn path_line(path: &std::path::Path) -> impl IntoElement {
    wrapping_mono_block(
        0.0,
        [text(path.display().to_string())
            .text_size(px(12.0))
            .text_color(palette::text_primary())],
    )
}

pub(super) fn origin(p: &PackageStatus) -> View {
    view()
        .px(px(16.0))
        .py(px(10.0))
        .gap(px(4.0))
        .child(
            text("Origin · Local folder")
                .text_size(px(12.5))
                .text_color(palette::text_muted()),
        )
        .child(path_line(&p.package.directory))
}

const TRUST: &str = "This executable runs with your privileges. It can read files, contact other hosts and start programs on its own. Bruk checks access to its own services only.\n\nUpdates with the same ID inherit your trust, even if you replace the folder by hand. Bruk can’t verify that the publisher is the same. New access requires approval.";

pub(super) fn management(p: &PackageStatus, busy: bool) -> View {
    let module = p.package.id().as_str();
    let review = switch_state(p).is_none() && p.error.is_none() && !p.running;
    let mut column = view().gap(px(12.0));
    if review && p.state.as_ref().is_some_and(|s| s.approved.is_some()) {
        column = column.child(capabilities_card(
            module,
            "additional",
            "New access in this update",
            &p.additional,
        ));
    }

    let mut content = view().px(px(16.0)).py(px(12.0)).gap(px(12.0)).child(
        text(TRUST)
            .test_id(&id(module, "trust"))
            .text_size(px(12.5))
            .text_color(palette::text_primary()),
    );
    if review {
        let keeps_off = p
            .state
            .as_ref()
            .is_some_and(|s| s.approved.is_some() && !s.enabled);
        let approve_label = if keeps_off {
            "Approve All & Keep Off"
        } else {
            "Approve All & Turn On"
        };
        let approve = p.clone();
        let decline = p.clone();
        content = content.child(
            actions()
                .child(
                    secondary_button("Decline".to_owned(), move || {
                        store::decline_reviewed_package(decline.clone())
                    })
                    .test_id(&id(module, "decline"))
                    .disabled(busy),
                )
                .child(
                    primary_button(approve_label.to_owned(), move || {
                        store::approve_reviewed_package(approve.clone())
                    })
                    .test_id(&id(module, "approve"))
                    .disabled(busy),
                ),
        );
    }
    let replace = module.to_owned();
    let uninstall = module.to_owned();
    column.child(
        card(if review {
            "Trust this module?"
        } else {
            "Local installation"
        })
        .child(card_divider())
        .child(content)
        .child(card_divider())
        .child(
            view().px(px(16.0)).py(px(10.0)).child(removal(
                &id(module, "uninstall"),
                &id(module, "confirm-uninstall"),
                &id(module, "cancel-uninstall"),
                busy,
                Some(
                    secondary_button("Replace…".to_owned(), move || {
                        store::choose_module_package(Some(replace.clone()))
                    })
                    .test_id(&id(module, "replace"))
                    .disabled(busy),
                ),
                move || store::uninstall_module_package(&uninstall),
            )),
        ),
    )
}

fn actions() -> View {
    view().flex_row().flex_wrap().items_center().gap(px(8.0))
}

/// Keep the confirmation local to this rendering. Selecting another module
/// or receiving a new scan dismisses a stale destructive action.
fn removal(
    trigger: &str,
    confirm: &str,
    cancel: &str,
    busy: bool,
    replace: Option<nsh_base::ButtonElement>,
    on_remove: impl Fn() + 'static,
) -> View {
    let confirming = signal(false);
    let (verb, prompt) = if replace.is_some() {
        (
            "Uninstall",
            "Uninstall this module and remove its approval?",
        )
    } else {
        ("Remove", "Remove this failed installation?")
    };
    let mut buttons = actions();
    if let Some(replace) = replace {
        buttons = buttons.child(replace);
    }
    let trigger_ref = element_ref();
    let buttons = buttons.child(
        action_button(format!("{verb}…"), true, move || confirming.set(true))
            .element_ref(&trigger_ref)
            .test_id(trigger)
            .disabled(move || busy || confirming.get()),
    );
    let confirm = confirm.to_owned();
    let cancel = cancel.to_owned();
    let on_remove = std::rc::Rc::new(on_remove);
    view().gap(px(8.0)).child(buttons).child(when(
        move || confirming.get(),
        move || {
            let on_remove = on_remove.clone();
            let cancel_ref = element_ref();
            view()
                .gap(px(8.0))
                .on_layout(move |_: &Bounds<Points>| cancel_ref.focus())
                .child(
                    text(format!(
                        "{prompt} Bruk keeps settings, data, cache and credentials."
                    ))
                    .role(AccessibilityRole::Alert)
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
                )
                .child(
                    actions()
                        .child(
                            secondary_button("Cancel".to_owned(), move || {
                                confirming.set(false);
                                trigger_ref.focus();
                            })
                            .element_ref(&cancel_ref)
                            .test_id(&cancel),
                        )
                        .child(
                            action_button(verb.to_owned(), true, move || on_remove())
                                .test_id(&confirm)
                                .disabled(busy),
                        ),
                )
        },
    ))
}

pub(super) fn invalid_packages() -> Vec<AnyElement> {
    let page = store::modules_page();
    if page.unavailable.is_some() {
        return vec![];
    }
    let busy = page.package_busy;
    page.invalid_packages
        .into_iter()
        .enumerate()
        .map(|(n, failure)| {
            let prefix = format!("prefs-module-invalid-{n}");
            let mut body = view()
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(8.0))
                .child(path_line(&failure.path))
                .child(
                    text(failure.reason.clone())
                        .text_size(px(12.0))
                        .text_color(palette::destructive_text()),
                )
                .child(
                    text("Check compatibility and package contents, then rescan.")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                );
            // A diagnostic for the discovery directory itself is not a package.
            if failure
                .path
                .parent()
                .and_then(|path| path.file_name())
                .is_some_and(|name| name == "external")
            {
                body = body.child(removal(
                    &format!("{prefix}-remove"),
                    &format!("{prefix}-confirm-remove"),
                    &format!("{prefix}-cancel-remove"),
                    busy,
                    None,
                    move || store::remove_failed_package(failure.clone()),
                ));
            }
            card("Couldn’t load package")
                .test_id(&prefix)
                .child(card_divider())
                .child(body)
                .into_element()
        })
        .collect()
}

pub(super) fn toolbar() -> View {
    let page = store::modules_page();
    let disabled = page.package_busy || page.unavailable.is_some();
    let mut bar = view()
        .border_t_1()
        .border_color(palette::border_color())
        .px(px(22.0))
        .py(px(12.0))
        .gap(px(8.0));
    if let Some(error) = page.package_error {
        bar = bar.child(
            scroll().max_h(px(84.0)).child(
                text(error)
                    .test_id("prefs-module-package-error")
                    .role(AccessibilityRole::Alert)
                    .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                    .text_size(px(12.5))
                    .text_color(palette::destructive_text()),
            ),
        );
    }
    let hint = if page.package_busy {
        "Updating modules…".to_owned()
    } else {
        page.package_feedback.unwrap_or_else(||
            "Install a module's ZIP or the module.json in its folder. Rescan to find manual changes in modules/external. Manage agents in Providers.".to_owned())
    };
    let mut buttons = actions();
    if page.package_cancellable {
        buttons = buttons.child(
            secondary_button("Cancel".to_owned(), store::cancel_module_install)
                .test_id("prefs-module-cancel"),
        );
    }
    buttons = buttons
        .child(
            secondary_button("Rescan".to_owned(), store::rescan_native_modules)
                .test_id("prefs-module-rescan")
                .disabled(disabled),
        )
        .child(
            primary_button("Install Module…".to_owned(), || {
                store::choose_module_package(None)
            })
            .test_id("prefs-module-install")
            .disabled(disabled),
        );
    bar.child(
        view()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .child(
                text(hint)
                    .test_id("prefs-module-package-feedback")
                    .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            )
            .child(buttons),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_status_explains_the_delay_then_preserves_the_stop_reason() {
        for (attempt, delay_secs, delay) in [(1, 1, "1 second"), (2, 2, "2 seconds")] {
            let restart = RestartStatus::Scheduled {
                attempt,
                delay_secs,
            };
            assert_eq!(
                restart_message(restart, Some("Module disconnected.")),
                format!(
                    "Restart scheduled · Attempt {attempt} of 3 after {delay} · Module disconnected."
                )
            );
        }
        assert_eq!(
            restart_message(RestartStatus::Starting, None),
            "Restarting…"
        );
        assert_eq!(
            restart_message(
                RestartStatus::Stopped,
                Some("Module disconnected. Restart limit reached.")
            ),
            "Stopped · Module disconnected. Restart limit reached."
        );
    }
}
