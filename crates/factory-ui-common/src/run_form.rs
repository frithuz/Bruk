//! Run…: the form a run of a workflow starts from, built from the workflow's inputs, on the
//! Workflows page, in the workflow editor and on the project Workspace page.

use crate::controls::{button, input};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::palette;
use factory_workflows::WorkflowInputSpec;

/// Run… for the workflow `workflow_id`, named `workflow_name`: a text box for each text input,
/// its default filled in and a required one marked, and a pick of the project's issues for an
/// input of type `issue`. **Start** waits until every required input has a value, and while
/// `blocked` (the workflow is switched off or held back), which the page says beside it.
/// `on_cancel` closes it. Its test ids start with `prefix`: `<prefix>-run-card`,
/// `<prefix>-run-input-<name>`, `<prefix>-run-issue-search-<name>`,
/// `<prefix>-run-issue-<name>-<source>-<kind>-<number>` and `<prefix>-run-start`.
pub fn run_form_card(
    prefix: &'static str,
    workflow_id: &str,
    workflow_name: &str,
    blocked: bool,
    on_cancel: fn(),
) -> impl IntoElement + use<> {
    let inputs = store::run_form_inputs(workflow_id);
    let mut card = view()
        .test_id(&format!("{prefix}-run-card"))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_inset_bg())
        .gap(px(10.0))
        .child(
            text(format!("Run {workflow_name}"))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if inputs.is_empty() {
        card = card.child(
            text("It has no inputs: Start runs it as it is.")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    for spec in &inputs {
        card = card.child(if let Some(kind) = spec.work_kind {
            issue_input(prefix, spec, kind).into_element()
        } else {
            text_input(prefix, spec).into_element()
        });
    }

    let missing_id = workflow_id.to_owned();
    let start_id = workflow_id.to_owned();
    let ready_id = workflow_id.to_owned();
    card.child(
        text(move || {
            let missing = store::run_form_missing(&missing_id);
            if missing.is_empty() {
                String::new()
            } else {
                format!("Give it {} to start.", missing.join(", "))
            }
        })
        .text_size(px(11.5))
        .text_color(palette::text_muted()),
    )
    .child(
        view()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(6.0))
            .child(
                button()
                    .test_id(&format!("{prefix}-run-cancel"))
                    .accessibility_label("Cancel")
                    .on_press(on_cancel)
                    .px(px(9.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .child(
                        text("Cancel")
                            .text_size(px(11.5))
                            .text_color(palette::text_primary()),
                    ),
            )
            .child(
                button()
                    .test_id(&format!("{prefix}-run-start"))
                    .accessibility_label("Start")
                    .disabled(move || blocked || !store::run_form_missing(&ready_id).is_empty())
                    .disabled_style(|s| s.opacity(0.45))
                    .on_press(move || {
                        // What was given stays when the run doesn't start. A run that starts
                        // opens its run view in place of this page (BRUK-118).
                        store::start_run_from_form(&start_id);
                    })
                    .px(px(10.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .bg(palette::nav_active_bg())
                    .child(
                        text("Start")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::nav_active_fg()),
                    ),
            ),
    )
}

/// The label over an input's field: its name, marked when it's required, then its description.
fn input_label(spec: &WorkflowInputSpec, kind: &str) -> impl IntoElement + use<> {
    let mut label = spec.name.clone();
    if !kind.is_empty() {
        label.push_str(&format!(" · {kind}"));
    }
    if spec.needs_value() {
        label.push_str(" · required");
    }
    let mut block = view().gap(px(2.0)).child(
        text(label)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_secondary()),
    );
    if !spec.description.trim().is_empty() {
        block = block.child(
            text(spec.description.clone())
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    block
}

/// A text box for a text input, with its default filled in.
fn text_input(prefix: &'static str, spec: &WorkflowInputSpec) -> impl IntoElement + use<> {
    let name_value = spec.name.clone();
    let name_change = spec.name.clone();
    view().gap(px(4.0)).child(input_label(spec, "")).child(
        input(spec.name.clone())
            .test_id(&format!("{prefix}-run-input-{}", spec.name))
            .value(move || store::run_form_value(&name_value))
            .on_change(move |next: &str| store::set_run_form_value(&name_change, next))
            .placeholder(spec.default.clone().unwrap_or_default())
            .px(px(9.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::field_border())
            .bg(palette::control_bg())
            .text_size(px(12.0))
            .text_color(palette::text_primary()),
    )
}

/// A pick of the project's issues for an input of type `issue`: a search, and the issues it
/// finds, the picked one marked. Picking it again unpicks it.
fn issue_input(
    prefix: &'static str,
    spec: &WorkflowInputSpec,
    kind: factory_types::WorkKind,
) -> impl IntoElement + use<> {
    let name = spec.name.clone();
    let plural = match kind {
        factory_types::WorkKind::Issue => "issues",
        factory_types::WorkKind::PullRequest => "pull requests",
    };
    let search_value = spec.name.clone();
    let search_change = spec.name.clone();
    view()
        .gap(px(4.0))
        .child(input_label(spec, spec.type_label()))
        .child(
            input(format!("Search {plural} for {}", spec.name))
                .test_id(&format!("{prefix}-run-issue-search-{}", spec.name))
                .value(move || store::run_form_issue_search(&search_value))
                .on_change(move |next: &str| store::set_run_form_issue_search(&search_change, next))
                .placeholder(format!("Search the project's {plural}"))
                .px(px(9.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::control_bg())
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
        .child(dynamic(move || {
            let issues = store::run_form_issues(&name, kind);
            if issues.is_empty() {
                return view()
                    .child(
                        text(format!(
                            "No {plural} to pick. Sync the project from the Work Queue."
                        ))
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                    )
                    .into_element();
            }
            let settings = store::active_project_settings();
            let sources = store::issue_sources();
            let mut list = view().gap(px(3.0));
            for (key, issue) in issues {
                let source = settings.sources.get(&key.source_id).map_or_else(
                    || key.source_id.as_str().to_owned(),
                    |source| store::issue_source_name(&sources, &source.module_source_id),
                );
                let reference = format!(
                    "{source} · {} {}",
                    match key.kind {
                        factory_types::WorkKind::Issue => "Issue",
                        factory_types::WorkKind::PullRequest => "Pull request",
                    },
                    issue.reference()
                );
                let id = format!(
                    "{}-{}-{}",
                    key.source_id.as_str(),
                    key.kind.as_str(),
                    key.number
                );
                let input_name = name.clone();
                let picked_bg = name.clone();
                let picked_border = name.clone();
                let key_bg = key.clone();
                let key_border = key.clone();
                list = list.child(
                    button()
                        .test_id(&format!("{prefix}-run-issue-{name}-{id}"))
                        .accessibility_label(format!("{reference} {}", issue.title))
                        .on_press(move || {
                            store::toggle_run_form_issue(&input_name, &key);
                        })
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || {
                            if store::run_form_issue(&picked_border).as_ref() == Some(&key_border) {
                                palette::nav_active_bg()
                            } else {
                                palette::border_color()
                            }
                        })
                        .bg(move || {
                            if store::run_form_issue(&picked_bg).as_ref() == Some(&key_bg) {
                                palette::card_selected_bg()
                            } else {
                                palette::control_bg()
                            }
                        })
                        .child(
                            text(reference)
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            text(issue.title.clone())
                                .flex_1()
                                .text_size(px(11.5))
                                .text_color(palette::text_primary()),
                        ),
                );
            }
            list.into_element()
        }))
}
