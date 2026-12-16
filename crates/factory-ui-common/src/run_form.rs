//! Run…: the form a run of a workflow starts from, built from the workflow's inputs, on the
//! Workflows page, in the workflow editor and on the project Workspace page.

use crate::controls::{button, combobox, input};
use factory_types::{WorkKey, WorkKind};
use nsh_base::{SelectEntry, SelectItem};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{long_text::TextInRow, palette};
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
            text("No inputs required.")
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

    let account_id = workflow_id.to_owned();
    card = card.child(dynamic(move || {
        let mut block = view().gap(px(8.0));
        for row in store::run_form_account_rows(&account_id) {
            block = block.child(crate::accounts::account_picker(
                prefix,
                row,
                false,
                store::set_run_form_account,
            ));
        }
        block
    }));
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
                    .disabled(move || {
                        blocked
                            || !store::run_form_missing(&ready_id).is_empty()
                            || store::run_form_account_rows(&ready_id)
                                .iter()
                                .any(|row| row.problem.is_some())
                    })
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

/// The same number can name different items across sources and work kinds.
fn issue_id(key: &WorkKey) -> String {
    format!(
        "{}-{}-{}",
        key.source_id.as_str(),
        key.kind.as_str(),
        key.number
    )
}

fn issue_input(
    prefix: &'static str,
    spec: &WorkflowInputSpec,
    kind: WorkKind,
) -> impl IntoElement + use<> {
    let (singular, plural) = match kind {
        WorkKind::Issue => ("Issue", "issues"),
        WorkKind::PullRequest => ("Pull request", "pull requests"),
    };
    let name = spec.name.clone();
    let picked = computed(move || store::run_form_issue(&name));
    let name = spec.name.clone();
    let search = computed(move || store::run_form_issue_search(&name));
    let name = spec.name.clone();
    let issues = computed(move || {
        let settings = store::active_project_settings();
        let sources = store::issue_sources();
        store::run_form_issues(&name, kind)
            .into_iter()
            .map(|(key, issue)| {
                let source = settings.sources.get(&key.source_id).map_or_else(
                    || key.source_id.as_str().to_owned(),
                    |source| store::issue_source_name(&sources, &source.module_source_id),
                );
                let reference = format!("{source} · {singular} {}", issue.reference());
                (key, reference, issue.title)
            })
            .collect::<Vec<_>>()
    });

    let test_prefix = format!("{prefix}-run-issue-{}", spec.name);
    let search_change = spec.name.clone();
    let search_close = spec.name.clone();
    let name = spec.name.clone();
    let picker = combobox(format!("Search {plural} for {}", spec.name))
        .input_test_id(format!("{prefix}-run-issue-search-{}", spec.name))
        .placeholder(format!("Search the project's {plural}"))
        .query(move || Some(SharedString::from(search.get())))
        .on_query_change(move |typed: &SharedString| {
            let next = crate::controls::picker_query(&search.get_untracked(), typed);
            // The store accepts a leading # for a title as well as a number.
            // The title in the native list has no such prefix.
            let query = next.trim_start_matches('#');
            store::set_run_form_issue_search(
                &search_change,
                if query.is_empty() || query.starts_with(|c: char| c.is_ascii_digit()) {
                    next
                } else {
                    query
                },
            )
        })
        .on_close(move || store::set_run_form_issue_search(&search_close, ""))
        .value(move || {
            Some(picked.with(|key| {
                key.iter()
                    .map(|k| SharedString::from(issue_id(k)))
                    .collect::<Vec<_>>()
            }))
        })
        .items(move || {
            let mut items = issues.with(|issues| {
                issues
                    .iter()
                    .map(|(key, reference, title)| {
                        let mut label = format!("{reference} {title}");
                        // A keyed tracker item (MKT-12) also matches its numeric ID.
                        if !label.contains(&format!("#{}", key.number)) {
                            label.push_str(&format!(" (#{})", key.number));
                        }
                        SelectItem::new(issue_id(key), label)
                    })
                    .collect::<Vec<_>>()
            });
            if let Some(key) = picked.get() {
                let id = issue_id(&key);
                if !items.iter().any(|item| item.value.as_str() == id) {
                    items.push(
                        SelectItem::new(id, format!("{} is unavailable", key.label()))
                            .disabled(true),
                    );
                }
                items.insert(0, SelectItem::new("", "None"));
            }
            items
        })
        .render_item(move |entry: &SelectEntry| {
            let row = view()
                .test_id(&format!("{test_prefix}-{}", entry.value))
                .gap(px(2.0));
            issues.with_untracked(|issues| {
                if let Some((_, reference, title)) = issues
                    .iter()
                    .find(|(key, _, _)| issue_id(key) == entry.value.as_str())
                {
                    row.child(
                        text(reference.clone())
                            .shrink_and_wrap()
                            .text_size(px(11.5))
                            .tabular_nums()
                            .text_color(palette::text_muted()),
                    )
                    .child(
                        text(title.clone())
                            .shrink_and_wrap()
                            .text_size(px(12.0))
                            .text_color(palette::text_primary()),
                    )
                } else {
                    row.child(
                        text(entry.title.clone())
                            .text_size(px(12.0))
                            .text_color(palette::text_primary()),
                    )
                }
            })
        })
        .empty(
            text(move || {
                if search.get().trim().is_empty() {
                    format!("No {plural} to pick. Sync the project from the Work Queue.")
                } else {
                    format!("No {plural} match “{}”.", search.get().trim())
                }
            })
            .text_size(px(11.0))
            .text_color(palette::text_muted())
            .p(px(8.0)),
        )
        .on_change(move |values: &Vec<SharedString>| {
            let Some(value) = values.first() else {
                return;
            };
            let key = if value.is_empty() {
                picked.get_untracked()
            } else {
                issues.with_untracked(|issues| {
                    issues
                        .iter()
                        .find(|(k, _, _)| issue_id(k) == value.as_str())
                        .map(|(k, _, _)| k.clone())
                })
            };
            if let Some(key) = key {
                store::toggle_run_form_issue(&name, &key);
            }
        });
    view()
        .gap(px(4.0))
        .child(input_label(spec, spec.type_label()))
        .child(picker)
}
