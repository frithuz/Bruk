//! Keep what happened on an earlier pass separate from the last
//! recorded decision. An unvisited branch alone is never a bypass.
use super::*;
use crate::{RunExecutionState as Run, RunStepStatus as Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Travel {
    Taken,
    Bypassed,
    Ahead,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Done,
    Now,
    NeedsYou,
    Failed,
    Skipped,
    Future,
    Stopped,
    Held,
    TimedOut,
    Unknown,
}
impl State {
    pub fn text(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::Now => "Happening now",
            Self::NeedsYou => "Needs you",
            Self::Failed => "Didn’t pass",
            Self::Skipped => "Not needed",
            Self::Future => "Still to come",
            Self::Held => "On hold",
            Self::Stopped => "Stopped",
            Self::TimedOut => "Timed out",
            Self::Unknown => "Not recorded",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub state: State,
    pub visits: usize,
    pub ended_here: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub marks: Vec<Mark>,
    pub travel: Vec<Travel>,
}
impl Decision {
    fn key(&self) -> (&NodePath, Option<&str>, &str) {
        // For the same invocation, completion and rejection are
        // mutually exclusive. Other events can fire independently.
        (
            &self.from,
            self.invoke.as_deref(),
            if self.invoke.is_some() {
                ""
            } else {
                self.trigger.as_str()
            },
        )
    }
}

impl Plan {
    fn travel(&self, r: &View, d: &Description) -> Vec<Travel> {
        let mut latest = BTreeMap::new();
        for dec in &self.decisions {
            if let Some(&last) = dec.occurrences.last() {
                let seen = latest.entry(dec.key()).or_insert(last);
                *seen = last.max(*seen);
            }
        }
        let started = |stop: StopId| {
            self.stops[stop].visits.last().is_some_and(|&i| {
                matches!(
                    d.visits[i].status,
                    Status::Running
                        | Status::NeedsApproval
                        | Status::WaitingForAnswers
                        | Status::Paused
                        | Status::NeedsSignIn
                )
            })
        };
        let recorded = !r.facts.route.taken.is_empty() || !r.facts.route.frames.is_empty();
        let mut tracks = Vec::with_capacity(self.connections.len());
        for link in &self.connections {
            let position = if link.decisions.is_empty() {
                match link.to {
                    Destination::Stop(id)
                        if link.from.is_none() && !self.stops[id].visits.is_empty() =>
                    {
                        Travel::Taken
                    }
                    _ if recorded => Travel::Ahead,
                    _ => Travel::Unknown,
                }
            } else if link.from.is_some_and(started) {
                Travel::Ahead
            } else if !recorded {
                Travel::Unknown
            } else {
                // A contracted link can include multiple alternatives
                // entering a shared suffix. Test each choice point once.
                let mut choices = BTreeMap::new();
                for &edge in &link.decisions {
                    let decision = &self.decisions[edge];
                    let key = decision.key();
                    let group = choices.entry(key).or_insert(None);
                    if let Some(n) = latest.get(&key) {
                        let chosen = decision.occurrences.last() == Some(n);
                        *group = Some(chosen || group.unwrap_or(false));
                    }
                }
                if choices.values().all(|choice| *choice == Some(true)) {
                    Travel::Taken
                } else if choices.values().any(|choice| *choice == Some(false)) {
                    Travel::Bypassed
                } else {
                    Travel::Ahead
                }
            };
            tracks.push(position);
        }
        tracks
    }

    pub(super) fn progress(&self, r: &View, d: &Description) -> Progress {
        let mut travel = self.travel(r, d);
        // A direct failure can leave the rest of the main route
        // untraveled. It is not a positive decision to skip those steps.
        if r.execution_state == Run::Failed {
            for (i, c) in self.connections.iter().enumerate() {
                if travel[i] == Travel::Bypassed
                    && let Destination::Stop(id) = c.to
                    && self.stops[id].visits.is_empty()
                    && self.main.contains(&id)
                {
                    travel[i] = Travel::Ahead;
                }
            }
        }
        let mut marks = Vec::with_capacity(self.stops.len());
        let mut incoming = vec![vec![]; self.stops.len()];
        let mut outgoing = vec![vec![]; self.stops.len()];
        for (i, edge) in self.connections.iter().enumerate() {
            if let Destination::Stop(j) = edge.to
                && edge.retry.is_none()
            {
                incoming[j].push(i)
            }
            if let Some(j) = edge.from {
                outgoing[j].push(i)
            }
        }
        let active = d.at_row(r.active_step_index);
        for (id, s) in self.stops.iter().enumerate() {
            let last = s.visits.last().map(|&i| &d.visits[i]);
            let visits = s
                .visits
                .iter()
                .filter(|&&i| d.visits[i].status != Status::Skipped)
                .count();
            let ending = outgoing[id].iter().any(|&i| {
                travel[i] == Travel::Taken
                    && matches!(
                        (&self.connections[i].to, r.execution_state),
                        (Destination::Failure(_), Run::Failed)
                            | (Destination::Finish(_), Run::Succeeded)
                    )
            });
            let at_end = last.is_some_and(|v| {
                Some(v) == active
                    && match r.execution_state {
                        Run::Failed => {
                            v.failure.is_some()
                                || v.consequence.adverse
                                || matches!(v.status, Status::Failed | Status::TimedOut)
                        }
                        Run::Stopped => v.status == Status::Stopped,
                        _ => false,
                    }
            });
            let skipped = !incoming[id].is_empty()
                && incoming[id].iter().all(|&i| travel[i] == Travel::Bypassed);
            let state = match last.map(|v| v.status) {
                Some(Status::NeedsApproval)
                    if last
                        .and_then(|v| r.steps.get(v.row))
                        .and_then(|s| s.gate_id.as_ref())
                        .is_some_and(|gate| r.facts.queued_reviews.contains_key(gate)) =>
                {
                    State::Held
                }
                Some(Status::NeedsApproval | Status::WaitingForAnswers | Status::NeedsSignIn) => {
                    State::NeedsYou
                }
                Some(Status::Running)
                    if r.execution_state.is_held() || r.execution_state == Run::Interrupted =>
                {
                    State::Held
                }
                Some(Status::Running) if r.execution_state.is_terminal() => State::Unknown,
                Some(Status::Running) => State::Now,
                Some(Status::Paused) if r.execution_state == Run::WaitingForSetup => {
                    State::NeedsYou
                }
                Some(Status::Paused) => State::Held,
                _ if skipped && !at_end => State::Skipped,
                Some(Status::Skipped) => State::Skipped,
                Some(Status::Stopped) => State::Stopped,
                Some(Status::TimedOut) => State::TimedOut,
                Some(Status::Failed) => State::Failed,
                Some(Status::Done) if last.is_some_and(|v| v.consequence.adverse) => State::Failed,
                Some(Status::Done) => State::Done,
                Some(Status::Queued) | None if r.execution_state.is_terminal() => State::Unknown,
                _ => State::Future,
            };
            if state == State::Skipped {
                for &i in &outgoing[id] {
                    travel[i] = Travel::Bypassed;
                }
                for &i in &incoming[id] {
                    if travel[i] != Travel::Taken {
                        travel[i] = Travel::Bypassed;
                    }
                }
            }
            marks.push(Mark {
                state,
                visits,
                ended_here: at_end || ending && !skipped,
            });
        }
        Progress { marks, travel }
    }
}
