//! A request is addressed by the waiting row and the original gate,
//! independent of the active job and tab.
use super::*;
use super::{controls, technical};
use factory_types::GateChoice;
use factory_ui_common::review::Surface;
use factory_workflows::RunStepStatus;

#[derive(Clone, PartialEq)]
struct Review {
    run: String,
    row: usize,
    // The row can stay selected from dispatch to completion. Reload
    // local files when it settles even if no review gate is involved.
    status: RunStepStatus,
    pending: bool,
    gate: Option<String>,
    choices: Vec<GateChoice>,
    target: Option<store::review::Target>,
    snapshot: bool,
    answered: bool,
}

impl Review {
    fn new(page: Page, row: usize) -> Option<Self> {
        page.run.with(|run| {
            let step = run.steps.get(row)?;
            let state = run.execution_state;
            let pending = step.status == RunStepStatus::NeedsApproval
                && !state.is_terminal()
                && state != RunExecutionState::Interrupted
                && (!state.is_held() || store::workflow_run_waiting_review_steps().contains(&row));
            let changes = &run.facts.changes;
            let snapshot = step.gate_id.as_ref().and_then(|key| changes.gates.get(key));
            Some(Self {
                run: page.id.get(),
                row,
                status: step.status,
                pending,
                gate: step.gate_id.clone(),
                choices: step.gate_choices.clone(),
                target: step
                    .gate_id
                    .as_deref()
                    .and_then(store::review::target)
                    .filter(|t| t.row == row && t.run == page.id.get()),
                snapshot: snapshot.is_some(),
                answered: step.gate_id.is_some()
                    && (step.status == RunStepStatus::Done
                        || page.description.with(|d| {
                            d.at_row(row)
                                .is_some_and(|v| v.consequence.choice.is_some())
                        })),
            })
        })
    }

    fn render(self, inside: Option<Surface>) -> AnyElement {
        let blocked = signal(true);
        let mut area = view().gap(px(8.)).min_w(px(0.));
        if self.pending && self.target.is_some() {
            area = area.child(inspector::label("Your review is needed"));
        }
        if inside.is_none() {
            let original = self.gate.is_some() && (self.pending || self.snapshot);
            let anchor = focus("look-at-change");
            let gate = self.gate.clone().filter(|_| original);
            area = area.child(
                inspector::link("Look at the change", move || {
                    nav::open(Screen::Changes(gate.clone()))
                })
                .element_ref(&anchor)
                .test_id("rp-look"),
            );
            let id = self.gate.clone();
            area = area.child(when(
                move || {
                    nav::Active.with(|run| {
                        let changes = &run.facts.changes;
                        let snapshot = id.as_ref().and_then(|key| changes.gates.get(key));
                        snapshot.is_some_and(|s| {
                            let latest = match &s.lane {
                                Some(path) => changes.lanes.get(path),
                                None => changes.latest.as_ref(),
                            };
                            latest.is_some_and(|latest| latest.key != s.key)
                        })
                    })
                },
                || {
                    view()
                        .gap(px(8.))
                        .min_w(px(0.))
                        .child(inspector::body(
                            "Work continued after this review was requested.",
                        ))
                        .child(inspector::link("See later changes", || {
                            nav::open(Screen::Changes(None))
                        }))
                },
            ));
        }
        area = area.child(factory_ui_common::artifacts::panel(
            store::artifacts::Source::Step {
                run: self.run,
                row: self.row,
                gate: self.gate.clone(),
            },
            blocked,
        ));
        if self.pending
            && let Some(target) = self.target
        {
            for choice in self.choices.iter().filter(|c| !c.files.is_empty()) {
                area = area.child(controls::gate_choice_files(choice));
            }
            area = area.child(factory_ui_common::review::controls(
                target,
                blocked,
                inside.unwrap_or(Surface::Inspector),
            ));
        }
        if let Some(id) = self.gate
            && !self.pending
        {
            area = area.child(dynamic(move || {
                if store::review::saved(&id).is_some() {
                    Some(inspector::body("Saved for resume"))
                } else if self.answered {
                    Some(inspector::body("This review has already been answered."))
                } else if inside.is_some() {
                    Some(inspector::body(
                        "This request is closed. Open Inbox to check for a current review.",
                    ))
                } else {
                    None
                }
            }));
        }
        area.into_element()
    }
}

/// Watch from outside the changing controls. Only move focus when
/// the decision under the keyboard disappears, never on a background
/// answer while the operator is working elsewhere.
fn decision_area(shown: Memo<Option<Review>>, surface: Surface) -> View {
    let anchor = element_ref();
    let inside = signal(false);
    anchor.on_focus_in(move || inside.set(true));
    anchor.on_focus_out(move || inside.set(false));
    effect(move || {
        let available = shown.with(|r| r.as_ref().is_some_and(|r| r.pending && r.target.is_some()));
        if !available && inside.get_untracked() && nav::arrival().2.is_none() {
            nav::request_focus(nav::Focus::from(if surface == Surface::Change {
                "decision"
            } else {
                "step-details"
            }));
        }
    });
    view().min_w(px(0.)).element_ref(&anchor)
}

pub(super) fn requests(page: Page, row: Memo<Option<usize>>) -> impl IntoElement {
    let review = computed(move || Review::new(page, row.get()?));
    let start = computed(move || {
        let row = row.get()?;
        if page.run.with(|run| run.execution_state.is_terminal()) {
            None
        } else {
            store::active_run_start_gate(row)
        }
    });
    let callout = computed(move || {
        page.run
            .with(|run| run.steps.get(row.get()?)?.next_callout.clone())
    });
    let requests = computed(move || {
        page.run.with(|run| {
            let Some(step) = row.get().and_then(|i| run.steps.get(i)) else {
                return vec![];
            };
            if run.execution_state.is_terminal() || run.facts.route.requests.is_empty() {
                return vec![];
            }
            let inbox = store::inbox_state();
            run.facts
                .route
                .requests
                .iter()
                .filter_map(|(id, path)| {
                    let item = inbox.pending_by_id(id)?;
                    (path == &step.node_path
                        && item.project_name == run.project_name
                        && item.run_number == run.run_number
                        && step.gate_id.as_ref() != Some(id)
                        && step.question_round.is_none())
                    .then(|| (id.clone(), item.inbox_title.clone()))
                })
                .collect::<Vec<_>>()
        })
    });
    decision_area(review, Surface::Inspector)
        .gap(px(8.))
        .child(dynamic(move || {
            start.with(|gate| {
                gate.as_ref()
                    .map(|g| controls::start_gate_card(g).into_element())
            })
        }))
        .child(dynamic(move || {
            callout
                .get()
                .filter(|(_, message)| !message.trim().is_empty())
                .map(|(title, message)| {
                    technical::next_callout_card(&title, &message).into_element()
                })
        }))
        .child(each(
            move || requests.get(),
            |(id, _)| id.clone(),
            |item, _| {
                let (id, title) = item.get_untracked();
                inspector::link(format!("{title} · Open in Inbox"), move || {
                    store::open_inbox_for_request(&id)
                })
                .test_id("rp-inbox-request")
            },
        ))
        .child(dynamic(move || match review.get() {
            Some(r) => r.render(None),
            None => inspector::link("Look at the change", || nav::open(Screen::Changes(None)))
                .test_id("rp-look")
                .element_ref(&focus("look-at-change"))
                .into_element(),
        }))
}

pub(super) fn decision(page: Page, gate: &str, surface: Surface) -> impl IntoElement + use<> {
    let gate = gate.to_owned();
    let shown = computed(move || {
        let row = page.run.with(|r| {
            r.steps
                .iter()
                .position(|s| s.gate_id.as_ref() == Some(&gate))
        })?;
        Review::new(page, row)
    });
    decision_area(shown, surface).child(dynamic(move || {
        match shown.get() {
        Some(r) => r.render(Some(surface)),
        None => inspector::body("This review is unavailable. Check Inbox for the current request or start a new run for a fresh review.").into_element(),
    }
    }))
}
