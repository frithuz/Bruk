//! Draft fields live only for the lifetime of one Add or Edit dialog.
use factory_module_api::issues::{
    IssueFilterClause, IssueFilterQualifier, effective_clauses, find_qualifier,
};
use factory_store::{
    self as store,
    accounts::{AccountChoices, AccountRow, workflow_accounts},
};
use factory_types::{
    IntakeError, IntakeId, IssueSourceKind, ProjectIntake, ProjectSourceId, WorkKind,
};
use factory_ui_common::accounts::account_picker;
use factory_ui_common::controls::{button, input, select};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::{SelectItem, SelectValue};
use nsh_core::prelude::*;

use super::{primary_button, secondary_button};

#[derive(Clone, Copy)]
pub(super) struct Editor(Signal<Option<(String, ProjectIntake)>>);

impl Editor {
    pub(super) fn new() -> Self {
        Self(signal(None))
    }

    pub(super) fn add(self) {
        let settings = store::active_project_settings();
        let source = settings
            .sources
            .iter()
            .find(|source| store::issue_source(&source.module_source_id).is_some());
        // A new intake can start before the project has any connections. Save resolves
        // the selected module to a real project identity after connection.
        let id = source.map_or_else(|| ProjectSourceId::new(""), |source| source.id.clone());
        let mut row = ProjectIntake::new("Intake 1", id, WorkKind::Issue);
        let mut index = 1;
        while settings.intakes.validate_name(row.id, &row.name).is_err() {
            index += 1;
            row.name = format!("Intake {index}");
        }

        store::clear_project_settings_messages();
        self.0.set(Some((settings.project_name, row)));
    }

    pub(super) fn edit(self, id: IntakeId) {
        let settings = store::active_project_settings();
        if let Some(row) = settings.intakes.get(id) {
            store::clear_project_settings_messages();
            self.0.set(Some((settings.project_name, row.clone())));
        }
    }

    pub(super) fn dialog(self) -> impl IntoElement {
        when(
            move || {
                self.0.with(|draft| {
                    draft.as_ref().is_some_and(|(project, _)| {
                        project == &store::active_project_settings().project_name
                    })
                })
            },
            move || {
                let (_, row) = self.0.get_untracked().expect("open intake editor");
                intake_dialog(self, row)
            },
        )
    }
}

fn intake_dialog(editor: Editor, row: ProjectIntake) -> impl IntoElement {
    let settings = store::active_project_settings();
    let id = row.id;
    let editing = settings.intakes.get(id).is_some();
    let title = if editing { "Edit Intake" } else { "Add Intake" };
    let initial = match settings.sources.get(&row.source_id) {
        Some(source) => source.module_source_id.clone(),
        None if editing => String::new(),
        None => store::issue_sources()
            .first()
            .map(|info| info.descriptor.id.as_str().to_owned())
            .unwrap_or_default(),
    };
    let module = signal(initial.clone());
    let kind = signal(supported_kind(&initial, row.kind).unwrap_or(row.kind));
    let name = signal(row.name.clone());
    let routing = Routing::new(module, kind, &row, editing);
    let accounts = signal(row.accounts.clone());
    let choices = computed(move || {
        workflow_accounts(
            &store::active_project_settings(),
            &routing.workflow.get(),
            &AccountChoices::new(),
            Some(&accounts.get()),
            true,
        )
    });
    let accept_done = signal(row.accept_done);
    let history = signal(row.accept_done && row.include_already_completed);
    let retries = signal(row.checkout_retries.to_string());
    let delay = signal(row.checkout_retry_delay_seconds.to_string());
    let question = format!("Delete “{}”?", row.name);
    let error = signal(None::<String>);
    let impact = deletion_impact(&row, &settings.intakes, &initial);
    let saved = stored((settings.project_name, settings.intakes));
    let delete = move || {
        let deleted = saved.with(|(project, rows)| store::delete_project_intake(project, rows, id));
        if deleted {
            editor.0.set(None);
        } else {
            error.set(store::project_settings_error());
        }
    };
    let cancel = move || {
        store::clear_project_settings_messages();
        editor.0.set(None);
    };

    let snapshot = move |action: &str| {
        let settings = store::active_project_settings();
        let selected = module.get_untracked();
        let Some(source) = settings.sources.by_module(&selected) else {
            error.set(Some(format!(
                "Connect a source before {action} this intake."
            )));
            return None;
        };
        let take = kind.get_untracked();
        if supported_kind(&selected, take) != Some(take) {
            error.set(Some("Choose an available source and work kind.".into()));
            return None;
        }
        let (clauses, workflow) = match routing.values() {
            Ok(values) => values,
            Err(message) => {
                error.set(Some(message.into()));
                return None;
            }
        };
        let checkout = if take == WorkKind::PullRequest {
            let Ok(count) = retries.get_untracked().trim().parse::<u8>() else {
                error.set(Some(IntakeError::InvalidRetries.to_string()));
                return None;
            };
            let Ok(seconds) = delay.get_untracked().trim().parse::<u8>() else {
                error.set(Some(IntakeError::InvalidRetryDelay.to_string()));
                return None;
            };
            Some((count, seconds))
        } else {
            None
        };
        let apply = |draft: &mut ProjectIntake| {
            if let Some((count, seconds)) = checkout {
                draft.checkout_retries = count;
                draft.checkout_retry_delay_seconds = seconds;
            }
            draft.source_id = source.id.clone();
            draft.kind = take;
            draft.name = name.get_untracked();
            draft.filters = clauses;
            draft.accounts = accounts.get_untracked();
            if draft.workflow_name != workflow {
                // Retain choices shared by both workflows. Don't carry a
                // hidden override into a later assignment on this intake.
                let active = choices.get_untracked();
                draft
                    .accounts
                    .retain(|provider, _| active.iter().any(|row| &row.provider == provider));
            }
            draft.workflow_name = workflow;
            draft.accept_done = accept_done.get_untracked();
            draft.include_already_completed = draft.accept_done && history.get_untracked();
        };
        let mut rows = settings.intakes;
        let result = if editing {
            rows.edit(id, apply)
        } else {
            let mut draft = row.clone();
            apply(&mut draft);
            rows.add(draft)
        };
        match result {
            Err(IntakeError::BlankName | IntakeError::DuplicateName(_)) => error.set(None),
            Err(problem) => error.set(Some(problem.to_string())),
            Ok(()) => {
                error.set(None);
                return Some(rows);
            }
        }
        None
    };

    let generation = signal(0_u64);
    let preview = signal(Preview::Idle);
    let source_values = computed(move || store::issue_source_page(&module.get()).values);
    // Observe raw edits, including blank filter rows that values() omits.
    effect(move || {
        name.with(|_| ());
        module.with(|_| ());
        source_values.with(|_| ());
        kind.get();
        routing.filters.with(|_| ());
        routing.workflow.with(|_| ());
        accounts.with(|_| ());
        accept_done.get();
        history.get();
        retries.with(|_| ());
        delay.with(|_| ());
        generation.update(|n| *n += 1);
        preview.set(Preview::Idle);
    });
    let preview_rule = {
        let snapshot = snapshot.clone();
        move || {
            generation.update(|n| *n += 1);
            let request = generation.get_untracked();
            let Some(rows) = snapshot("previewing") else {
                preview.set(Preview::Idle);
                return;
            };
            preview.set(Preview::Loading);
            store::preview_project_intake(id, rows, move |result| {
                // The worker can outlive this dialog or a subsequent Preview.
                if generation.try_get() == Some(request) {
                    preview.set(Preview::Finished(result));
                }
            });
        }
    };
    let save_rule = move || {
        if let Some(rows) = snapshot("saving") {
            if store::save_project_intakes(rows) {
                editor.0.set(None);
            } else {
                error.set(store::project_settings_error());
            }
        }
    };

    let fields = view()
        .gap(px(10.0))
        .child(draft_input("ps-intake-name", "Name", "Intake name", name))
        .child(dynamic(move || {
            let message = match store::active_project_settings()
                .intakes
                .validate_name(id, &name.get())
            {
                Ok(()) => return view().into_element(),
                Err(IntakeError::BlankName) => "Enter an intake name.",
                Err(_) => "This project already has an intake with that name.",
            };
            text(message)
                .test_id("ps-intake-name-error")
                .text_size(px(12.0))
                .text_color(palette::destructive_text())
                .into_element()
        }))
        .child(source_fields(module, kind, error, routing))
        .child(routing.fields())
        .child(dynamic(move || {
            if routing.workflow.get().is_empty() {
                return text("Choose a workflow to set the accounts for this intake.")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted())
                    .into_element();
            }
            let mut block = view().gap(px(8.0));
            for row in choices.get() {
                block = block.child(account_picker(
                    "ps-intake",
                    row,
                    true,
                    move |provider, id| {
                        accounts.update(|draft| {
                            if let Some(id) = id {
                                draft.insert(provider.clone(), id.to_owned());
                            } else {
                                draft.remove(provider);
                            }
                        });
                    },
                ));
            }
            block.into_element()
        }))
        .child(when(
            move || kind.get() == WorkKind::PullRequest,
            move || {
                view()
                    .flex_row()
                    .gap(px(12.0))
                    .child(draft_input(
                        "ps-intake-checkout-retries",
                        "Checkout retries (0–5)",
                        "Checkout retries",
                        retries,
                    ))
                    .child(draft_input(
                        "ps-intake-checkout-delay",
                        "Retry delay (10–60 seconds)",
                        "Retry delay in seconds",
                        delay,
                    ))
            },
        ))
        .child(dynamic(move || {
            let mut switches = view().child(super::toggle_row_with_id(
                Some("ps-intake-accept-done".into()),
                "Take done work back when it matches",
                "Matching completed work may run on every sync, even when nothing changes.",
                accept_done.get(),
                move || {
                    accept_done.update(|value| *value = !*value);
                    history.set(false);
                },
            ));
            if accept_done.get() {
                switches = switches.child(super::toggle_row_with_id(
                    Some("ps-intake-history".into()),
                    "Include work already done when enabled",
                    "When off, only work completed since you enabled repeats qualifies.",
                    history.get(),
                    move || history.update(|value| *value = !*value),
                ));
            }
            switches
        }))
        .child(dynamic(move || {
            preview_status(preview.get(), &routing.workflow.get(), choices.get())
        }))
        .child(when(
            move || error.get().is_some(),
            move || {
                text(move || error.get().unwrap_or_default())
                    .text_size(px(12.0))
                    .text_color(palette::destructive_text())
            },
        ));

    let panel = view()
        .test_id("ps-intake-dialog")
        .w_full()
        .max_w(px(640.0))
        .flex_shrink(1.0)
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .p(px(18.0))
        .gap(px(16.0))
        .child(
            text(title)
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(16.0))
                .text_color(palette::text_primary()),
        )
        .child(scroll().flex_shrink(1.0).child(fields))
        .child({
            let mut actions = view().flex_row().items_center().justify_end().gap(px(8.0));
            if editing {
                actions = actions
                    .child(delete_button("ps-intake-delete", "Delete…", move || {
                        factory_ui_common::confirmation::confirm_destructive(
                            question.clone(),
                            format!("{impact}\nActive runs continue and run history stays intact."),
                            "Delete Intake",
                            delete,
                        );
                    }))
                    .child(view().flex_1());
            }
            actions
                .child(secondary_button(
                    "ps-intake-preview",
                    "Preview",
                    preview_rule,
                ))
                .child(secondary_button("ps-rule-cancel", "Cancel", cancel))
                .child(primary_button("ps-rule-save", "Save", save_rule))
        });
    nsh_base::dialog()
        .label(title)
        .animation(nsh_core::ModalAnimation::None)
        .on_cancel(cancel)
        .child(
            view()
                .flex_1()
                .p(px(20.0))
                .items_center()
                .justify_center()
                .bg(rgba(0x00000055))
                .child(panel),
        )
}

#[derive(Clone, PartialEq, Eq)]
enum Preview {
    Idle,
    Loading,
    Finished(Result<factory_github::IntakePreview, String>),
}

fn draft_input(
    id: &'static str,
    label: &'static str,
    accessible_label: &'static str,
    value: Signal<String>,
) -> impl IntoElement {
    view()
        .flex_grow(1.0)
        .gap(px(6.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
        .child(
            input(accessible_label)
                .test_id(id)
                .value(move || value.get())
                .on_change(move |v: &str| value.set(v.to_owned()))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::card_inset_bg())
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        )
}

fn preview_status(
    state: Preview,
    workflow: &str,
    choices: Vec<AccountRow>,
) -> impl IntoElement + use<> {
    let matched = matches!(&state, Preview::Finished(Ok(result)) if result.eligible > 0);
    let (message, color, examples) = match state {
        Preview::Idle => return view().into_element(),
        Preview::Loading => ("Previewing…".to_owned(), palette::text_muted(), vec![]),
        Preview::Finished(Err(message)) => (
            format!("Preview failed. {message}"),
            palette::destructive_text(),
            vec![],
        ),
        Preview::Finished(Ok(result)) => {
            let counts = format!(
                "{} matching · {} eligible",
                result.matching, result.eligible
            );
            let message = if !result.complete {
                format!("Partial results · {counts} among items checked")
            } else if result.matching == 0 {
                "No matching work.".to_owned()
            } else {
                counts
            };
            (message, palette::text_secondary(), result.examples)
        }
    };
    let mut status = view().gap(px(4.0)).child(
        text(message)
            .test_id("ps-intake-preview-status")
            .text_size(px(12.0))
            .text_color(color),
    );
    if matched {
        let needs_setup = choices.iter().any(|row| row.problem.is_some());
        let note = if workflow.is_empty() {
            "These items need a workflow before they can start."
        } else if needs_setup {
            "Eligible items match this intake and will wait for account setup."
        } else {
            "Eligible items match this intake."
        };
        status = status.child(
            text(note)
                .test_id("ps-intake-preview-readiness")
                .text_size(px(12.0))
                .text_color(if needs_setup {
                    palette::warning_text()
                } else {
                    palette::text_secondary()
                }),
        );
        for row in choices {
            let detail = row.problem.unwrap_or_else(|| {
                format!(
                    "{} · {} ({})",
                    store::agent_label(&row.provider),
                    row.name,
                    row.source
                )
            });
            status = status.child(
                text(detail)
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            );
        }
    }
    for example in examples {
        status = status.child(
            text(format!("{} {}", example.identifier, example.title))
                .truncate()
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        );
    }
    status.into_element()
}

fn deletion_impact(
    row: &ProjectIntake,
    rows: &factory_types::ProjectIntakes,
    module: &str,
) -> String {
    if !row.enabled {
        return "This intake is off. Deleting it won’t change waiting work.".into();
    }
    if rows.iter().any(|other| {
        other.id != row.id
            && other.enabled
            && other.source_id == row.source_id
            && other.kind == row.kind
    }) {
        return "Waiting work goes to the first remaining intake it matches. Work with no match goes to Unmatched.".into();
    }
    let source = if module.is_empty() {
        row.source_id.as_str().to_owned()
    } else {
        super::source_name(module)
    };
    let kind = match row.kind {
        WorkKind::Issue => "issues",
        WorkKind::PullRequest => "pull requests",
    };
    format!(
        "This is the last enabled intake for {source} {kind}. Bruk will stop checking for them and clear waiting and unmatched {kind} from this source."
    )
}

fn delete_button(id: &str, label: &'static str, action: impl Fn() + 'static) -> impl IntoElement {
    button()
        .test_id(id)
        .accessibility_label(label)
        .on_press(action)
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(label)
                .text_size(px(12.5))
                .text_color(palette::destructive_text()),
        )
}

#[derive(Clone, Copy)]
struct Routing {
    qualifiers: Memo<Vec<IssueFilterQualifier>>,
    filters: Signal<Vec<IssueFilterClause>>,
    workflows: Memo<Vec<(String, String)>>,
    workflow: Signal<String>,
}

impl Routing {
    fn new(
        module: Signal<String>,
        kind: Signal<WorkKind>,
        row: &ProjectIntake,
        editing: bool,
    ) -> Self {
        let qualifiers = computed(move || {
            store::issue_source_qualifiers(&IssueSourceKind::Module(module.get()), kind.get())
        });
        let mut filters = row.filters.clone();
        if filters.is_empty()
            && let Some(first) = qualifiers.get().first()
        {
            filters.push(IssueFilterClause::raw(&first.id, "", false));
        }
        let saved = row.workflow_name.clone().unwrap_or_default();
        let existing = saved.clone();
        let workflows = computed(move || {
            let kind = kind.get();
            let mut choices = vec![(String::new(), "Unassigned".to_owned())];
            for entry in store::active_workflows_overview().workflows {
                if !entry.is_draft
                    && factory_workflows::intake_problem(&entry.inputs, kind).is_none()
                {
                    // Saved intakes can refer to a workflow by its id or by name.
                    let key = if existing == entry.id {
                        entry.id
                    } else {
                        entry.name.clone()
                    };
                    choices.push((key, entry.name));
                }
            }
            choices
        });
        let workflow =
            if !editing && workflows.with(|list| list.iter().any(|(id, _)| id == "Fix issue")) {
                "Fix issue".to_owned()
            } else {
                saved
            };
        Self {
            qualifiers,
            filters: signal(filters),
            workflows,
            workflow: signal(workflow),
        }
    }

    fn compatible(self) -> bool {
        self.workflows
            .with(|list| list.iter().any(|(id, _)| id == &self.workflow.get()))
    }

    fn selection_changed(self) {
        let qualifiers = self.qualifiers.get();
        self.filters.update(|rows| {
            rows.retain(|row| {
                find_qualifier(&qualifiers, &row.qualifier)
                    .is_some_and(|q| !row.negated || q.negatable())
            });
            if rows.is_empty()
                && let Some(first) = qualifiers.first()
            {
                rows.push(IssueFilterClause::raw(&first.id, "", false));
            }
        });
        if !self.compatible() {
            self.workflow.set(String::new());
        }
    }

    fn values(self) -> Result<(Vec<IssueFilterClause>, Option<String>), &'static str> {
        if !self.compatible() {
            return Err("Choose an available workflow or Unassigned.");
        }
        let qualifiers = self.qualifiers.get();
        let mut clauses = Vec::new();
        for row in self.filters.get() {
            let Some(q) = find_qualifier(&qualifiers, &row.qualifier)
                .filter(|q| !row.negated || q.negatable())
            else {
                return Err("Remove or change filters this source no longer supports.");
            };
            clauses.push(IssueFilterClause::new(q, row.value, row.negated));
        }
        let workflow = self.workflow.get();
        Ok((
            effective_clauses(&clauses),
            (!workflow.is_empty()).then_some(workflow),
        ))
    }

    fn fields(self) -> impl IntoElement {
        // Keep the text inputs mounted while typing.
        let ids = computed(move || {
            self.filters
                .with(|rows| rows.iter().map(|r| r.qualifier.clone()).collect::<Vec<_>>())
        });
        view()
            .gap(px(8.0))
            .child(
                text("Filters")
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            )
            .child(dynamic(move || {
                let qualifiers = self.qualifiers.get();
                let mut fields = view().gap(px(6.0));
                for (index, id) in ids.get().iter().enumerate() {
                    let qualifier = find_qualifier(&qualifiers, id);
                    fields = fields.child(self.filter_row(index, qualifier));
                }
                if let Some(first) = qualifiers.first() {
                    let id = first.id.clone();
                    fields = fields.child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(secondary_button(
                                "ps-new-rule-add-clause",
                                "+ Add Filter",
                                move || {
                                    self.filters.update(|rows| {
                                        rows.push(IssueFilterClause::raw(&id, "", false))
                                    });
                                },
                            ))
                            .child(
                                text("Work must match all filters.")
                                    .text_size(px(12.0))
                                    .text_color(palette::text_muted()),
                            ),
                    );
                } else {
                    fields = fields.child(
                        text("No filters available.")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    );
                }
                fields
            }))
            .child(
                text("Workflow")
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            )
            .child(picker(
                "ps-new-rule-workflow",
                "Choose workflow",
                move || self.workflows.get(),
                move || self.workflow.get(),
                move |raw| self.workflow.set(raw.to_owned()),
            ))
    }

    fn filter_row(
        self,
        index: usize,
        qualifier: Option<&IssueFilterQualifier>,
    ) -> impl IntoElement {
        let test_id = |name: &str| {
            if index == 0 {
                format!("ps-new-rule-{name}")
            } else {
                format!("ps-new-rule-{name}-{index}")
            }
        };
        let filters = self.filters;
        let mut row = view().flex_row().items_center().gap(px(8.0)).child(picker(
            &test_id("qualifier"),
            "Choose filter",
            move || {
                self.qualifiers
                    .get()
                    .into_iter()
                    .map(|q| (q.id, q.label))
                    .collect()
            },
            move || {
                filters.with(|rows| {
                    rows.get(index)
                        .map(|r| r.qualifier.clone())
                        .unwrap_or_default()
                })
            },
            move |raw| {
                let negatable = find_qualifier(&self.qualifiers.get(), raw)
                    .is_some_and(IssueFilterQualifier::negatable);
                filters.update(|rows| {
                    if let Some(row) = rows.get_mut(index) {
                        row.qualifier = raw.to_owned();
                        row.negated &= negatable;
                    }
                });
            },
        ));
        if qualifier.is_some_and(IssueFilterQualifier::negatable) {
            row = row.child(secondary_toggle(&test_id("negate"), filters, index));
        }
        row.child(
            input(qualifier.map_or_else(|| "Filter value".to_owned(), |q| q.field_label.clone()))
                .test_id(&test_id("label"))
                .value(move || {
                    filters
                        .with(|rows| rows.get(index).map(|r| r.value.clone()).unwrap_or_default())
                })
                .on_change(move |v: &str| {
                    filters.update(|rows| {
                        if let Some(row) = rows.get_mut(index) {
                            row.value = v.to_owned();
                        }
                    })
                })
                .placeholder(
                    qualifier
                        .and_then(|q| q.placeholder.clone())
                        .unwrap_or_default(),
                )
                .flex_1()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(secondary_button(&test_id("remove"), "Remove", move || {
            filters.update(|rows| {
                if index < rows.len() {
                    rows.remove(index);
                }
            })
        }))
    }
}

fn supported_kind(module: &str, preferred: WorkKind) -> Option<WorkKind> {
    let kinds = store::issue_source(module)?.descriptor.work_kinds;
    if kinds.contains(&preferred) {
        Some(preferred)
    } else {
        kinds.first().copied()
    }
}

fn source_fields(
    module: Signal<String>,
    kind: Signal<WorkKind>,
    error: Signal<Option<String>>,
    routing: Routing,
) -> impl IntoElement {
    let form = super::SettingsFormState::new();
    let original = stored(store::active_project_settings().sources);
    let source = picker(
        "ps-intake-source",
        "Intake source",
        source_options,
        move || module.get(),
        move |id| {
            form.reset();
            error.set(None);
            if let Some(next) = supported_kind(id, kind.get_untracked()) {
                kind.set(next);
            }
            module.set(id.to_owned());
            routing.selection_changed();
        },
    );
    view().gap(px(6.0))
        .child(text("Source").text_size(px(12.0)).text_color(palette::text_secondary()))
        .child(source)
        .child(dynamic(move || {
            let id = module.get();
            let Some(info) = store::issue_source(&id) else {
                let message = store::issue_source_unavailable(&IssueSourceKind::Module(id.clone()))
                    .filter(|_| !id.is_empty())
                    .unwrap_or_else(|| "Choose an available source or enable its module in Settings.".into());
                return text(message).test_id("ps-intake-source-error")
                    .text_size(px(12.0)).text_color(palette::warning_text()).into_element();
            };
            let mut fields = view().gap(px(8.0));
            if info.descriptor.work_kinds.len() > 1 {
                fields = fields.child(take_picker(kind, error, routing));
            }
            let settings = store::active_project_settings();
            let source = settings.sources.by_module(&id);
            if let Some(message) = source.and_then(|s| s.settings.last_error.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
                fields = fields.child(text(format!("Sync error · {message}"))
                    .test_id("ps-intake-source-error").text_size(px(12.0)).text_color(palette::warning_text()));
            }
            if source.is_none() {
                fields = fields.child(view().items_start().gap(px(6.0))
                    .child(text("Connect this source to the project. The connection stays if you cancel the intake.")
                        .text_size(px(12.0)).text_color(palette::text_secondary()))
                    .child(secondary_button("ps-intake-connect", "Connect", move || {
                        error.set(None);
                        store::set_project_issue_source(IssueSourceKind::Module(id.clone()));
                    })));
            } else if original.with(|sources| sources.by_module(&id).is_none()) {
                store::ensure_issue_source_page(&id);
                let page = store::issue_source_page(&id);
                if let Some(message) = page.error.clone() {
                    fields = fields.child(text(message).text_size(px(12.0)).text_color(palette::destructive_text()));
                }
                fields = fields.child(super::source_form("ps-intake-setting", &id, page, form));
            }
            fields.into_element()
        }))
}

fn source_options() -> Vec<(String, String)> {
    let settings = store::active_project_settings();
    store::issue_sources()
        .into_iter()
        .map(|info| {
            let id = info.descriptor.id.as_str();
            let label = if settings.sources.by_module(id).is_some() {
                super::source_title(id, &store::issue_source_page(id), &settings.github_repo)
            } else {
                info.descriptor.name
            };
            (id.to_owned(), label)
        })
        .collect()
}

fn take_picker(
    kind: Signal<WorkKind>,
    error: Signal<Option<String>>,
    routing: Routing,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            text("Take")
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
        .child(picker(
            "ps-intake-kind",
            "Take",
            || {
                vec![
                    (WorkKind::Issue.as_str().into(), "Issues".into()),
                    (
                        WorkKind::PullRequest.as_str().into(),
                        "Pull requests".into(),
                    ),
                ]
            },
            move || kind.get().as_str().to_owned(),
            move |raw| {
                if let Ok(next) = raw.parse() {
                    error.set(None);
                    kind.set(next);
                    routing.selection_changed();
                }
            },
        ))
}

fn picker(
    test_id: &str,
    accessibility_label: &'static str,
    options: impl Fn() -> Vec<(String, String)> + Copy + 'static,
    value: impl Fn() -> String + Copy + 'static,
    change: impl Fn(&str) + 'static,
) -> impl IntoElement {
    let trigger = view()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                let selected = value();
                options()
                    .into_iter()
                    .find(|(id, _)| id == &selected)
                    .map_or_else(|| accessibility_label.to_owned(), |(_, label)| label)
            })
            .test_id(&format!("{test_id}-label"))
            .shrink_and_truncate()
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(test_id)
        .accessibility_label(accessibility_label)
        .items(move || {
            options().into_iter().map(|(id, label)| SelectItem::new(id, label)).collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(value()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(raw) = value.as_deref() {
                change(raw);
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class(
            "px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium",
        )
        .trigger(trigger)
}

fn secondary_toggle(
    test_id: &str,
    filters: Signal<Vec<IssueFilterClause>>,
    index: usize,
) -> impl IntoElement {
    let is_negated = move || filters.with(|rows| rows.get(index).is_some_and(|row| row.negated));
    nsh_base::toggle()
        .test_id(test_id)
        .accessibility_label("Exclude matching work")
        .pressed(is_negated)
        .focus_visible(factory_ui_common::controls::focus_ring)
        .on_change(move |negated: &bool| {
            filters.update(|rows| {
                if let Some(row) = rows.get_mut(index) {
                    row.negated = *negated;
                }
            })
        })
        .h(px(30.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(move || {
            if is_negated() {
                palette::destructive_text()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_negated() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || if is_negated() { "Not" } else { "Is" })
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_negated() {
                        palette::destructive_text()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}
