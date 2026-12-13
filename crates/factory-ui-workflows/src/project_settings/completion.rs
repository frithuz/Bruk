//! Completion choices belong to a tracker and work kind, shared by all their intakes.

use std::collections::BTreeMap;

use factory_module_api::{CancelToken, issues::TrackerState};
use factory_store as store;
use factory_types::{ProjectSourceId, WorkKind};
use factory_ui_kit::palette;
use nsh_core::prelude::*;

use super::{checkbox_line, grouped_card, primary_button, secondary_button, section_heading};

#[derive(Clone, PartialEq, Eq, Hash)]
struct Pair {
    project: String,
    source: ProjectSourceId,
    module: String,
    name: String,
    kind: WorkKind,
    saved: Option<BTreeMap<String, String>>,
}

fn tracked_pairs() -> Vec<Pair> {
    let settings = store::active_project_settings();
    let mut pairs = Vec::new();
    for source in settings.sources.iter() {
        let name = store::issue_source(&source.module_source_id).map_or_else(
            || source.module_source_id.clone(),
            |info| info.descriptor.name,
        );
        for kind in [WorkKind::Issue, WorkKind::PullRequest] {
            if settings.intakes.discovers(&source.id, kind) {
                pairs.push(Pair {
                    project: settings.project_name.clone(),
                    source: source.id.clone(),
                    module: source.module_source_id.clone(),
                    name: name.clone(),
                    kind,
                    saved: source.settings.completion_states(kind).cloned(),
                });
            }
        }
    }
    pairs
}

pub(super) fn section() -> impl IntoElement {
    let pairs = computed(tracked_pairs);
    view()
        .gap(px(12.0))
        .child(section_heading(
            "What counts as done",
            "Choose which states move work to Done on the next sync.",
        ))
        .child(when(
            move || pairs.get().is_empty(),
            || note("Enable an intake to choose completion states."),
        ))
        // A save replaces only its own row. Other open drafts stay intact.
        .child(each(
            move || pairs.get(),
            Pair::clone,
            |pair, _| pair_card(pair.get_untracked()),
        ))
}

fn note(message: impl Into<String>) -> impl IntoElement {
    text(message.into())
        .text_size(px(12.0))
        .text_color(palette::text_muted())
}

fn pair_card(pair: Pair) -> impl IntoElement {
    let kind = match pair.kind {
        WorkKind::Issue => "Issues",
        WorkKind::PullRequest => "Pull requests",
    };
    let id = format!("ps-done-{}-{}", pair.source.as_str(), pair.kind.as_str());
    let editing = signal(false);
    let summary = pair.saved.as_ref().map_or_else(
        || "Tracker’s final states".to_owned(),
        |states| states.values().cloned().collect::<Vec<_>>().join(", "),
    );
    grouped_card(&format!("{} · {kind}", pair.name))
        .test_id(&id)
        .child(
            view()
                .px(px(16.0))
                .pb(px(12.0))
                .gap(px(10.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(view().flex_1().min_w(px(0.0)).child(note(summary)))
                        .child(dynamic({
                            let id = id.clone();
                            move || {
                                let open = editing.get();
                                let label = if open { "Cancel" } else { "Edit" };
                                secondary_button(&format!("{id}-edit"), label, move || {
                                    editing.set(!open)
                                })
                                .into_element()
                            }
                        })),
                )
                .child(when(
                    move || editing.get(),
                    move || editor(pair.clone(), id.clone(), editing),
                )),
        )
}

fn editor(pair: Pair, id: String, editing: Signal<bool>) -> impl IntoElement {
    let result = signal(None);
    // Replacing the project, connection settings or editor invalidates its in-flight read.
    let module = pair.module.clone();
    let connection = computed(move || {
        let page = store::issue_source_page(&module);
        (page.source == module).then_some(page.values)
    });
    let request = pair.clone();
    effect(move || {
        connection.get();
        result.set(None);
        let cancel = CancelToken::new();
        let guard = cancel.clone();
        cleanup(move || cancel.cancel());
        store::tracker_states(
            &request.project,
            &request.source,
            request.kind,
            guard.clone(),
            move |answer| {
                if !guard.is_cancelled() {
                    result.try_set(Some(answer));
                }
            },
        );
    });
    dynamic(move || match result.get() {
        None => note("Loading tracker states…").into_element(),
        Some(Err(error)) => note(error).into_element(),
        Some(Ok(states)) => choices(&pair, &id, editing, states).into_element(),
    })
}

fn choices(
    pair: &Pair,
    id: &str,
    editing: Signal<bool>,
    states: Vec<TrackerState>,
) -> impl IntoElement {
    let selected = states
        .iter()
        .filter(|state| {
            pair.saved
                .as_ref()
                .map_or(state.is_final, |saved| saved.contains_key(&state.id))
        })
        .map(|state| (state.id.clone(), state.name.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut form = view().gap(px(8.0));
    if let Some(saved) = &pair.saved {
        for (key, name) in saved {
            if !selected.contains_key(key) {
                form = form.child(
                    text(format!(
                        "{name} is missing. Saving removes it from this selection."
                    ))
                    .text_size(px(12.0))
                    .text_color(palette::warning_text()),
                );
            }
        }
    }
    if states.is_empty() {
        return form.child(note("This tracker returned no states."));
    }
    let draft = signal(selected);
    for state in states {
        let test_id = format!("{id}-state-{}", state.id);
        form = form.child(dynamic(move || {
            let checked = draft.with(|d| d.contains_key(&state.id));
            let toggle = state.clone();
            checkbox_line(&test_id, &state.name, checked, move || {
                draft.update(|d| {
                    if d.remove(&toggle.id).is_none() {
                        d.insert(toggle.id.clone(), toggle.name.clone());
                    }
                });
            })
            .into_element()
        }));
    }
    let pair = pair.clone();
    form.child(when(
        move || draft.with(BTreeMap::is_empty),
        || {
            text("Choose at least one completion state.")
                .text_size(px(12.0))
                .text_color(palette::warning_text())
        },
    ))
    .child(view().flex_row().child(primary_button(
        &format!("{id}-save"),
        "Save",
        move || {
            let selection = draft.get_untracked();
            if !selection.is_empty()
                && store::active_project_settings().project_name == pair.project
                && store::save_project_completion_states(&pair.source, pair.kind, selection)
            {
                editing.try_set(false);
            }
        },
    )))
}
