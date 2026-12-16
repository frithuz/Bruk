//! The only path from an interrupted run to another dispatch. No recovery
//! work happens until a person explicitly requests it.
use super::{Interrupted, Journal, Phase, runner_registry};
use crate::{
    inbox::{inbox, setup::close_notifications},
    jobs::run_in_background,
    runs::{hold::held_runs, spawn, view::run_views},
    state::core,
};
use factory_module_api::CancelToken;
use factory_storage::JournalStore;
use factory_workflow_runtime::{
    execution::VisitResult,
    journal::{OperationId, Verification},
};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryAction {
    pub summary: String,
    pub retry: Option<OperationId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryBanner {
    pub run_id: String,
    pub summary: String,
    pub operations: Vec<RecoveryAction>,
    pub error: Option<String>,
    pub busy: bool,
    pub can_recover: bool,
    pub can_continue: bool,
}

impl Interrupted {
    fn banner(&self) -> RecoveryBanner {
        let mut banner = RecoveryBanner {
            run_id: self.saved.id.clone(),
            summary: "Interrupted".into(),
            operations: vec![],
            error: self.error.clone(),
            busy: self.checking.is_some(),
            can_recover: false,
            can_continue: false,
        };
        let Some(journal) = &self.journal else {
            return banner;
        };
        let point = journal.checkpoint();
        let visits = point.state().snapshot.history();
        let completed = visits
            .iter()
            .filter(|v| matches!(v.result, VisitResult::Completed(_)))
            .count();
        banner.summary = format!(
            "Interrupted · {completed} completed · checkpoint {}",
            journal.revision()
        );
        let ready = journal.phase() == Phase::Interrupted
            && !journal.issued().iter().any(|r| r.uncertain());
        banner.can_continue = self.checking.is_none() && ready;
        banner.can_recover = self.checking.is_none() && !ready;
        for visit in visits.iter().filter(|v| v.result == VisitResult::Pending) {
            let work = &visit.work;
            let id = &work.id;
            let action = format!("{} · {}", id.path, work.src);
            let Some(request) = journal.issued().iter().find(|r| r.work == *id) else {
                let state = if point.host().buffered.iter().any(|(w, _)| w == id) {
                    "Result saved"
                } else if work.src.starts_with("composite/") {
                    "In progress"
                } else {
                    "Waiting to start"
                };
                banner.operations.push(RecoveryAction {
                    summary: format!("{action} · {state}"),
                    retry: None,
                });
                continue;
            };
            let outcome = match request.evidence().map(|e| &e.outcome) {
                Some(Verification::Completed(_)) => "Verified complete",
                Some(Verification::Failed(_)) => "Verified execution error",
                Some(Verification::NeverExecuted) if work.gate_id().is_some() => {
                    "Waiting for an answer"
                }
                Some(Verification::NeverExecuted) => "Verified not started",
                None if self.checking.is_some() => "Checking the saved operation…",
                None => "Awaiting verification",
                _ => "Outcome unknown",
            };
            if point.host().conversation(id).is_some()
                && request.uncertain()
                && request.evidence().is_some()
            {
                banner.operations.push(RecoveryAction {
                    summary: format!("{action} · The agent may have received the reply. Stop this run and start a new one."),
                    retry: None,
                });
                continue;
            }
            let retry = (self.checking.is_none()
                && journal.phase() == Phase::Interrupted
                && request.uncertain()
                && request.evidence().is_some())
            .then(|| request.operation_id());
            banner.operations.push(RecoveryAction {
                retry,
                summary: format!(
                    "{action} · {} · target {} · attempt {} · {outcome}",
                    request.destination.provider(),
                    request.destination.target_hint(),
                    id.attempt
                ),
            });
        }
        banner
    }
}

pub fn active_recovery_banner() -> Option<RecoveryBanner> {
    run_views().with(|views| {
        let key = &views.active_workflow_run_key;
        let view = views.workflow_runs_detail.get(key)?;
        if view.execution_state != factory_workflows::RunExecutionState::Interrupted {
            return None;
        }
        held_runs().with(|held| {
            held.interrupted
                .values()
                .find(|run| {
                    let saved = &run.saved;
                    saved.project_name == key.0
                        && saved.workflow_name == key.1
                        && saved.run_number == view.run_number
                })
                .map(Interrupted::banner)
        })
    })
}

pub fn recover_run(id: &str) {
    begin(id, Action::Verify);
}

pub fn continue_recovered_run(id: &str) {
    begin(id, Action::Continue);
}

pub fn confirm_uncertain_retry(id: &str, operation: OperationId) {
    begin(id, Action::Retry(operation));
}

#[derive(Clone, Copy)]
enum Action {
    Verify,
    Retry(OperationId),
    Continue,
}

fn idle(id: &str) -> bool {
    runner_registry()
        .lock()
        .is_ok_and(|reg| !reg.active_runs.contains_key(id))
}

fn begin(id: &str, action: Action) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.interrupted.get(id).cloned()) else {
        return;
    };
    if run.checking.is_some() || !idle(id) {
        return;
    }
    let Some(journal) = run.journal else {
        return;
    };
    let saved = run.saved;
    let project = saved.project_name;
    let number = saved.run_number;
    let prepared =
        spawn::recovery_request(&project, number, &journal).and_then(|(request, live)| {
            let db = core()
                .with_untracked(|c| c.db.clone())
                .ok_or("Run storage is unavailable")?;
            if saved.project_id != request.project_id || saved.work_key != request.work_key {
                return Err("Restore the original project and work item before recovery.".into());
            }
            Ok((request, live, JournalStore::new(db, saved.project_id)))
        });
    let (request, live, store) = match prepared {
        Ok(setup) => setup,
        Err(error) => {
            failed(id, None, error);
            return;
        }
    };
    use crate::runs::audit;
    let event = match action {
        Action::Verify => audit::request("verify", "recovery"),
        Action::Retry(id) => {
            audit::request("retry", "recovery").field("operation_id", id.to_string())
        }
        Action::Continue => audit::request("continue", "recovery"),
    };
    audit::record(id, event);
    let cancel = CancelToken::new();
    let worker = cancel.clone();
    let runner = crate::state::runner();
    held_runs().update(|held| {
        if let Some(item) = held.interrupted.get_mut(id) {
            item.checking = Some(cancel.clone());
            item.error = None;
        }
    });
    let id = id.to_owned();
    let mut journal = Arc::unwrap_or_clone(journal);
    run_in_background(
        "Checking an interrupted workflow",
        move || {
            let span = request
                .agent_modules
                .telemetry()
                .and_then(|t| factory_runner_api::telemetry::recovery(&t, &journal));
            let access = runner.recovery(&request, &worker);
            let result = if !idle(journal.run_id()) {
                Err("The previous worker is still running.".into())
            } else {
                match action {
                    Action::Retry(operation) => journal
                        .confirm_retry(operation, &live, access.as_ref(), &store)
                        .map(|_| ()),
                    Action::Verify => journal.recover(&live, access.as_ref(), &store),
                    Action::Continue => journal
                        .continue_run(&live, access.as_ref(), &store)
                        .map(|_| ()),
                }
            };
            if let Some(span) = span {
                use factory_modules::telemetry::Outcome;
                span.finish(if worker.is_cancelled() {
                    Outcome::Cancelled
                } else if result.is_ok() {
                    Outcome::Success
                } else {
                    Outcome::Failure
                });
            }
            (journal, result)
        },
        move |done| {
            if !held_runs().with_untracked(|held| {
                held.interrupted
                    .get(&id)
                    .is_some_and(|i| i.checking.is_some())
            }) {
                return;
            }
            let Ok((journal, result)) = done else {
                failed(
                    &id,
                    None,
                    "Could not check the operation. Reopen Bruk and try again.".into(),
                );
                return;
            };
            if cancel.is_cancelled() {
                held_runs().update(|held| {
                    if let Some(run) = held.interrupted.get_mut(&id) {
                        run.journal = Some(Arc::new(journal));
                        run.checking = None;
                    }
                });
                crate::runs::hold::stop_held_run(&id);
                return;
            }
            if let Err(error) = result {
                failed(&id, Some(journal), error);
                return;
            }
            if matches!(action, Action::Continue) && idle(&id) {
                if let Err(error) = spawn::resume_recovered(&project, number, journal.clone()) {
                    failed(&id, Some(journal), error);
                    return;
                }
                held_runs().update(|held| {
                    held.interrupted.remove(&id);
                });
                let mut closed = None;
                inbox().update(|state| closed = state.settle_held_run(&id, "Continued"));
                close_notifications(closed.into_iter().collect());
            } else {
                held_runs().update(|held| {
                    if let Some(run) = held.interrupted.get_mut(&id) {
                        run.journal = Some(Arc::new(journal));
                        run.checking = None;
                    }
                });
            }
        },
    );
}

fn failed(id: &str, journal: Option<Journal>, error: String) {
    held_runs().update(|held| {
        if let Some(run) = held.interrupted.get_mut(id) {
            run.checking = None;
            run.error = Some(error);
            if let Some(journal) = journal {
                run.journal = Some(Arc::new(journal));
            }
        }
    });
}
