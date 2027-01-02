//! Facts from a runner, in journal order. Row numbers are presentation
//! locations, never identities: Retry Step can reuse an existing row.
use crate::{NodePath, RunExecutionState, RunStepDetail, RunStepStatus};
use serde::{Deserialize, Serialize};

/// Wall time locates an observation. Only the monotonic clock within
/// one worker segment can measure elapsed time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moment {
    pub unix_ms: i64,
    pub segment: u64,
    pub tick_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingFor {
    Questions,
    Permission,
    Setup,
    Review,
    Pause,
    Hold,
    Storage,
    Recovery,
    Dispatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interval {
    pub start: Moment,
    pub end: Option<Moment>,
    pub wait: Option<WaitingFor>,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TryRecord {
    pub id: String,
    pub row: usize,
    pub path: NodePath,
    pub ordinal: usize,
    /// Length of the observed transition log before this dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_start: Option<usize>,
    pub title: String,
    pub kind: String,
    pub lanes: Vec<NodePath>,
    pub actor: String,
    pub configured_agent: Option<String>,
    pub agent_name: String,
    pub provider: String,
    pub machine: String,
    pub started_ms: Option<i64>,
    pub first_wait_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub active_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub outcome: Option<RunStepStatus>,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_message: Option<String>,
    pub intervals: Vec<Interval>,
    /// Sequence of each redispatch of this same attempt.
    pub continuations: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Timing {
    Start {
        lanes: Vec<NodePath>,
        configured_agent: Option<String>,
    },
    Wait {
        reason: WaitingFor,
    },
    Work,
    End {
        status: RunStepStatus,
        duration_ms: Option<u64>,
    },
}

/// Keep additions to the journal independently versioned. Legacy events
/// still stand on their own. Never infer missing clocks from storage time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum RunFact {
    PullRequestV1 {
        url: String,
    },
    ContextV1 {
        task: String,
    },
    OutputV1 {
        seal: crate::output::Seal,
    },
    StorageV1 {
        pause: Option<crate::output::StoragePause>,
    },
    FinalMessageV1 {
        attempt: String,
        text: String,
    },
    ChangesV1 {
        update: Box<crate::changes::Update>,
    },
    RouteV1 {
        route: crate::route::Route,
    },
    TimingV1 {
        at: Moment,
        row: usize,
        attempt: String,
        change: Timing,
    },
    SegmentEndV1 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Box<crate::transcript::EntryRecord>>,
        at: Moment,
        status: RunExecutionState,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunFacts {
    pub sequence: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_error: Option<String>,
    /// Runtime projection of held answers. The sealed checkpoint owns the answers.
    #[serde(skip)]
    pub queued_reviews: std::collections::BTreeMap<String, crate::GateAnswer>,
    pub task: Option<String>,
    pub storage: Option<crate::output::StoragePause>,
    /// Keep the notice attached to the original call after Resume.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub storage_resumed: std::collections::BTreeSet<crate::transcript::EntryId>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub partial_output: std::collections::BTreeSet<crate::transcript::EntryId>,
    pub tries: Vec<TryRecord>,
    pub route: crate::route::Route,
    pub changes: crate::changes::Changes,
    #[serde(skip)]
    pub failure: Option<Box<crate::transcript::EntryRecord>>,
}

impl TryRecord {
    fn close(&mut self, at: Moment) {
        let Some(previous) = self.intervals.last_mut().filter(|i| i.end.is_none()) else {
            return;
        };
        if previous.wait.is_none() {
            // A crash can orphan an interval. Do not count the time between
            // processes, or claim a precise duration when its end is unknown.
            if previous.start.segment != at.segment {
                self.active_ms = None;
                self.interrupted = true;
                return;
            }
            self.active_ms = self.active_ms.and_then(|elapsed| {
                elapsed.checked_add(at.tick_ms.checked_sub(previous.start.tick_ms)?)
            });
        }
        previous.end = Some(at);
    }

    fn open(&mut self, at: Moment, wait: Option<WaitingFor>, sequence: u64) {
        if self
            .intervals
            .last()
            .is_some_and(|i| i.end.is_none() && i.wait == wait && i.start.segment == at.segment)
        {
            return;
        }
        self.close(at);
        if wait.is_some() {
            self.first_wait_ms.get_or_insert(at.unix_ms);
        }
        self.intervals.push(Interval {
            start: at,
            end: None,
            wait,
            sequence,
        });
    }

    fn finish(&mut self, at: Moment, status: RunStepStatus, duration_ms: Option<u64>) {
        self.close(at);
        self.outcome = Some(status);
        self.ended_ms = Some(at.unix_ms);
        self.duration_ms = duration_ms;
    }
}

impl RunFacts {
    pub fn is_empty(&self) -> bool {
        self.sequence == 0 && self.run_error.is_none() && self.ended_ms.is_none()
    }

    /// Recovery can find work for which no end event reached the journal.
    /// Neither the crash instant nor the length of the final interval is known.
    pub fn interrupted(&mut self) {
        for t in self.tries.iter_mut().filter(|t| t.outcome.is_none()) {
            if t.intervals
                .last()
                .is_some_and(|i| i.wait.is_none() && i.end.is_none())
            {
                t.active_ms = None;
                t.interrupted = true;
            }
        }
    }

    pub fn apply(&mut self, steps: &[RunStepDetail], fact: &RunFact) {
        self.sequence += 1;
        let sequence = self.sequence;
        match fact {
            RunFact::PullRequestV1 { url } => {
                if pull_request(url).is_some() && !self.pull_requests.contains(url) {
                    self.pull_requests.push(url.clone());
                }
            }
            RunFact::ContextV1 { task } => self.task = Some(task.clone()),
            RunFact::OutputV1 { seal } => {
                if !seal.complete {
                    self.partial_output.insert(seal.entry);
                }
            }
            RunFact::StorageV1 { pause } => {
                if let Some(pause) = pause {
                    if pause.reason == crate::output::Failure::Lost {
                        self.partial_output.insert(pause.entry);
                    }
                } else if let Some(prior) = self.storage {
                    self.storage_resumed.insert(prior.entry);
                }
                self.storage = *pause;
            }
            RunFact::FinalMessageV1 { attempt, text } => {
                if let Some(record) = self.tries.iter_mut().rev().find(|t| t.id == *attempt) {
                    record.final_message.get_or_insert_with(|| text.clone());
                }
            }
            RunFact::ChangesV1 { update } => self.changes.apply(update),
            RunFact::RouteV1 { route } => {
                // Resume alone is not evidence that a saved answer ran.
                if !self.queued_reviews.is_empty() {
                    for result in &route.outcomes {
                        if let Some(gate) = self
                            .tries
                            .iter()
                            .find(|t| t.id == result.attempt)
                            .and_then(|t| steps.get(t.row))
                            .and_then(|s| s.gate_id.as_ref())
                        {
                            self.queued_reviews.remove(gate);
                        }
                    }
                }
                self.route.taken.extend_from_slice(&route.taken);
                self.route.outcomes.extend_from_slice(&route.outcomes);
                self.route.frames.clone_from(&route.frames);
                self.route.requests.clone_from(&route.requests);
            }
            RunFact::TimingV1 {
                at,
                row,
                attempt,
                change,
            } => {
                if let Timing::Start {
                    lanes,
                    configured_agent,
                } = change
                {
                    let Some(step) = steps.get(*row) else { return };
                    if let Some(record) = self.tries.iter_mut().rev().find(|t| t.id == *attempt) {
                        if record.outcome.is_none() {
                            if record
                                .intervals
                                .last()
                                .is_some_and(|i| i.wait.is_some() || i.start.segment != at.segment)
                            {
                                record.continuations.push(sequence);
                            }
                            record.actor.clone_from(&step.actor_badge);
                            record.provider.clone_from(&step.agent.provider);
                            record.agent_name.clone_from(&step.agent.agent_name);
                            record.machine.clone_from(&step.git.machine);
                            record.open(*at, None, sequence);
                        }
                        return;
                    }
                    let ordinal = 1 + self
                        .tries
                        .iter()
                        .filter(|t| t.path == step.node_path)
                        .count();
                    let mut record = TryRecord {
                        id: attempt.clone(),
                        row: *row,
                        path: step.node_path.clone(),
                        ordinal,
                        route_start: Some(self.route.taken.len()),
                        title: step.title.clone(),
                        kind: step.step_kind.clone(),
                        lanes: lanes.clone(),
                        actor: step.actor_badge.clone(),
                        configured_agent: configured_agent.clone(),
                        agent_name: step.agent.agent_name.clone(),
                        provider: step.agent.provider.clone(),
                        machine: step.git.machine.clone(),
                        started_ms: Some(at.unix_ms),
                        first_wait_ms: None,
                        ended_ms: None,
                        active_ms: Some(0),
                        duration_ms: None,
                        outcome: None,
                        interrupted: false,
                        final_message: None,
                        intervals: Vec::new(),
                        continuations: Vec::new(),
                    };
                    record.open(*at, None, sequence);
                    self.tries.push(record);
                    return;
                }
                let Some(record) = self
                    .tries
                    .iter_mut()
                    .rev()
                    .find(|t| t.id == *attempt && t.row == *row && t.outcome.is_none())
                else {
                    return;
                };
                match change {
                    Timing::Wait { reason } => record.open(*at, Some(*reason), sequence),
                    Timing::Work => record.open(*at, None, sequence),
                    Timing::End {
                        status,
                        duration_ms,
                    } => record.finish(*at, *status, *duration_ms),
                    Timing::Start { .. } => unreachable!(),
                }
            }
            RunFact::SegmentEndV1 {
                at,
                status,
                failure,
            } => {
                self.ended_ms = status.is_terminal().then_some(at.unix_ms);
                self.failure.clone_from(failure);
                for record in self.tries.iter_mut().filter(|t| t.outcome.is_none()) {
                    match status {
                        RunExecutionState::Stopped => {
                            record.finish(*at, RunStepStatus::Stopped, None)
                        }
                        RunExecutionState::Failed => {
                            record.finish(*at, RunStepStatus::Failed, None)
                        }
                        RunExecutionState::Paused => {
                            record.open(*at, Some(WaitingFor::Pause), sequence)
                        }
                        RunExecutionState::Interrupted => {
                            record.interrupted = true;
                            record.open(*at, Some(WaitingFor::Recovery), sequence);
                        }
                        state if state.is_held() => {
                            record.open(*at, Some(WaitingFor::Hold), sequence)
                        }
                        _ => record.close(*at),
                    }
                }
            }
        }
    }
}
/// Result links must be identified by the workflow or publication adapter.
/// A chat message, arbitrary command output or redacted URL isn't a result.
pub fn pull_request(url: &str) -> Option<u64> {
    let mut parts = url.strip_prefix("https://")?.split('/');
    let host = parts.next()?;
    let owner = parts.next()?;
    let repo = parts.next()?;
    let slug = |s: &str| {
        !s.is_empty()
            && !matches!(s, "." | "..")
            && s.len() <= 255
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if host.len() > 253
        || !host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || !slug(owner)
        || !slug(repo)
        || parts.next()? != "pull"
    {
        return None;
    }
    let number = parts.next()?;
    if parts.next().is_some() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().filter(|n| *n > 0)
}
