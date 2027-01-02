//! Run controls shared by the inspector, module views and steering area.
use factory_store as store;
use factory_types::GateChoice;
use factory_ui_common::controls::{button, input};
use factory_ui_common::module_slots::shown_module_view_card;
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::QuestionRound;
use nsh_core::prelude::*;

pub(super) fn module_tab_content(module_tab: Memo<Option<String>>) -> impl IntoElement {
    view().px(px(22.0)).pb(px(16.0)).child(dynamic(move || {
        match module_tab
            .get()
            .as_deref()
            .and_then(|tab| tab.split_once('/'))
        {
            Some((module, view_id)) => shown_module_view_card(module, view_id),
            None => view().into_element(),
        }
    }))
}

/// What one of a gate's choices keeps, for a gate that offers a parallel block's lanes (BRUK-178):
/// the choice's label over the files its lane changed, each with how many lines it gained and lost.
pub(super) fn gate_choice_files(choice: &GateChoice) -> impl IntoElement + use<> {
    let mut files = view()
        .test_id(&format!("wf-gate-choice-files-{}", choice.id))
        .gap(px(4.0))
        .pt(px(4.0))
        .child(
            text(choice.label.clone())
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if choice.files.is_empty() {
        files = files.child(
            text("No files changed")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    for file in &choice.files {
        files = files.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                // A long path wraps at its slashes beside its counts, which stay whole
                // (BRUK-232).
                .child(
                    text(file.path.clone())
                        .shrink_and_wrap()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(format!("+{}", file.additions))
                        .flex_shrink_0()
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .tabular_nums()
                        .text_color(palette::diff_add_text()),
                )
                .child(
                    text(format!("-{}", file.deletions))
                        .flex_shrink_0()
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .tabular_nums()
                        .text_color(palette::diff_del_text()),
                ),
        );
    }
    files
}

pub(super) fn start_gate_card(gate: &store::RunStartGate) -> impl IntoElement {
    let step_index = gate.step_index;
    let agent = store::agent_label(&gate.provider);
    let quoted = |servers: &[String]| -> String {
        let names: Vec<String> = servers.iter().map(|server| format!("'{server}'")).collect();
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        }
    };
    let within = |secs: Option<u64>| {
        secs.map_or_else(|| " in time".to_owned(), |secs| format!(" within {secs} s"))
    };
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(8.0));
    let message = match &gate.why {
        store::StartGateReason::McpServers { servers } => {
            let mut parts = vec![if servers.len() == 1 {
                format!(
                    "{agent} couldn't start MCP server {}, which this step needs.",
                    quoted(servers)
                )
            } else {
                format!(
                    "{agent} couldn't start MCP servers {}, which this step needs.",
                    quoted(servers)
                )
            }];
            if servers.len() == 1 {
                parts.push("Start the step again without it, or stop the run.".to_owned());
                actions = actions.child(gate_button(
                    "wf-mcp-start-without",
                    "Start Without It".to_owned(),
                    true,
                    move || store::start_run_step_without_mcp_servers(step_index),
                ));
            } else {
                parts.push(
                    "Start the step again without one of them, or without all of them, or stop the run."
                        .to_owned(),
                );
                for server in servers {
                    let chosen = server.clone();
                    actions = actions.child(gate_button(
                        "wf-mcp-start-without-one",
                        format!("Start Without '{server}'"),
                        false,
                        move || store::start_run_step_without_mcp_server(step_index, &chosen),
                    ));
                }
                actions = actions.child(gate_button(
                    "wf-mcp-start-without",
                    "Start Without All of Them".to_owned(),
                    true,
                    move || store::start_run_step_without_mcp_servers(step_index),
                ));
            }
            parts.join(" ")
        }
        store::StartGateReason::OpenTimedOut { after_secs } => {
            actions = actions.child(gate_button(
                "wf-open-try-again",
                "Try Again".to_owned(),
                true,
                move || store::try_run_step_again(step_index),
            ));
            format!(
                "{agent} didn't open the session{}. Try again, or stop the run.",
                within(*after_secs)
            )
        }
    };
    actions = actions.child(gate_button(
        "wf-mcp-stop-run",
        "Stop Run".to_owned(),
        false,
        store::stop_workflow_run,
    ));
    view()
        .test_id("wf-mcp-gate")
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(9.0))
        .rounded(px(8.0))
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
                    text("Waiting for you")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                ),
        )
        .child(
            text(message)
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(actions)
}

/// A button of a step's start gate: filled for the choice that gets the step going, outlined for
/// the others.
fn gate_button(
    test_id: &'static str,
    label: String,
    primary: bool,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let button = button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(7.5))
        .active(|s| s.opacity(0.85));
    if primary {
        button.bg(palette::nav_active_bg()).child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
    } else {
        button
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(label)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
    }
}

/// The question rounds the run's agents wait on (BRUK-911), answered here as in the Inbox: the
/// drafts and the sending are the round's, so either view sends them once and both stop asking.
pub(super) fn question_rounds_bar() -> impl IntoElement {
    // Read in place: copying the whole run view on every runner event isn't needed for this.
    let rounds = computed(store::workflow_run_question_rounds);
    view().px(px(22.0)).pt(px(8.0)).gap(px(10.0)).child(each(
        move || rounds.get(),
        |(_, round): &(String, QuestionRound)| round.id.clone(),
        |item, _| {
            let (title, round) = item.get_untracked();
            question_round_card(&title, &round).into_element()
        },
    ))
}

fn question_round_card(title: &str, round: &QuestionRound) -> impl IntoElement {
    let id = round.id.clone();
    let sending = computed(move || store::sending_answers(&id));
    let mut card = view()
        .test_id("wf-run-questions")
        .p(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::callout_amber_border())
        .bg(palette::callout_amber_bg())
        .gap(px(10.0))
        .child(
            text(format!("{title} · Waiting for answers"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::attempt_banner_text()),
        );
    for (index, item) in round.questions.iter().enumerate() {
        let mut entry = view().gap(px(6.0)).child(
            text(format!("{}. {}", index + 1, item.question))
                .shrink_and_wrap()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
        if !item.options.is_empty() {
            let mut choices = view().flex_row().flex_wrap().gap(px(6.0));
            for (option, label) in item.options.iter().enumerate() {
                let id = round.id.clone();
                let answer = label.clone();
                choices = choices.child(
                    button()
                        .test_id(&format!("wf-run-suggestion-{index}-{option}"))
                        .disabled(sending)
                        .accessibility_label(label.clone())
                        .on_press(move || store::set_answer_draft(&id, index, answer.clone()))
                        .max_w(relative(1.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text(label.clone())
                                .shrink_and_wrap()
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                );
            }
            entry = entry.child(choices);
        }
        let read = round.id.clone();
        let write = read.clone();
        card = card.child(
            entry.child(
                input(format!("Answer to {}", item.question))
                    .element_ref(&crate::run_page::focus(
                        format!("question-{}-{index}", round.id).as_str(),
                    ))
                    .test_id(&format!("wf-run-answer-{index}"))
                    .readonly(sending)
                    .placeholder("Type your answer…")
                    .value(move || store::answer_draft(&read, index))
                    .on_change(move |value: &str| {
                        store::set_answer_draft(&write, index, value.into())
                    })
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::field_border())
                    .bg(palette::control_bg())
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            ),
        );
    }
    let count = round.questions.len();
    let check = round.id.clone();
    let send = round.id.clone();
    card.child(
        view().flex_row().child(
            button()
                .test_id("wf-run-send-answers")
                .accessibility_label("Send Answers")
                .disabled(move || {
                    sending.get()
                        || (0..count)
                            .any(|index| store::answer_draft(&check, index).trim().is_empty())
                })
                .on_press(move || store::send_answers(&send))
                .px(px(14.0))
                .py(px(6.5))
                .rounded(px(7.0))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .disabled_style(|s| s.opacity(0.5))
                .child(
                    text("Send Answers")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        ),
    )
}

pub(super) fn composer(
    steer_draft: Signal<String>,
    target: impl IntoElement,
    label: impl Fn() -> String + Copy + 'static,
    submit: impl Fn() + Copy + 'static,
    disabled: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    let unavailable =
        computed(move || steer_draft.with(|text| text.trim().is_empty()) || disabled());
    view()
        .px(px(22.0))
        .pt(px(8.0))
        .pb(px(14.0))
        .gap(px(6.0))
        .child(target)
        .child(
            view()
                // Pressing Send leaves the box ready for the next note, as in a chat's composer.
                .focusable(false)
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .pl(px(12.0))
                .pr(px(6.0))
                .py(px(5.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::card_bg())
                .child(
                    input(label)
                        .test_id("wf-run-steer-input")
                        .element_ref(&factory_ui_common::run_focus::focus("steer"))
                        .value(move || steer_draft.get())
                        .on_change(move |value: &str| steer_draft.set(value.to_owned()))
                        .on_submit(move |_: &str| submit())
                        .placeholder("Steer this step — e.g. \"skip the e2e suite\"")
                        .flex_1()
                        .py(px(5.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("wf-run-steer-send")
                        .accessibility_label("Send")
                        .disabled(move || unavailable.get())
                        .on_press(submit)
                        .px(px(14.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .bg(palette::nav_active_bg())
                        .disabled_style(|s| s.bg(palette::segmented_track_bg()))
                        .child(
                            text("Send")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || {
                                    if unavailable.get() {
                                        palette::text_muted()
                                    } else {
                                        palette::nav_active_fg()
                                    }
                                }),
                        ),
                ),
        )
}
