//! How a workflow held back from new runs (BRUK-106) shows: frozen, or needing sign-in, naming the
//! step that can't run and what lets it, as a run held for the same reason does.

use nsh_base::button;
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, palette};

/// A banner saying why new runs of a workflow are held back, with what gives it back (adding the
/// agent, Preferences › Modules, or the agent's page) and `note` under the message. Its parts'
/// test ids start with `prefix`: `<prefix>-held-banner`, `<prefix>-held-state`,
/// `<prefix>-held-message`, and `<prefix>-held-add-agent`, `-open-modules` or `-open-agent`.
pub(crate) fn held_back_banner(
    prefix: &str,
    hold: &store::WorkflowHold,
    note: Option<String>,
) -> impl IntoElement + use<> {
    let mut banner = view()
        .test_id(&format!("{prefix}-held-banner"))
        .gap(px(7.0))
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
                    text(hold.label())
                        .test_id(&format!("{prefix}-held-state"))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text(hold.message())
                .test_id(&format!("{prefix}-held-message"))
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );
    if let Some(note) = note {
        banner = banner.child(
            text(note)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    if let Some(action) = hold.action() {
        let suffix = match &action {
            store::ChatLockAction::AddAgent(_) => "held-add-agent",
            store::ChatLockAction::OpenModules => "held-open-modules",
            store::ChatLockAction::OpenAgentPage(..) => "held-open-agent",
            store::ChatLockAction::TryAgain(_) => "held-try-again",
        };
        let label = action.label();
        banner = banner.child(
            view().flex_row().child(
                button()
                    .test_id(&format!("{prefix}-{suffix}"))
                    .accessibility_label(label.clone())
                    .on_press(move || match &action {
                        store::ChatLockAction::AddAgent(provider) => {
                            store::add_agent_in_providers(provider);
                        }
                        store::ChatLockAction::OpenModules => store::open_modules_preferences(),
                        store::ChatLockAction::OpenAgentPage(provider, _) => {
                            store::open_agent_page(provider);
                        }
                        store::ChatLockAction::TryAgain(provider) => {
                            store::try_agent_again(provider);
                        }
                    })
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .active(|s| s.opacity(0.85))
                    .child(
                        text(label)
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    ),
            ),
        );
    }
    banner
}

/// A banner saying why a workflow starts no run, or why an issue waits for it, for a reason other
/// than its being held back: it's switched off, or an issue can't run it. `label` names the
/// state (`"Off"`), `message` says why and what lets it run. Its test ids are `test_id` and
/// `<test_id>-message`.
pub(crate) fn notice_banner(
    test_id: &str,
    label: &str,
    message: String,
) -> impl IntoElement + use<> {
    view()
        .test_id(test_id)
        .gap(px(7.0))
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
                    text(label.to_owned())
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text(message)
                .test_id(&format!("{test_id}-message"))
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
}

/// A small pill naming a state a workflow is in, as [`held_back_pill`] does: `"Off"`.
pub(crate) fn state_pill(test_id: &str, label: &str) -> impl IntoElement + use<> {
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.5))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            text(label.to_owned())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::pill_warning_text()),
        )
}

/// A small pill naming the state a held-back workflow is in: `"Frozen"`, `"Needs sign-in"`.
pub(crate) fn held_back_pill(
    test_id: &str,
    hold: &store::WorkflowHold,
) -> impl IntoElement + use<> {
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.5))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            text(hold.label())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::pill_warning_text()),
        )
}
