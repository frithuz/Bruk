//! Draft fields live only for the lifetime of one Add or Edit dialog.
use factory_module_api::issues::{
    IssueFilterClause, IssueFilterQualifier, find_qualifier, standard,
};
use factory_store as store;
use factory_types::{IntakeError, IntakeId, IssueSourceKind, ProjectIntake, WorkKind};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::{SelectItem, SelectValue, button, input, select};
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
        let Some(source) = settings.sources.first() else {
            return;
        };
        let mut row = ProjectIntake::new("Intake 1", source.id.clone(), WorkKind::Issue);
        let mut index = 1;
        while settings.intakes.validate_name(row.id, &row.name).is_err() {
            index += 1;
            row.name = format!("Intake {index}");
        }
        row.workflow_name = Some("Fix issue".to_owned());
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
    let qualifiers = stored(
        settings
            .sources
            .get(&row.source_id)
            .map(|source| {
                store::issue_source_qualifiers(
                    &IssueSourceKind::Module(source.module_source_id.clone()),
                    row.kind,
                )
            })
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| {
                vec![
                    IssueFilterQualifier::new(standard::LABEL, "Has label", "Issue label")
                        .with_placeholder("e.g. security"),
                ]
            }),
    );
    let name = signal(row.name.clone());
    let draft_rule_label = signal(String::new());
    let draft_rule_workflow = signal(row.workflow_name.clone().unwrap_or_default());
    let draft_rule_qualifier = signal(qualifiers.with(|list| list[0].id.clone()));
    let draft_rule_negated = signal(false);
    let draft_rule_clauses = signal(row.filters.clone());
    let error = signal(None::<String>);
    let cancel = move || {
        store::clear_project_settings_messages();
        editor.0.set(None);
    };

    let current_clause = move || {
        let q = draft_rule_qualifier.get_untracked();
        let neg = draft_rule_negated.get_untracked();
        let val = draft_rule_label.get_untracked();
        qualifiers.with(|list| match find_qualifier(list, &q) {
            Some(qualifier) => IssueFilterClause::new(qualifier, val, neg),
            None => IssueFilterClause::standard(&q, val, neg),
        })
    };
    let stage_current_clause = move || {
        let clause = current_clause();
        if !clause.is_empty() {
            draft_rule_clauses.update(|list| append_clause(list, clause));
            draft_rule_label.set(String::new());
            draft_rule_negated.set(false);
        }
    };

    let save_rule = move || {
        let mut clauses = draft_rule_clauses.get_untracked();
        append_clause(&mut clauses, current_clause());
        let workflow = draft_rule_workflow.get_untracked();
        let apply = |draft: &mut ProjectIntake| {
            draft.name = name.get_untracked();
            draft.filters = clauses;
            draft.workflow_name = (!workflow.trim().is_empty()).then(|| workflow.trim().to_owned());
        };
        let mut rows = store::active_project_settings().intakes;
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
                if store::save_project_intakes(rows) {
                    editor.0.set(None);
                } else {
                    error.set(store::project_settings_error());
                }
            }
        }
    };

    let fields = view()
        .gap(px(10.0))
        .child(
            text("Name")
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
        .child(
            input()
                .test_id("ps-intake-name")
                .label("Intake name")
                .value(move || name.get())
                .on_change(move |v: &str| name.set(v.to_owned()))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        )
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
        .child(dynamic(move || {
            let staged = draft_rule_clauses.get();
            if staged.is_empty() {
                return view().into_element();
            }
            let mut chips = view().flex_row().flex_wrap().items_center().gap(px(6.0));
            for (idx, clause) in staged.iter().enumerate() {
                let label = clause.summary_in(&qualifiers.get());
                chips = chips.child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.5))
                        .py(px(3.5))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .child(
                            text(label)
                                .shrink_and_truncate()
                                .text_size(px(11.5))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            button()
                                .on_press(move || {
                                    draft_rule_clauses.update(|list| {
                                        if idx < list.len() {
                                            list.remove(idx);
                                        }
                                    });
                                })
                                .px(px(3.0))
                                .rounded(px(4.0))
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .child(
                                    text("×")
                                        .text_size(px(12.0))
                                        .text_color(palette::text_muted()),
                                ),
                        ),
                );
            }
            chips.into_element()
        }))
        .child(
            view()
                .flex_row()
                .items_end()
                .gap(px(10.0))
                .child(
                    view()
                        .gap(px(4.0))
                        .child(
                            text("Filter by")
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(qualifier_select(
                                    "ps-new-rule-qualifier",
                                    "Rule filter qualifier",
                                    qualifiers,
                                    draft_rule_qualifier,
                                    draft_rule_negated,
                                ))
                                .child(negate_toggle_button(
                                    "ps-new-rule-negate",
                                    qualifiers,
                                    draft_rule_qualifier,
                                    draft_rule_negated,
                                )),
                        ),
                )
                .child(dynamic(move || {
                    let q = draft_rule_qualifier.get();
                    let def = find_qualifier(&qualifiers.get(), &q).cloned();
                    let field_label = def
                        .as_ref()
                        .map_or_else(|| q.clone(), |def| def.field_label.clone());
                    let placeholder = def.and_then(|def| def.placeholder).unwrap_or_default();
                    view()
                        .flex_1()
                        .gap(px(4.0))
                        .child(
                            text(field_label)
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            input()
                                .test_id("ps-new-rule-label")
                                .value(move || draft_rule_label.get())
                                .on_change(move |v: &str| {
                                    draft_rule_label.set(v.to_owned());
                                })
                                .placeholder(placeholder)
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::card_inset_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        )
                }))
                .child(secondary_button(
                    "ps-new-rule-add-clause",
                    "+ And",
                    stage_current_clause,
                ))
                .child(
                    view()
                        .flex_1()
                        .gap(px(4.0))
                        .child(
                            text("Run workflow")
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            input()
                                .test_id("ps-new-rule-workflow")
                                .value(move || draft_rule_workflow.get())
                                .on_change(move |v: &str| {
                                    draft_rule_workflow.set(v.to_owned());
                                })
                                .placeholder("e.g. Fix issue")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::card_inset_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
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
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(secondary_button("ps-rule-cancel", "Cancel", cancel))
                .child(primary_button("ps-rule-save", "Save", save_rule)),
        );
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

fn append_clause(list: &mut Vec<IssueFilterClause>, clause: IssueFilterClause) {
    if !clause.is_empty()
        && !list
            .iter()
            .any(|item| item.dedupe_key() == clause.dedupe_key())
    {
        list.push(clause);
    }
}

fn qualifier_select(
    test_id: &'static str,
    accessibility_label: &'static str,
    qualifiers: Stored<Vec<IssueFilterQualifier>>,
    qualifier: Signal<String>,
    negated: Signal<bool>,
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
                let id = qualifier.get();
                find_qualifier(&qualifiers.get(), &id).map_or(id, |def| def.label.clone())
            })
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(test_id)
        .accessibility_label(accessibility_label)
        .items(move || {
            qualifiers.get()
                .into_iter()
                .map(|q| SelectItem::new(q.id, q.label))
                .collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(qualifier.get()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(raw) = value.as_deref() {
                let negatable = find_qualifier(&qualifiers.get(), raw)
                    .is_some_and(IssueFilterQualifier::negatable);
                qualifier.set(raw.to_owned());
                if !negatable {
                    negated.set(false);
                }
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

fn negate_toggle_button(
    test_id: &'static str,
    qualifiers: Stored<Vec<IssueFilterQualifier>>,
    qualifier: Signal<String>,
    negated: Signal<bool>,
) -> impl IntoElement {
    dynamic(move || {
        let q = qualifier.get();
        if !find_qualifier(&qualifiers.get(), &q).is_some_and(IssueFilterQualifier::negatable) {
            return view().into_element();
        }
        let is_negated = negated.get();
        button()
            .test_id(test_id)
            .accessibility_label(if is_negated {
                "Exclude matching issues"
            } else {
                "Include matching issues"
            })
            .on_press(move || negated.update(|n| *n = !*n))
            .h(px(30.0))
            .px(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if is_negated {
                palette::destructive_text()
            } else {
                palette::border_color()
            })
            .bg(if is_negated {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            })
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(if is_negated { "Not" } else { "Is" })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_negated {
                        palette::destructive_text()
                    } else {
                        palette::text_secondary()
                    }),
            )
            .into_element()
    })
}
