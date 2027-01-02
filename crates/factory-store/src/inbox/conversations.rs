//! One Inbox item and one set of drafts per question round. Buttons
//! target the occurrence that drew them, even if the selection changes.
use super::{Inbox, inbox, permissions::PermissionContext};
use crate::{
    jobs::run_in_background,
    runs::{
        hold::{held_runs, resume_held_run},
        registry::runner_registry,
    },
    secrets::secrets,
    state::core,
};
use factory_config::{AttentionRequest, AttentionRequestBody, AttentionRequestKind};
use factory_secrets::{CancellationToken, RunSecretsCache, SecretResolver};
use factory_storage::{JournalStore, PersistedWorkflowRun};
use factory_types::AgentQuestion;
use factory_workflow_runtime::journal::Journal;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Checking,
    Saving,
}

impl Inbox {
    /// No more acknowledgements can arrive from this segment. Keep the
    /// drafts available for retry against the saved run. Checks still in
    /// flight will look up the new owner when they finish.
    pub(crate) fn release_unsaved_answers(&mut self, run: &str) {
        for item in &self.inbox.pending {
            if matches!(&item.body, AttentionRequestBody::Conversation { run_id, .. } if run_id == run)
                && self.sending_answers.get(&item.id) == Some(&Submission::Saving)
            {
                self.sending_answers.remove(&item.id);
                self.inbox_feedback = Some("Answers could not be saved. Send them again.".into());
            }
        }
    }

    pub(crate) fn file_questions(
        &mut self,
        ctx: &PermissionContext<'_>,
        run_id: &str,
        step_index: usize,
        id: &str,
        questions: &[AgentQuestion],
    ) -> Option<nsh_core::notifications::Notification> {
        let title = format!("Step {} · {}", step_index + 1, ctx.step_title);
        self.file_saved_request(AttentionRequest {
            id: id.to_owned(),
            kind: AttentionRequestKind::Question,
            agent: ctx.provider.clone(),
            project_name: ctx.project_name.into(),
            workflow_name: ctx.workflow_name.into(),
            context_label: crate::runs::run_context(ctx.workflow_name, ctx.work),
            run_number: ctx.run_number,
            machine_name: "This Mac".into(),
            inbox_title: title.clone(),
            inbox_subtitle: questions.first()?.question.clone(),
            menubar_title: format!("{} · {title}", ctx.project_name),
            menubar_subtitle: format!("{} #{}", ctx.workflow_name, ctx.run_number),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: "Waiting for answers".into(),
            why_text: "Answer each question to continue this conversation. You can edit any suggested answer.".into(),
            deadline_badge: None,
            timeout_footer: "The step timeout pauses while you answer. Reviews require separate approval.".into(),
            note_placeholder: String::new(),
            body: AttentionRequestBody::Conversation {
                run_id: run_id.into(),
                step_index,
                questions: questions.to_vec(),
            },
        })
    }

    pub(crate) fn restore_questions(&mut self, run: &PersistedWorkflowRun, journal: &Journal) {
        let host = journal.checkpoint().host();
        for (row, id, questions) in host.questions() {
            let title = run
                .view
                .steps
                .get(row)
                .map(|step| step.title.as_str())
                .or_else(|| host.rows[&row].path.id())
                .unwrap_or("Agent");
            let _ = self.file_questions(
                &PermissionContext {
                    project_name: &run.project_name,
                    workflow_name: &run.workflow_name,
                    work: run.work_key.as_ref(),
                    run_number: run.run_number,
                    step_title: title,
                    provider: host.conversations[&row].identity.provider.clone(),
                },
                &run.id,
                row,
                &id,
                questions,
            );
        }
    }

    pub(crate) fn close_questions(&mut self, run: &str, row: Option<usize>) -> Vec<String> {
        let ids = self
            .inbox
            .pending
            .iter()
            .filter(|item| {
                matches!(
                    &item.body,
                    AttentionRequestBody::Conversation { run_id, step_index, .. }
                        if run_id == run && row.is_none_or(|index| *step_index == index)
                )
            })
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        for id in &ids {
            self.conversation_drafts.remove(id);
            self.sending_answers.remove(id);
            self.inbox.settle(id, "No longer waiting", None);
        }
        if !ids.is_empty() {
            self.sync_inbox_selection_and_drafts();
        }
        ids
    }
}

pub fn answer_draft(id: &str, index: usize) -> String {
    inbox().with(|s| {
        s.conversation_drafts
            .get(id)
            .and_then(|drafts| drafts.get(index))
            .cloned()
            .unwrap_or_default()
    })
}

pub fn sending_answers(id: &str) -> bool {
    inbox().with(|s| s.sending_answers.contains_key(id))
}

pub fn set_answer_draft(id: &str, index: usize, value: String) {
    inbox().update(|s| {
        if s.sending_answers.contains_key(id) {
            return;
        }
        if let Some(AttentionRequestBody::Conversation { questions, .. }) =
            s.inbox.pending_by_id(id).map(|r| &r.body)
            && index < questions.len()
        {
            s.conversation_drafts
                .entry(id.into())
                .or_insert_with(|| vec![String::new(); questions.len()])[index] = value;
        }
    });
}

/// Sends the drafts for a pending round, from the Inbox or the run's chat area (BRUK-911),
/// whatever the Inbox has selected. A round already on its way or no longer pending is ignored,
/// so the answers reach the agent once.
pub fn send_answers(id: &str) {
    let Some((run, answers)) = inbox().with_untracked(|s| {
        if s.sending_answers.contains_key(id) {
            return None;
        }
        let AttentionRequestBody::Conversation { run_id, .. } = &s.inbox.pending_by_id(id)?.body
        else {
            return None;
        };
        Some((
            run_id.clone(),
            s.conversation_drafts.get(id).cloned().unwrap_or_default(),
        ))
    }) else {
        return;
    };
    if answers.is_empty() || answers.iter().any(|a| a.trim().is_empty()) {
        inbox().update(|s| s.inbox_feedback = Some("Answer every question before sending.".into()));
        return;
    }
    if let Err(message) = deliver(&run, id, answers) {
        inbox().update(|s| s.inbox_feedback = Some(message));
    }
}

pub(crate) fn sent(id: &str) {
    inbox().update(|s| {
        s.sending_answers.remove(id);
        s.conversation_drafts.remove(id);
        s.inbox.settle(id, "Answers sent", None);
        s.inbox_feedback = Some("Answers sent".into());
        s.sync_inbox_selection_and_drafts();
    });
    crate::identity::close_notification(id);
}

fn live_run(run: &str) -> Result<Option<crate::runs::registry::ActiveRun>, String> {
    let db = core().with_untracked(|c| c.db.clone());
    Ok(runner_registry()
        .lock()
        .map_err(|_| "Run unavailable")?
        .active_runs
        .get(run)
        .filter(|active| active.record.started_in(db.as_ref()))
        .cloned())
}

fn deliver(run: &str, id: &str, answers: Vec<String>) -> Result<(), String> {
    let project = match live_run(run)? {
        Some(active) => active.record.project_id,
        None => saved_project(run)?,
    };
    let resolver = secrets().with_untracked(|s| Arc::clone(&s.secret_resolver));
    let generation = resolver.generation();
    let worker = Arc::clone(&resolver);
    let run = run.to_owned();
    let id = id.to_owned();
    inbox().update(|s| {
        s.sending_answers.insert(id.clone(), Submission::Checking);
        s.inbox_feedback = Some("Checking answers for secrets…".into());
    });
    run_in_background(
        "Checking workflow answers for secrets",
        move || redact_answers(&worker, project, answers),
        move |result| {
            if !secrets().with_untracked(|s| Arc::ptr_eq(&s.secret_resolver, &resolver)) {
                return;
            }
            let pending = inbox().with_untracked(|s| {
                s.sending_answers.get(&id) == Some(&Submission::Checking)
                    && s.inbox.pending_by_id(&id).is_some()
            });
            if !pending {
                return;
            }
            let result = result
                .ok()
                .flatten()
                .filter(|_| generation == resolver.generation())
                .ok_or_else(|| {
                    "Could not check project secrets. Check access and send your answers again."
                        .to_owned()
                })
                .and_then(|redacted| submit_answers(&run, &id, project, redacted));
            match result {
                Ok(Delivery::Pending) => inbox().update(|s| {
                    s.sending_answers.insert(id, Submission::Saving);
                    s.inbox_feedback = Some("Saving answers…".into());
                }),
                Ok(Delivery::Saved { resume }) => {
                    sent(&id);
                    if resume {
                        resume_held_run(&run);
                    }
                }
                Err(message) => inbox().update(|s| {
                    s.sending_answers.remove(&id);
                    s.inbox_feedback = Some(message);
                }),
            }
        },
    );
    Ok(())
}

// After a restart the in-memory redactor can be empty. Repopulate it using the
// same project scope as the agent, off the UI thread and before serializing
// anything. Keep the drafts in the Inbox if any lookup failed.
pub(crate) fn redact_answers(
    resolver: &SecretResolver,
    project: u64,
    answers: Vec<String>,
) -> Option<Vec<String>> {
    if resolver.snapshot().db_instance_id.is_empty() {
        return None;
    }
    let resolved = resolver.resolve_for_execution(
        project,
        &mut RunSecretsCache::new(),
        &CancellationToken::new(),
    );
    if !resolved.failures.is_empty() {
        return None;
    }
    let redactor = resolver.handled_secrets().redactor();
    Some(
        answers
            .iter()
            .map(|answer| redactor.redact(answer))
            .collect(),
    )
}

fn saved_project(run: &str) -> Result<u64, String> {
    held_runs()
        .with_untracked(|held| {
            held.runs.get(run).map(|r| r.saved.project_id).or_else(|| {
                held.interrupted
                    .get(run)
                    .filter(|r| r.checking.is_none())
                    .map(|r| r.saved.project_id)
            })
        })
        .ok_or_else(|| "The run is no longer waiting or is being checked.".into())
}

enum Delivery {
    Pending,
    Saved { resume: bool },
}

/// Only a wait with no outstanding work automatically continues. An operator
/// pause, access hold or interruption keeps its normal release conditions.
fn submit_answers(
    run: &str,
    id: &str,
    project: u64,
    redacted: Vec<String>,
) -> Result<Delivery, String> {
    // Recheck ownership after the background lookup. The run may now be
    // active because another lane's answer resumed it, or have stopped.
    if let Some(active) = live_run(run)? {
        if active.record.project_id != project || !active.control.answer_questions(id, redacted) {
            return Err("This round is no longer accepting answers.".into());
        }
        active.work.gate_answered(id);
        return Ok(Delivery::Pending);
    }
    if saved_project(run)? != project {
        return Err("This run is no longer waiting for these answers.".into());
    }
    let db = core()
        .with_untracked(|c| c.db.clone())
        .ok_or("Run storage unavailable")?;
    let journal = db
        .lock()
        .map_err(|_| "Run storage unavailable")?
        .workflow_journal(project, run)
        .map_err(|e| e.to_string())?
        .ok_or("Missing checkpoint")?;
    let resume = journal.waiting_for_answers();
    if resume && crate::pause::blocked() {
        return Err(crate::pause::BLOCKED.into());
    }
    let updated = journal.answer_questions(id, &redacted, &JournalStore::new(db, project))?;
    held_runs().update(|held| {
        if let Some(item) = held.interrupted.get_mut(run) {
            item.revision = Some(updated.revision());
            item.journal = Some(Arc::new(updated));
        }
    });
    Ok(Delivery::Saved { resume })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_releases_unconfirmed_answers_for_retry_and_keeps_the_drafts() {
        let mut inbox = Inbox::default();
        let context = PermissionContext {
            project_name: "project",
            workflow_name: "workflow",
            work: None,
            run_number: 1,
            step_title: "Plan",
            provider: factory_types::AgentProviderId::from_static("claude"),
        };
        for (run, id, stage) in [
            ("one", "pending", Submission::Saving),
            ("one", "checking", Submission::Checking),
            ("two", "other", Submission::Saving),
        ] {
            inbox.file_questions(
                &context,
                run,
                0,
                id,
                &[AgentQuestion {
                    question: "When?".into(),
                    options: vec![],
                }],
            );
            inbox
                .conversation_drafts
                .insert(id.into(), vec!["Friday".into()]);
            inbox.sending_answers.insert(id.into(), stage);
        }
        inbox.release_unsaved_answers("one");
        assert!(inbox.inbox.pending_by_id("pending").is_some());
        assert_eq!(inbox.conversation_drafts["pending"], ["Friday"]);
        assert!(!inbox.sending_answers.contains_key("pending"));
        assert_eq!(inbox.sending_answers.len(), 2);
        assert!(inbox.inbox_feedback.unwrap().contains("Send them again"));
    }

    /// The open run's chat area answers the round it shows (BRUK-911): sending from there goes
    /// through the Inbox's own send path whether the Inbox has nothing selected or has another
    /// item selected, and the drafts are the round's, not the Inbox selection's.
    ///
    /// The store's unit tests have no task executor (only the app's core can install one), so a
    /// delivery that reaches the background secret check can't run here. The round's run is
    /// neither live nor saved, so the send stops at the run lookup, just before that check. That
    /// shows the send was not ignored for the selection, read the round's drafts and looked up
    /// its run. The exactly-once checks after the secret check are the runner's and the
    /// journal's, which have their own tests.
    #[test]
    fn the_run_view_sends_a_rounds_answers_whatever_the_inbox_has_selected() {
        let temp = tempfile::TempDir::new().unwrap();
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        crate::state::update_app_state(|s| {
            s.set(crate::tests::state_for(&temp.path().join("factory.db")));
        });
        let context = PermissionContext {
            project_name: "project",
            workflow_name: "Plan",
            work: None,
            run_number: 1,
            step_title: "Plan",
            provider: factory_types::AgentProviderId::from_static("claude"),
        };
        let question = |text: &str| AgentQuestion {
            question: text.into(),
            options: vec!["Friday".into(), "Monday".into()],
        };
        let runs = [
            (
                "run-911-view-nothing-selected",
                "round-911-nothing-selected",
            ),
            ("run-911-view-other-selected", "round-911-other-selected"),
        ];
        inbox().update(|s| {
            s.file_questions(
                &context,
                "run-911-elsewhere",
                0,
                "round-911-elsewhere",
                &[question("Elsewhere?")],
            );
            for (run, id) in runs {
                s.file_questions(&context, run, 0, id, &[question("When should it ship?")]);
            }
        });
        let send = |id: &str| {
            inbox().update(|s| s.inbox_feedback = None);
            send_answers(id);
            inbox().with_untracked(|s| s.inbox_feedback.clone())
        };

        let selections = [None, Some("round-911-elsewhere".to_owned())];
        for ((_, id), selected) in runs.into_iter().zip(selections) {
            inbox().update(|s| s.inbox_selected_id.clone_from(&selected));

            assert_eq!(
                send(id).as_deref(),
                Some("Answer every question before sending."),
                "sending {id} from the run view with no answer, while the Inbox has {selected:?} selected, should check the round's drafts"
            );

            set_answer_draft(id, 0, "Friday".into());
            assert_eq!(answer_draft(id, 0), "Friday");
            let feedback = send(id);
            assert!(
                feedback
                    .as_deref()
                    .is_some_and(|f| f.contains("no longer waiting")),
                "sending {id} from the run view, while the Inbox has {selected:?} selected, should deliver its answers to the round's run; Inbox feedback: {feedback:?}"
            );
            assert!(
                !sending_answers(id),
                "a round whose run can't take answers isn't left sending"
            );
            assert_eq!(
                answer_draft(id, 0),
                "Friday",
                "the round keeps its draft to send again"
            );
            assert_eq!(
                inbox().with_untracked(|s| s.inbox_selected_id.clone()),
                selected,
                "sending from the run view leaves the Inbox selection alone"
            );
        }
    }
}
