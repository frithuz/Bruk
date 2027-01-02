//! Recovery, storage and hold actions shared by all run views.
use factory_store as store;
use factory_types::DiffFileChange;
use factory_ui_common::controls::button;
use factory_ui_common::diff::diff_file_card;
use factory_ui_kit::{icons, palette};
use factory_workflows::WorkflowRunViewData;
use nsh_core::prelude::*;
use std::collections::BTreeSet;

/// Share recovery actions across all presentations. The actions stay
/// alive while the selected step or the main view changes.
pub(super) fn banners(collapsed: Signal<BTreeSet<String>>) -> impl IntoElement {
    let recovery = computed(store::active_recovery_banner);
    let held = computed(|| {
        store::active_held_run_banner().map(|banner| {
            let offers = store::accounts::account_change_offers(&banner.run_id);
            (banner, offers)
        })
    });
    let failed = computed(store::active_failed_run_banner);
    let storage = computed(|| store::run_page::Active.with(WorkflowRunViewData::output_warning));
    when(
        move || {
            storage.with(Option::is_some)
                || recovery.with(Option::is_some)
                || held.with(Option::is_some)
                || failed.with(Option::is_some)
        },
        move || {
            view()
                .min_w(px(0.))
                .gap(px(10.))
                .child(dynamic(move || {
                    storage.get().filter(|_| held.get().is_none()).map(|pause| {
                        view()
                            .test_id("wf-output-pause")
                            .gap(px(6.0))
                            .items_start()
                            .p(px(10.0))
                            .bg(palette::pill_warning_bg())
                            .child(
                                text(pause)
                                    .text_color(palette::pill_warning_text())
                                    .selectable(true),
                            )
                            .child(output_cleanup_button())
                    })
                }))
                .child(dynamic(move || recovery.get().map(recovery_banner)))
                .child(dynamic(move || {
                    held.get().map(|(banner, offers)| {
                        held_run_banner(banner, offers, collapsed, storage.get().is_some())
                    })
                }))
                .child(dynamic(move || failed.get().map(failed_run_banner)))
        },
    )
}

pub(super) fn workflow_run_empty_state(workflow_name: &str) -> impl IntoElement + use<> {
    let title = if workflow_name.trim().is_empty() {
        "No workflow runs yet".to_owned()
    } else {
        format!("No runs for '{workflow_name}' yet")
    };
    view()
        .test_id("wf-run-empty-state")
        .flex_1()
        .items_center()
        .justify_center()
        .py(px(72.0))
        .px(px(24.0))
        .gap(px(10.0))
        .child(
            text(title)
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text("Run a workflow or queue an issue to see live step output, diffs, and execution progress here.")
                .text_center()
                .w(px(420.0))
                .text_size(px(13.0))
                .text_color(palette::text_muted()),
        )
        .child(
            view()
                .pt(px(4.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    button()
                        .on_press(store::edit_active_workflow)
                        .h(px(32.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .child(
                            text("Edit Workflow")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                )
                .child(
                    button()
                        .on_press(store::open_work_queue)
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .items_center()
                        .justify_center()
                        .child(
                            text("Open Work Queue")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
}

fn recovery_banner(banner: store::RecoveryBanner) -> impl IntoElement {
    let mut panel = view()
        .test_id("wf-recovery-banner")
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            text(banner.summary)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::pill_warning_text()),
        );
    let mut details = view().gap(px(8.0));
    for operation in banner.operations {
        let name = format!("Retry {}", operation.summary);
        details = details.child(
            text(operation.summary.clone())
                .selectable(true)
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        );
        if let Some(id) = operation.retry {
            let run = banner.run_id.clone();
            let risk =
                "This action may already have taken effect. Retrying it can duplicate the result.";
            let warning = text(risk)
                .test_id("wf-recovery-warning")
                .text_size(px(12.5))
                .text_color(palette::destructive_text());
            let confirm = held_banner_button(
                &format!("wf-recovery-retry-{id}"),
                "Retry…".into(),
                move || {
                    let run = run.clone();
                    factory_ui_common::confirmation::confirm_destructive(
                        "Allow this operation to run again?",
                        format!("{}\n\n{risk}", operation.summary),
                        "Confirm Retry",
                        move || {
                            if store::active_recovery_banner().is_some_and(|banner| {
                                banner.run_id == run
                                    && banner.operations.iter().any(|op| op.retry == Some(id))
                            }) {
                                store::confirm_uncertain_retry(&run, id);
                            }
                        },
                    );
                },
            )
            .accessibility_label(name);
            details = details.child(
                view()
                    .gap(px(5.0))
                    .child(warning)
                    .child(view().flex_row().child(confirm)),
            );
        }
    }
    // Even a wide parallel chart leaves Verify, Continue and Stop in reach.
    panel = panel.child(
        scroll()
            .test_id("wf-recovery-operations")
            .max_h(px(180.0))
            .child(details),
    );
    if let Some(error) = banner.error {
        panel = panel.child(
            text(error)
                .test_id("wf-recovery-error")
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::destructive_text()),
        );
    }
    let mut actions = view().flex_row().items_center().gap(px(8.0));
    if banner.busy {
        panel = panel.child(
            text("Checking access and saved results…")
                .test_id("wf-recovery-progress")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );
    }
    let id = banner.run_id.clone();
    if banner.can_recover {
        panel = panel.child(
            text("Recover Run checks access and saved results. No work runs until you continue.")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );
        actions = actions.child(held_banner_button(
            "wf-recovery-check",
            "Recover Run".into(),
            move || store::recover_run(&id),
        ));
    } else if banner.can_continue {
        actions = actions.child(held_banner_button(
            "wf-recovery-continue",
            "Continue".into(),
            move || store::continue_recovered_run(&id),
        ));
    }
    panel.child(actions.child(held_banner_button(
        "wf-recovery-stop",
        "Stop Run".into(),
        move || {
            store::stop_held_run(&banner.run_id);
        },
    )))
}

/// Says why the run is held before a step (BRUK-105): frozen, or needing its agent signed in,
/// naming the step and what can't be reached; or that it timed out at a step whose agent went
/// quiet, and for how long (BRUK-116). It offers what gives the run back (adding the agent,
/// Settings › Modules, or the agent's page), Resume once everything it needs is reachable (Retry
/// Step for a run that timed out), Restart Fresh unless an agent needs signing in or the run timed
/// out, and Stop Run. A run held for a change to the agents' settings (BRUK-154) shows how each file
/// changed and offers Keep and Undo in place of Resume. One held for a merge conflict (BRUK-176)
/// names the files and lanes, and offers Keep <lane>'s version for each lane that changed one, and
/// Resume for once people have resolved it themselves.
fn output_cleanup_button() -> nsh_base::ButtonElement {
    held_banner_button(
        "wf-output-cleanup",
        "Manage stored tool output…".into(),
        store::tool_output::open_cleanup,
    )
}

fn held_run_banner(
    banner: store::HeldRunBanner,
    offers: Vec<store::accounts::AccountChangeOffer>,
    collapsed_settings_files: Signal<BTreeSet<String>>,
    storage: bool,
) -> impl IntoElement {
    // Buttons that don't fit on a line, as with a Keep <lane>'s version for each of three lanes,
    // go on to the next (BRUK-232).
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(8.0));
    if storage {
        actions = actions.child(output_cleanup_button());
    }
    for lane in &banner.keep_lane_versions {
        let run_id = banner.run_id.clone();
        let kept = lane.clone();
        actions = actions.child(held_banner_button(
            &format!("wf-held-keep-lane-{lane}"),
            format!("Keep {lane}'s version"),
            move || store::keep_held_run_lane_version(&run_id, &kept),
        ));
    }
    if banner.offers_keep_or_undo {
        let run_id = banner.run_id.clone();
        actions = actions.child(
            button()
                .test_id("wf-held-keep-settings")
                .accessibility_label("Keep")
                .on_press(move || store::keep_held_run_settings(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text("Keep")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
        let run_id = banner.run_id.clone();
        actions = actions.child(held_banner_button(
            "wf-held-undo-settings",
            "Undo".to_owned(),
            move || store::undo_held_run_settings(&run_id),
        ));
    }
    if banner.can_resume {
        let run_id = banner.run_id.clone();
        let (test_id, label) = if banner.retries_checkout {
            ("wf-held-retry-checkout", "Retry Checkout")
        } else if banner.retries_step {
            ("wf-held-retry-step", "Retry Step")
        } else {
            ("wf-held-resume", "Resume")
        };
        actions = actions.child(
            button()
                .test_id(test_id)
                .accessibility_label(label)
                .on_press(move || store::resume_held_run(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text(label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    for (index, offer) in offers.into_iter().enumerate() {
        if let Some(reason) = &offer.blocked {
            actions = actions.child(
                text(format!("{} {reason}", offer.label))
                    .text_size(px(12.5))
                    .text_color(palette::pill_warning_text()),
            );
            continue;
        }
        actions = actions.child(held_banner_button(
            &format!("wf-held-change-account-{index}"),
            offer.label.clone(),
            move || {
                let offer = offer.clone();
                factory_ui_common::confirmation::confirm_destructive(
                    "Change account for the remaining work?",
                    offer.description.clone(),
                    "Change Account",
                    move || {
                        if let Err(error) = store::accounts::confirm_account_change(&offer) {
                            factory_ui_common::confirmation::blocked(
                                "Couldn't change account",
                                error,
                            );
                        }
                    },
                );
            },
        ));
    }
    if let Some(action) = banner.action.clone() {
        let run_id = banner.run_id.clone();
        let (test_id, label) = match &action {
            store::ChatLockAction::AddAgent(_) => ("wf-held-add-agent", action.label()),
            store::ChatLockAction::OpenModules => ("wf-held-open-modules", action.label()),
            store::ChatLockAction::OpenAgentPage(..) => ("wf-held-open-agent", action.label()),
            store::ChatLockAction::TryAgain(_) => ("wf-held-try-again", action.label()),
        };
        actions = actions.child(held_banner_button(test_id, label, move || match &action {
            store::ChatLockAction::AddAgent(provider) => store::add_agent_in_providers(provider),
            store::ChatLockAction::OpenModules => store::open_modules_preferences(),
            store::ChatLockAction::OpenAgentPage(provider, _) => {
                store::accounts::held_account_action(&run_id, provider, false)
            }
            store::ChatLockAction::TryAgain(provider) => {
                store::accounts::held_account_action(&run_id, provider, true)
            }
        }));
    }
    if banner.offers_restart_fresh {
        let run_id = banner.run_id.clone();
        actions = actions.child(held_banner_button(
            "wf-held-restart-fresh",
            "Restart Fresh".to_owned(),
            move || store::restart_held_run_fresh(&run_id),
        ));
    }
    actions = actions.child(held_banner_button(
        "wf-held-stop",
        "Stop Run".to_owned(),
        store::stop_workflow_run,
    ));
    view()
        .test_id("wf-held-banner")
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::pill_warning_text()))
                .child(
                    text(banner.state.label())
                        .test_id("wf-held-state")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text(banner.message)
                .test_id("wf-held-message")
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        // Keep the decision next to its explanation, even when the diff fills the scroll view.
        .child(actions)
        .child(
            (!banner.settings_diffs.is_empty())
                .then(|| settings_diff_cards(&banner.settings_diffs, collapsed_settings_files)),
        )
}

/// Says that the run failed at a step Retry Step can run again (BRUK-250): a shell command, Open
/// pull request or Comment on issue step. It offers Retry Step while the run's checkout is there,
/// and once it's gone, says why it doesn't.
fn failed_run_banner(banner: store::FailedRunBanner) -> impl IntoElement {
    let mut actions = view().flex_row().items_center().gap(px(8.0));
    if banner.can_retry {
        let run_id = banner.run_id.clone();
        actions = actions.child(
            button()
                .test_id("wf-failed-retry-step")
                .accessibility_label("Retry Step")
                .on_press(move || store::retry_failed_run(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text("Retry Step")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    view()
        .test_id("wf-failed-banner")
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::pill_error_border())
        .bg(palette::pill_error_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::pill_error_text()))
                .child(
                    text(format!("Failed at '{}'", banner.step))
                        .test_id("wf-failed-step")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                ),
        )
        .child(
            text(banner.message)
                .test_id("wf-failed-message")
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(actions)
}

/// Folding one file redraws just the settings previews and keeps the rest of the banner mounted.
fn settings_diff_cards(
    diffs: &[DiffFileChange],
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    view()
        .test_id("wf-held-settings-diffs")
        .gap(px(8.0))
        .children(
            diffs
                .iter()
                .map(|file| diff_file_card(file, false, collapsed_files, "")),
        )
}

fn held_banner_button(
    test_id: &str,
    label: String,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(7.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}
