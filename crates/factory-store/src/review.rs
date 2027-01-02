//! A review answers one occurrence. The live and suspended paths share
//! the same target, draft, choice validation, redaction and acknowledgement.
pub mod bookmarks;
pub mod drafts;
mod link;
use crate::{
    inbox::{conversations::redact_answers, inbox},
    jobs::run_in_background,
    runs::{
        hold::{held_runs, keep_held_gate_answer},
        registry::{GateKind, runner_registry},
        view::run_views,
    },
    secrets::secrets,
    shell::set_status_message,
    state::{core, runner},
};
pub use drafts::{draft, set_draft};
use factory_runner_api::{GateDecision, ReviewFailure as Failure, RunHandle};
use factory_workflows::{
    GateAnswer, RunStepStatus, WorkflowRunViewData,
    changes::ReviewSeal,
    run_description::review::{self, Effect, OptionShown},
};
pub use link::Original;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub project: u64,
    pub run: String,
    pub gate: String,
    pub row: usize,
    pub seal: Option<ReviewSeal>,
    pub held: bool,
    pub title: String,
    pub number: u32,
}

fn with_request<T>(gate: &str, read: impl FnOnce(&WorkflowRunViewData, Target) -> T) -> Option<T> {
    let bind = |view: &WorkflowRunViewData, project, run: &str, row: usize, held| {
        let step = view.steps.get(row)?;
        if view.execution_state.is_terminal()
            || step.status != RunStepStatus::NeedsApproval
            || step.gate_id.as_deref() != Some(gate)
        {
            return None;
        }
        Some(read(
            view,
            Target {
                project,
                run: run.into(),
                gate: gate.into(),
                row,
                held,
                title: step.title.clone(),
                number: view.run_number,
                seal: view.facts.changes.gates.get(gate).map(|s| s.seal()),
            },
        ))
    };
    if crate::demo_mode() {
        return run_views().with(|v| {
            let (run, view, row) = v.demo_runs.iter().find_map(|run| {
                let view = v.live_view(
                    &(run.project_name.clone(), run.workflow_name.clone()),
                    &run.id,
                )?;
                let row = view
                    .steps
                    .iter()
                    .position(|s| s.gate_id.as_deref() == Some(gate))?;
                Some((run, view, row))
            })?;
            bind(view, run.project_id, &run.id, row, false)
        });
    }
    let db = core().with_untracked(|s| s.db.clone());
    let live = runner_registry().lock().ok().and_then(|r| {
        let g = r.gates_by_id.get(gate)?;
        let rec = &r.active_runs.get(&g.run_id)?.record;
        (g.kind == GateKind::Review && rec.started_in(db.as_ref())).then(|| {
            (
                g.run_id.clone(),
                g.step_index,
                rec.project_id,
                (rec.project_name.clone(), rec.workflow_name.clone()),
            )
        })
    });
    // The same request can outlive the registration of its runner.
    // Follow both transitions through Pause and Resume, including
    // the gap before the new runner presents this occurrence again.
    if let Some((id, row, project, key)) = live {
        held_runs().with(|_| ());
        return run_views().with(|v| bind(v.live_view(&key, &id)?, project, &id, row, false));
    }
    run_views().with(|_| ());
    held_runs().with(|h| {
        let (r, row) = h.runs.values().find_map(|r| {
            let row = r
                .saved
                .view
                .steps
                .iter()
                .position(|s| s.gate_id.as_deref() == Some(gate))?;
            Some((r, row))
        })?;
        if r.record.resume.as_ref()?.gate_answers.contains_key(gate) {
            return None;
        }
        bind(&r.saved.view, r.saved.project_id, &r.saved.id, row, true)
    })
}

pub fn target(gate: &str) -> Option<Target> {
    with_request(gate, |_, t| t)
}

pub fn feedback(gate: &str) -> Option<String> {
    inbox().with(|s| s.review_feedback.get(gate).cloned())
}

pub fn sending(gate: &str) -> bool {
    inbox().with(|s| s.sending_reviews.contains(gate))
}

impl Target {
    pub fn options(&self) -> Vec<OptionShown> {
        self.options_for(&draft(&self.gate))
    }

    pub fn revision_preview(&self) -> Option<OptionShown> {
        let text = drafts::preview(self)?;
        self.options_for(&text)
            .into_iter()
            .find(|o| matches!(o.answer, GateAnswer::RequestChanges { .. }))
    }

    pub fn revises(&self) -> bool {
        self.options().iter().any(|o| o.effect == Effect::Revise)
    }

    fn options_for(&self, note: &str) -> Vec<OptionShown> {
        with_request(&self.gate, |view, now| {
            if now != *self {
                return vec![];
            }
            review::options(view, self.row, note)
        })
        .unwrap_or_default()
    }
}

/// A selection remains tied to its occurrence, even after a different
/// request becomes the only pending one.
pub(crate) fn displayed_gate() -> Result<Option<String>, Failure> {
    use crate::run_page::{self as nav, Screen, Selection};
    if let Screen::Changes(gate) = nav::screen() {
        // Latest changes can differ from the open review. Never fall
        // back to a selected step when the operator is reading them.
        return gate.map(Some).ok_or(Failure::Closed);
    }
    let Some(selected) = nav::selection() else {
        return Ok(None);
    };
    if let Selection::Gate(gate) = selected {
        return Ok(Some(gate));
    }
    nav::Active.with_untracked(|r| {
        let row = nav::module_row(r, &selected).ok_or(Failure::Closed)?;
        r.steps
            .get(row)
            .and_then(|s| s.gate_id.clone())
            .map(Some)
            .ok_or(Failure::Closed)
    })
}

pub fn saved(gate: &str) -> Option<GateAnswer> {
    held_runs().with(|h| {
        h.runs
            .values()
            .find_map(|r| r.record.resume.as_ref()?.gate_answers.get(gate).cloned())
    })
}

pub(crate) fn by_row(run: &str, row: usize, presented: Option<&str>, choice: Option<&str>) {
    let gate = presented
        .map(String::from)
        .or_else(|| crate::demo::runs::pending(run, Some(row)))
        .or_else(|| runner_registry().lock().ok()?.review_gate_for(run, row))
        .or_else(|| held_runs().with_untracked(|h| h.runs.get(run).map(|r| r.gate_id(row))));
    let Some(gate) = gate else {
        set_status_message(reason(Failure::Closed));
        return;
    };
    let Some(t) = target(&gate).filter(|t| t.row == row && t.run == run) else {
        reject(&gate, Failure::Closed);
        return;
    };
    let offered = t.options().into_iter().find(|o| match (&o.answer, choice) {
        (GateAnswer::Approve { .. }, None) => true,
        (GateAnswer::Choice { id, .. }, Some(c)) => c == id,
        _ => false,
    });
    if let Some(option) = offered {
        submit(&t, option.answer);
    } else if choice.is_none() {
        set_status_message(format!(
            "Run #{}'s review gate offers its own choices: pick one of them",
            t.number
        ));
    } else {
        reject(&gate, Failure::Invalid);
    }
}

fn reason(failure: Failure) -> &'static str {
    match failure {
        Failure::Closed => "This review is closed. Open the current request in Inbox.",
        Failure::Duplicate => "This review has already been answered or is being submitted.",
        Failure::Invalid => "That choice is unavailable. Open the current review and choose again.",
        Failure::Stale => {
            "The checkout changed after this request. Restore the reviewed version or start a new run for a fresh review."
        }
        Failure::Unavailable => {
            "The original review cannot be verified. Restore the checkout or start a new run for a fresh review."
        }
        Failure::Files => crate::artifacts::REJECTED,
        Failure::Storage => {
            "Bruk could not save the review. Check available storage and try again. Your draft is still here."
        }
    }
}

fn message(gate: &str, text: &str) {
    inbox().update(|s| {
        if s.inbox_selected_id.as_deref() == Some(gate) {
            s.inbox_feedback = Some(text.to_owned());
        }
        s.review_feedback.insert(gate.into(), text.to_owned());
    });
    set_status_message(text.to_owned());
}

pub(crate) fn reject(gate: &str, failure: Failure) {
    if failure == Failure::Files {
        crate::artifacts::refresh();
    }
    message(gate, reason(failure));
}

fn note_mut(answer: &mut GateAnswer) -> &mut Option<String> {
    match answer {
        GateAnswer::Approve { note }
        | GateAnswer::RequestChanges { note }
        | GateAnswer::Choice { note, .. } => note,
    }
}

fn live(t: &Target) -> Result<RunHandle, Failure> {
    let db = core().with_untracked(|s| s.db.clone());
    let reg = runner_registry().lock().map_err(|_| Failure::Storage)?;
    let gate = reg.gates_by_id.get(&t.gate).ok_or(Failure::Closed)?;
    let current = &reg.active_runs.get(&t.run).ok_or(Failure::Closed)?.record;
    if gate.run_id != t.run
        || gate.kind != GateKind::Review
        || gate.step_index != t.row
        || current.project_id != t.project
        || !current.started_in(db.as_ref())
    {
        return Err(Failure::Closed);
    }
    Ok(gate.control.clone())
}

pub fn submit(t: &Target, answer: GateAnswer) {
    send(t, answer, Reply::Direct);
}

pub fn send_preview(t: &Target, preview: &OptionShown) {
    if !drafts::reviewing(&t.gate)
        || t.revision_preview().as_ref() != Some(preview)
        || preview.effect != Effect::Revise
    {
        message(
            &t.gate,
            "The review changed. Check the latest preview before sending.",
        );
        return;
    }
    send(t, preview.answer.clone(), Reply::Revision);
}

#[derive(PartialEq)]
enum Reply {
    Direct,
    Revision,
    Discard,
}

fn send(t: &Target, mut answer: GateAnswer, reply: Reply) {
    let id = &t.gate;
    if sending(id) || inbox().with_untracked(|s| s.inbox.answered_by_id(id).is_some()) {
        reject(id, Failure::Duplicate);
        return;
    }
    if target(id).as_ref() != Some(t) {
        reject(id, Failure::Closed);
        return;
    }
    if !matches!(answer, GateAnswer::RequestChanges { .. })
        && t.review_data() == Original::Unreadable
    {
        reject(id, Failure::Unavailable);
        return;
    }
    let revision = reply == Reply::Revision;
    if !revision {
        let Some(choice) = t.options().into_iter().find(|o| o.answer == answer) else {
            reject(id, Failure::Invalid);
            return;
        };
        if choice.effect == Effect::Revise {
            drafts::show(t, true);
            return;
        }
        if drafts::count(id) > 0 {
            if matches!(answer, GateAnswer::Approve { .. }) {
                if reply != Reply::Discard {
                    drafts::discard_prompt(t.clone(), answer);
                    return;
                }
            } else {
                message(
                    id,
                    "This choice doesn’t request a revision. Remove your section notes first.",
                );
                return;
            }
        }
    }
    if crate::demo_mode() {
        return demo_answer(t, answer);
    }
    let control = if t.held {
        None
    } else {
        match live(t) {
            Ok(c) => Some(c),
            Err(e) => {
                reject(id, e);
                return;
            }
        }
    };
    let db = core().with_untracked(|s| s.db.clone());
    let engine = runner();
    let resolver = secrets().with_untracked(|s| s.secret_resolver.clone());
    let generation = resolver.generation();
    let worker = resolver.clone();
    let t = t.clone();
    let check = t.clone();
    inbox().update(|s| {
        s.sending_reviews.insert(t.gate.clone());
    });
    message(&t.gate, "Checking this review…");
    run_in_background(
        "Checking the original review",
        move || {
            if let Some(raw) = note_mut(&mut answer).take() {
                let presented = revision.then(|| raw.clone());
                let Some(mut safe) = redact_answers(&worker, check.project, vec![raw]) else {
                    return Ok(None);
                };
                if generation != worker.generation() {
                    return Ok(None);
                }
                let next = safe.pop();
                // Never silently send a preview that no longer matches
                // the redaction policy in effect at submission.
                if revision && next != presented {
                    return Ok(None);
                }
                *note_mut(&mut answer) = next;
            }
            let decision = GateDecision::from(&answer);
            if let Some(control) = control {
                control.submit_review(&check.gate, check.seal.as_ref(), decision)?;
            } else {
                let db = db.ok_or(Failure::Storage)?;
                let journal = db
                    .lock()
                    .map_err(|_| Failure::Storage)?
                    .workflow_journal(check.project, &check.run)
                    .map_err(|_| Failure::Storage)?
                    .ok_or(Failure::Unavailable)?;
                let host = journal.checkpoint().host();
                if host.gate_answers.contains_key(&check.gate) {
                    return Err(Failure::Duplicate);
                }
                if host.review_seals.get(&check.gate) != check.seal.as_ref() {
                    return Err(Failure::Stale);
                }
                if !matches!(answer, GateAnswer::RequestChanges { .. }) {
                    let seal = check.seal.as_ref().ok_or(Failure::Unavailable)?;
                    db.lock()
                        .map_err(|_| Failure::Storage)?
                        .check_held_review_files(check.project, &journal, &check.gate)
                        .map_err(|error| match error {
                            factory_storage::StorageError::ReviewFiles => Failure::Files,
                            factory_storage::StorageError::Journal(_) => Failure::Closed,
                            _ => Failure::Storage,
                        })?;
                    engine.verify_checkout(
                        host,
                        seal,
                        journal.checkpoint().checkout_policy(&check.gate),
                    )?;
                }
                journal
                    .answering(&check.gate, &answer)
                    .map_err(|_| Failure::Closed)?;
            }
            Ok(Some(answer))
        },
        move |result| {
            if !secrets().with_untracked(|s| Arc::ptr_eq(&s.secret_resolver, &resolver)) {
                return;
            }
            let id = &t.gate;
            inbox().update(|s| {
                s.sending_reviews.remove(id);
            });
            match result.unwrap_or(Err(Failure::Storage)) {
                Err(error) => reject(id, error),
                Ok(None) => message(
                    id,
                    "Could not check project secrets. Check access and try again. Your draft is still here.",
                ),
                Ok(Some(answer)) => {
                    if t.held {
                        if target(id).as_ref() != Some(&t) {
                            reject(id, Failure::Closed);
                            return;
                        }
                        if let Err(e) = keep_held_gate_answer(id, &GateDecision::from(&answer)) {
                            reject(id, e);
                            return;
                        }
                    } else if let Ok(mut reg) = runner_registry().lock() {
                        if let Some(run) = reg.active_runs.get(&t.run) {
                            run.work.gate_answered(id);
                        }
                        reg.gates_by_id.remove(id);
                    }
                    accepted(&t, answer);
                }
            }
        },
    );
}

pub(crate) fn demo_answer(t: &Target, mut answer: GateAnswer) {
    if !crate::demo_mode() || target(&t.gate).as_ref() != Some(t) {
        return reject(&t.gate, Failure::Closed);
    }
    if !matches!(answer, GateAnswer::RequestChanges { .. })
        && t.review_data() != Original::Available
    {
        return reject(&t.gate, Failure::Unavailable);
    }
    if let Some(note) = note_mut(&mut answer) {
        *note = secrets()
            .with_untracked(|s| s.secret_resolver.handled_secrets().redactor().redact(note));
    }
    match crate::demo::runs::decide(t, &answer) {
        Err(why) => reject(&t.gate, why),
        Ok(()) => {
            accepted(t, answer);
            crate::state::update_app_state(|s| s.refresh_demo_runs());
        }
    }
}

fn accepted(t: &Target, answer: GateAnswer) {
    let demo = crate::demo_mode();
    let id = &t.gate;
    let status = t.acknowledgement();
    let from_inbox = crate::active_view() == crate::ActiveView::Inbox
        && crate::inbox_selected_id().as_ref() == Some(id);
    inbox().update(|s| {
        let answered = match answer {
            GateAnswer::Approve { note } => s.inbox.approve_review(id, note.as_deref()),
            GateAnswer::RequestChanges { note } => s.inbox.request_changes(id, note.as_deref()),
            GateAnswer::Choice { id: choice, note } => {
                s.inbox.choose_review(id, &choice, note.as_deref())
            }
        };
        if !demo && let Some(answered) = answered {
            crate::identity::close_notification(answered.id);
        }
        s.review_notes.remove(id);
        s.review_feedback.insert(id.clone(), status.into());
        if s.inbox_selected_id.as_deref() == Some(id) {
            s.inbox_feedback = Some(status.into());
            s.sync_inbox_selection_and_drafts();
        }
    });
    link::accepted(t, from_inbox);
    acknowledgement(t);
}

fn acknowledgement(t: &Target) {
    let status = t.acknowledgement();
    set_status_message(format!("{status} · Run #{} · {}", t.number, t.title));
}
