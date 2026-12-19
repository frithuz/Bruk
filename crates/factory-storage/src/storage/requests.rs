//! Project the operator-facing parts of run history. Both the Inbox and the
//! run view answer the same occurrence. Neither view is a source of counts.
use super::{ProjectDatabase, StorageError, audit};
use crate::dashboard::InboxRequestKind;
use factory_types::ProjectId;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use std::collections::BTreeMap;

// Keep transcripts, patches and tool calls out of Dashboard refreshes. Use
// the identical predicate for the partial index and the read, including
// unreadable records so a damaged history doesn't look like a measured zero.
const REQUEST_EVENTS: &str = "CASE WHEN json_valid(event_json)
    THEN coalesce(json_extract(event_json,'$.kind'), '') IN (
        'run_started', 'run_resumed', 'run_finished', 'approval_requested', 'step_finished',
        'questions_requested', 'answers_saved', 'permission_requested', 'permission_settled', '')
    ELSE 1 END";

#[derive(Default)]
pub struct RequestHistory {
    pub(crate) runs: BTreeMap<(ProjectId, String), RunRequests>,
}

impl RequestHistory {
    /// The simulated runs have no event log. Count the same questions and
    /// decisions as the Inbox, scoped by project and run like real events.
    pub fn simulated(
        runs: &[super::WorkflowRunSummary],
        inbox: &factory_config::InboxState,
    ) -> Self {
        use factory_config::AttentionRequestKind as Kind;
        let kind = |k| match k {
            Kind::Permission => InboxRequestKind::Permission,
            Kind::Review => InboxRequestKind::Review,
            _ => InboxRequestKind::Question,
        };
        let mut history = Self::default();
        let now = factory_types::current_unix_seconds();
        for run in runs {
            let mut requests = RunRequests {
                started: true,
                finished: run.status.is_terminal(),
                ..Default::default()
            };
            let belongs = |name: &str, number| name == run.project_name && number == run.run_number;

            for item in inbox
                .pending
                .iter()
                .filter(|item| belongs(&item.project_name, item.run_number))
            {
                let asked = (now - i64::from(item.waiting_minutes) * 60).max(run.started_at);
                requests.ask(kind(item.kind), &item.id, asked * 1000);
            }
            for item in inbox
                .answered_today
                .iter()
                .filter(|item| belongs(&item.project_name, item.run_number))
            {
                let asked = (run.started_at + 180).min(now) * 1000;
                requests.ask(kind(item.kind), &item.id, asked);
                let answered = item.answered_at.map_or(asked + 60_000, |at| at * 1000);
                requests.resolve(kind(item.kind), &item.id, Resolution::Answered, answered);
            }
            history
                .runs
                .insert((run.project_id, run.id.clone()), requests);
        }
        history
    }
}

#[derive(Default)]
pub(crate) struct RunRequests {
    pub(crate) requests: BTreeMap<(InboxRequestKind, String), Request>,
    pub(crate) incomplete: bool,
    pub(crate) started: bool,
    pub(crate) finished: bool,
    gates: BTreeMap<usize, String>,
}

pub(crate) struct Request {
    pub(crate) at_ms: i64,
    pub(crate) resolution: Option<(Resolution, i64)>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Resolution {
    #[serde(alias = "allowed", alias = "denied")]
    Answered,
    TimedOut,
    Withdrawn,
}

#[derive(Deserialize)]
struct Prompt {
    id: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    RunStarted,
    RunResumed,
    RunFinished,
    ApprovalRequested {
        gate_id: String,
        step_index: usize,
    },
    StepFinished {
        step_index: usize,
        status: factory_workflows::RunStepStatus,
        duration_ms: Option<i64>,
    },
    QuestionsRequested {
        id: String,
    },
    AnswersSaved {
        id: String,
    },
    PermissionRequested {
        prompt: Prompt,
    },
    PermissionSettled {
        prompt_id: String,
        how: Resolution,
    },
}

pub(super) fn query() -> String {
    format!(
        "SELECT project_id,run_id,at_ms,event_json FROM run_events
             WHERE {REQUEST_EVENTS} ORDER BY run_id,seq"
    )
}

impl ProjectDatabase {
    pub(super) fn index_request_events(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS run_request_events ON run_events(run_id,seq)
             WHERE {REQUEST_EVENTS}"
        ))?;
        Ok(())
    }

    /// One ordered pass over the indexed subset of history, without reading run views.
    pub fn dashboard_requests(&self) -> Result<RequestHistory, StorageError> {
        let mut history = RequestHistory::default();
        let mut events = self.conn.prepare(&query())?;
        // A held gate can be answered long before its step resumes. The
        // journal records the first accepted answer under that gate's ID.
        let mut decisions = self
            .conn
            .prepare("SELECT seq,signed FROM audit_events WHERE run_id=?1 AND fact=?2")?;
        let mut rows = events.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(1)?;
            let run = history
                .runs
                .entry((row.get::<_, i64>(0)? as u64, id.clone()))
                .or_default();
            let at = row.get(2)?;
            let Ok(event) = serde_json::from_str::<Event>(&row.get::<_, String>(3)?) else {
                run.incomplete = true;
                continue;
            };
            use InboxRequestKind::{Permission, Question, Review};
            match event {
                Event::RunStarted => run.started = true,
                Event::RunResumed => run.finished = false,
                Event::RunFinished => {
                    run.finished = true;
                    run.held_answers(&mut decisions, &id)?;
                }
                Event::ApprovalRequested {
                    gate_id,
                    step_index,
                } => {
                    run.ask(Review, &gate_id, at);
                    run.gates.insert(step_index, gate_id);
                }
                Event::StepFinished {
                    step_index,
                    status,
                    duration_ms,
                } => {
                    if let Some(gate) = run.gates.remove(&step_index)
                        && status == factory_workflows::RunStepStatus::Done
                    {
                        // Older runners could checkpoint the request and finish
                        // together. Only a gate's own duration can recover that wait.
                        if let Some(request) = run.requests.get_mut(&(Review, gate.clone()))
                            && request.at_ms == at
                            && let Some(duration) = duration_ms.filter(|ms| *ms > 0 && *ms < at)
                        {
                            request.at_ms -= duration;
                        }
                        run.resolve(Review, &gate, Resolution::Answered, at);
                    }
                }
                Event::QuestionsRequested { id } => run.ask(Question, &id, at),
                Event::AnswersSaved { id } => run.resolve(Question, &id, Resolution::Answered, at),
                Event::PermissionRequested { prompt } => run.ask(Permission, &prompt.id, at),
                Event::PermissionSettled { prompt_id, how } => {
                    run.resolve(Permission, &prompt_id, how, at)
                }
            }
        }
        for ((_, id), run) in &mut history.runs {
            if !run.finished {
                run.held_answers(&mut decisions, id)?;
            }
        }
        Ok(history)
    }
}

impl RunRequests {
    // Only a gate still open at a hold or interruption needs a signed
    // decision lookup. A normal review ends with its own step.
    fn held_answers(
        &mut self,
        decisions: &mut rusqlite::Statement<'_>,
        id: &str,
    ) -> Result<(), StorageError> {
        for gate in self.gates.values() {
            let Some(request) = self
                .requests
                .get_mut(&(InboxRequestKind::Review, gate.clone()))
            else {
                continue;
            };
            if request.resolution.is_some() {
                continue;
            }
            match decisions
                .query_row([id, gate], |row| {
                    Ok(audit::gate_answer_time(
                        &row.get::<_, String>(1)?,
                        id,
                        row.get::<_, i64>(0)? as u64,
                        gate,
                    ))
                })
                .optional()?
            {
                Some(Some(time)) => request.resolution = Some((Resolution::Answered, time)),
                Some(None) => self.incomplete = true,
                None => {}
            }
        }
        Ok(())
    }

    fn ask(&mut self, kind: InboxRequestKind, id: &str, at_ms: i64) {
        if id.is_empty() || at_ms <= 0 {
            self.incomplete = true;
            return;
        }
        self.requests
            .entry((kind, id.to_owned()))
            .or_insert(Request {
                at_ms,
                resolution: None,
            });
    }

    fn resolve(&mut self, kind: InboxRequestKind, id: &str, how: Resolution, at: i64) {
        if let Some(request) = self.requests.get_mut(&(kind, id.to_owned())) {
            request.resolution.get_or_insert((how, at));
        } else {
            self.incomplete = true;
        }
    }
}
