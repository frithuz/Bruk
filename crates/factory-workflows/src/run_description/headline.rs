//! Headline and action list for a single snapshot. Recompute from the
//! same evidence for the header, sidebar, and inspector.
use super::{Description, Status, StepKey, View, Visit};
use crate::{NodePath, RunExecutionState as State};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLabel {
    Working,
    NeedsYou,
    OnHold,
    Done,
    Unfinished,
    Stopped,
}
impl RunLabel {
    pub fn text(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::NeedsYou => "Needs you",
            Self::OnHold => "On hold",
            Self::Done => "Done",
            Self::Unfinished => "Didn’t finish",
            Self::Stopped => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Review,
    Questions,
    Setup,
    Permission,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub row: Option<usize>,
    pub path: NodePath,
    pub id: Option<String>,
    pub kind: RequestKind,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headline {
    pub text: String,
    pub label: RunLabel,
    pub requests: Vec<Request>,
}

impl Description {
    pub fn headline(&self, view: &View) -> Headline {
        let requests = self.requests(view);
        let (label, text) = self.summary(view, &requests);
        Headline {
            text,
            label,
            requests,
        }
    }

    /// The run's own state when the caller will describe pending
    /// questions and reviews individually, including during a hold.
    pub fn state_headline(&self, view: &View) -> String {
        self.summary(view, &[]).1
    }

    fn requests(&self, view: &View) -> Vec<Request> {
        let mut result = vec![];
        // An interrupted run has no worker to answer. Recover it first.
        // A paused run can still accept an answer for its saved gate.
        if view.execution_state.is_terminal() || view.execution_state == State::Interrupted {
            return result;
        }
        let mut recorded = BTreeSet::new();
        for (row, step) in view.steps.iter().enumerate() {
            let (kind, id, text) = match step.status {
                Status::NeedsApproval => (
                    RequestKind::Review,
                    step.gate_id.clone(),
                    "Your review is needed".into(),
                ),
                Status::WaitingForAnswers => {
                    let actor = self
                        .at_row(row)
                        .and_then(|v| v.actor.as_deref())
                        .unwrap_or("The agent");
                    let round = step.question_round.as_ref();
                    let text = match round.map(|r| r.questions.len()) {
                        Some(1) => format!("{actor} has a question for you"),
                        Some(n) if n > 1 => format!("{actor} has {n} questions for you"),
                        _ => format!("{actor} is waiting for your answers"),
                    };
                    (RequestKind::Questions, round.map(|r| r.id.clone()), text)
                }
                // Some agents suspend their step at a permission prompt.
                // Each pending prompt below owns a separate response.
                Status::Paused
                    if self
                        .at_row(row)
                        .and_then(|v| v.record(view)?.intervals.last())
                        .is_some_and(|i| {
                            i.wait == Some(crate::run_facts::WaitingFor::Permission)
                        })
                        && view
                            .facts
                            .route
                            .requests
                            .values()
                            .any(|path| path == &step.node_path) =>
                {
                    continue;
                }
                Status::Paused if view.execution_state == State::WaitingForSetup => (
                    RequestKind::Setup,
                    step.gate_id.clone(),
                    "Your help is needed with setup".into(),
                ),
                _ => continue,
            };
            if kind == RequestKind::Review
                && id
                    .as_ref()
                    .is_some_and(|id| view.facts.queued_reviews.contains_key(id))
            {
                continue;
            }
            if let Some(id) = &id {
                recorded.insert(id.clone());
            }
            result.push(Request {
                row: Some(row),
                path: step.node_path.clone(),
                id,
                kind,
                text,
            });
        }
        for (id, path) in &view.facts.route.requests {
            if view.facts.queued_reviews.contains_key(id)
                || recorded.contains(id)
                || result.iter().any(|r| r.id.is_none() && r.path == *path)
            {
                continue;
            }
            let row = view.steps.iter().rposition(|s| s.node_path == *path);
            let actor = row
                .and_then(|r| self.at_row(r)?.actor.as_deref())
                .unwrap_or("Bruk");
            result.push(Request {
                row,
                path: path.clone(),
                id: Some(id.clone()),
                kind: RequestKind::Permission,
                text: format!("{actor} needs your response"),
            });
        }
        result
    }

    fn summary(&self, view: &View, requests: &[Request]) -> (RunLabel, String) {
        use RunLabel as L;
        let active = self.at_row(view.active_step_index);
        let actor = active
            .filter(|v| {
                v.kind == "agent_task" && !matches!(v.status, Status::Done | Status::Skipped)
            })
            .and_then(|v| v.actor.as_deref());
        let state = view.execution_state;
        let storage = view.facts.storage.is_some();
        let action = match requests {
            [] => None,
            [one] => Some(one.text.clone()),
            many => Some(format!("{} requests need your attention", many.len())),
        };
        if matches!(
            state,
            State::Running | State::WaitingForSetup | State::NeedsApproval
        ) && let Some(text) = action
        {
            return (L::NeedsYou, text);
        }
        let (label, text) = match state {
            State::Running if storage => (
                L::OnHold,
                "Bruk can’t save tool output and is pausing".into(),
            ),
            State::Running => (L::Working, self.working(view)),
            State::WaitingForSetup => (L::NeedsYou, "Your help is needed with setup".into()),
            State::NeedsApproval => (L::NeedsYou, "Your review is needed".into()),
            State::Pausing if storage => (
                L::OnHold,
                "Bruk is pausing because it couldn’t save tool output".into(),
            ),
            State::Pausing => (L::Working, "This run is pausing".into()),
            State::Resuming => (L::Working, "This run is resuming".into()),
            State::Paused if storage => (
                L::OnHold,
                "Bruk paused because it couldn’t save tool output".into(),
            ),
            State::Paused => (L::OnHold, "This run is paused".into()),
            State::Interrupted => (L::OnHold, "This run was interrupted".into()),
            State::Frozen => (L::OnHold, "This run is on hold".into()),
            State::NeedsSignIn => (
                L::NeedsYou,
                actor.map_or_else(
                    || "Sign in or check agent setup to continue".into(),
                    |who| format!("{who} needs you to sign in"),
                ),
            ),
            State::TimedOut => (
                L::OnHold,
                actor.map_or_else(
                    || "On hold — a step timed out".into(),
                    |who| format!("On hold — {who} stopped responding"),
                ),
            ),
            State::SettingsChanged => (L::OnHold, "On hold — review the changed settings".into()),
            State::MergeConflict => (L::OnHold, "On hold — resolve the merge conflict".into()),
            State::Succeeded => (L::Done, self.finished(view)),
            State::Failed => (L::Unfinished, self.failed(view)),
            // A worker, a workflow, or a person can stop a run.
            State::Stopped => (L::Stopped, "This run was stopped".into()),
        };
        if label != L::NeedsYou
            && let Some(action) = action
        {
            (L::NeedsYou, format!("{text} · {action}"))
        } else {
            (label, text)
        }
    }

    fn working(&self, view: &View) -> String {
        let running: Vec<_> = self
            .visits
            .iter()
            .filter(|v| v.status == Status::Running)
            .collect();
        let visit = match running.as_slice() {
            [] if view.machine_wait.is_some() => return "Waiting for the workflow".into(),
            [] => return "This run is in progress".into(),
            [one] => *one,
            many => return format!("{} steps are running at once", many.len()),
        };
        let actor = visit.actor.as_deref();
        let phrase = self
            .card(view, visit)
            .and_then(|c| super::story::doing(c.story.doing.as_deref()));
        let mut text = match (actor, phrase) {
            (Some("You"), Some(words)) => format!("You are {words}"),
            (Some(who), Some(words)) => format!("{who} is {words}"),
            (Some("You"), None) if !visit.title.is_empty() => {
                format!("You are working on “{}”", visit.title)
            }
            (Some(who), None)
                if visit.kind == "agent_task"
                    && view
                        .steps
                        .get(visit.row)
                        .is_some_and(|s| s.transcript.is_empty()) =>
            {
                format!("Waiting for {who}")
            }
            (Some(who), _) if !visit.title.is_empty() => {
                format!("{who} is working on “{}”", visit.title)
            }
            _ if !visit.title.is_empty() => format!("Running “{}”", visit.title),
            _ => "This run is in progress".into(),
        };
        match visit.ordinal {
            0 | 1 => {}
            2 => text.push_str(", second try"),
            3 => text.push_str(", third try"),
            n => text.push_str(&format!(", try {n}")),
        }
        text
    }

    pub fn card<'a>(
        &self,
        view: &'a View,
        visit: &Visit,
    ) -> Option<&'a crate::chart::diagram::Card> {
        let StepKey::Path(path) = &self.steps.get(visit.step)?.key else {
            return None;
        };
        let (owner, card) = view.chart.as_ref()?.resolve(path)?;
        (path.ids().len() == owner.ids().len() + 1).then_some(card)
    }

    fn finished(&self, view: &View) -> String {
        if let Some(chart) = &view.chart
            && let Some(event) = view
                .facts
                .route
                .taken
                .iter()
                .rev()
                .find(|e| e.frame.is_empty())
            && let Some((_, edge)) = chart.edge(&event.frame, event.edge)
            && let [target] = edge.targets.as_slice()
            && chart
                .cards
                .iter()
                .any(|card| card.kind == "Final" && card.path == *target)
            && let Some(words) = &edge.note
        {
            return format!("Finished — {words}");
        }
        if let Some(v) = self
            .visits
            .iter()
            .rev()
            .find(|v| v.status != Status::Skipped)
            && v.status == Status::Done
            && !v.consequence.adverse
            && let Some(done) = self.card(view, v).and_then(|c| c.story.done.as_deref())
            && let Some(who) = &v.actor
        {
            return format!("Finished — {who} {done}");
        }
        "This run finished".into()
    }

    fn failed(&self, view: &View) -> String {
        if let Some(v) = self.at_row(view.active_step_index) {
            if v.consequence.adverse
                && let Some(reason) = &v.consequence.route
            {
                return format!("Stopped — {reason}");
            }
            if (v.status == Status::Failed || v.failure.is_some()) && !v.title.is_empty() {
                return format!("Stopped at “{}”", v.title);
            }
        }
        "This run didn’t finish".into()
    }
}
