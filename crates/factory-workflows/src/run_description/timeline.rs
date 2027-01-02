//! Project only recorded intervals. Durations use a segment's monotonic
//! clock, positions use wall time. A disagreement must not turn into a
//! backward bar, a guessed end, or an overnight stretch of agent work.
use super::{Description, View, Visit, VisitId};
use crate::{
    RunExecutionState as Run,
    run_facts::{Interval, TryRecord, WaitingFor},
};
use std::collections::HashMap;

mod axis;
pub use axis::{Axis, Gap, Placement};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum Actor {
    Agent {
        configured: Option<String>,
        name: String,
        provider: String,
    },
    Machine(String),
    You,
    Bruk,
    Unknown,
}
impl Actor {
    fn worker(t: &TryRecord) -> Self {
        match t.kind.as_str() {
            "agent_task" => Self::Agent {
                configured: t.configured_agent.clone(),
                name: t.agent_name.clone(),
                provider: t.provider.clone(),
            },
            "shell_command" => Self::Machine(t.machine.clone()),
            "" => Self::Unknown,
            _ => Self::Bruk,
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Agent {
                configured,
                name,
                provider,
            } => {
                let mut labels = vec![];
                for part in [
                    name.as_str(),
                    configured.as_deref().unwrap_or_default(),
                    provider.as_str(),
                ] {
                    if !part.trim().is_empty() && !labels.contains(&part) {
                        labels.push(part);
                    }
                }
                if labels.is_empty() {
                    "Agent not recorded".into()
                } else {
                    labels.join(" · ")
                }
            }
            Self::Machine(n) if n.trim().is_empty() => "Machine not recorded".into(),
            Self::Machine(n) => n.clone(),
            Self::You => "You".into(),
            Self::Bruk => "Bruk".into(),
            Self::Unknown => "Not recorded".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub visit: VisitId,
    pub interval: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    pub key: Key,
    pub visit: usize,
    pub sequence: u64,
    pub start: i64,
    pub end: i64,
    pub duration: u64,
    pub live: bool,
    pub wait: Option<WaitingFor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub actor: Actor,
    pub bars: Vec<Bar>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Missing,
    ClockChanged,
    Interrupted,
}
impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Self::Missing => "Timing not recorded",
            Self::ClockChanged => "The clock changed",
            Self::Interrupted => "Interrupted before the end was recorded",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Untimed {
    pub visit: usize,
    pub reason: Reason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timeline {
    pub rows: Vec<Row>,
    pub axis: Option<Axis>,
    pub untimed: Vec<Untimed>,
    /// None for a terminal run with no recorded end. Never substitute
    /// the last try's end (or now) for the run's end.
    pub through: Option<i64>,
}

pub fn operator(wait: WaitingFor) -> bool {
    matches!(
        wait,
        WaitingFor::Questions | WaitingFor::Permission | WaitingFor::Setup | WaitingFor::Review
    )
}

/// A large disagreement between wall and monotonic time means the
/// calendar can't place this duration faithfully. Allow for clock
/// resolution and scheduling skew between observations.
fn checked_span(start: i64, end: i64, duration: u64) -> Result<u64, Reason> {
    if end < start || end.abs_diff(start).abs_diff(duration) > 1000 {
        Err(Reason::ClockChanged)
    } else {
        Ok(duration)
    }
}

fn measure(i: &Interval, live: bool, now: i64) -> Result<(i64, u64), Reason> {
    let start = i.start;
    let Some(end) = i.end else {
        return if live && now >= start.unix_ms {
            Ok((now, now.abs_diff(start.unix_ms)))
        } else if live {
            Err(Reason::ClockChanged)
        } else {
            Err(Reason::Interrupted)
        };
    };
    if start.segment != end.segment {
        return Err(Reason::Interrupted);
    }
    let duration = end
        .tick_ms
        .checked_sub(start.tick_ms)
        .ok_or(Reason::ClockChanged)?;
    Ok((
        end.unix_ms,
        checked_span(start.unix_ms, end.unix_ms, duration)?,
    ))
}

struct Collect {
    pieces: Vec<(Actor, Bar)>,
    untimed: Vec<Untimed>,
}
impl Collect {
    fn add(&mut self, run: &View, v: &Visit, index: usize, now: i64) {
        // A branch skipped before dispatch has no missing clock.
        if v.status == crate::RunStepStatus::Skipped && v.record(run).is_none() {
            return;
        }
        let mut reason = None;
        let before = self.pieces.len();
        if let Some(t) = v.record(run) {
            let worker = Actor::worker(t);
            let running = t.outcome.is_none()
                && !run.execution_state.is_terminal()
                && !run.execution_state.is_held()
                && !matches!(run.execution_state, Run::Paused | Run::Interrupted);
            for (j, i) in t.intervals.iter().enumerate() {
                let actor = match i.wait {
                    None => worker.clone(),
                    Some(w) if operator(w) => Actor::You,
                    // Pauses, holds and redispatch delays are not work.
                    Some(_) => continue,
                };
                let live = i.end.is_none() && running && j + 1 == t.intervals.len();
                match measure(i, live, now) {
                    Ok((end, duration)) => {
                        self.pieces.push((
                            actor,
                            Bar {
                                key: Key {
                                    visit: v.id.clone(),
                                    interval: j,
                                },
                                visit: index,
                                sequence: i.sequence,
                                start: i.start.unix_ms,
                                end,
                                duration,
                                live,
                                wait: i.wait,
                            },
                        ));
                    }
                    Err(why) => reason = Some(why),
                }
            }
            if t.intervals.is_empty()
                && !t.interrupted
                && t.first_wait_ms.is_none()
                && let (Some(start), Some(end), Some(duration)) =
                    (t.started_ms, t.ended_ms, t.duration_ms)
            {
                match checked_span(start, end, duration) {
                    Ok(duration) => self.pieces.push((
                        worker,
                        Bar {
                            key: Key {
                                visit: v.id.clone(),
                                interval: 0,
                            },
                            visit: index,
                            sequence: index as u64,
                            start,
                            end,
                            duration,
                            live: false,
                            wait: None,
                        },
                    )),
                    Err(why) => reason = Some(why),
                }
            }
        }
        if before == self.pieces.len() || reason.is_some() {
            self.untimed.push(Untimed {
                visit: index,
                reason: reason.unwrap_or(Reason::Missing),
            });
        }
    }
}
impl Timeline {
    /// 'started' is the saved run start, in milliseconds, when available.
    pub fn new(run: &View, d: &Description, started: Option<i64>, now: i64) -> Self {
        let mut collected = Collect {
            pieces: vec![],
            untimed: vec![],
        };
        for (index, v) in d.visits.iter().enumerate() {
            collected.add(run, v, index, now);
        }
        let Collect {
            mut pieces,
            untimed,
        } = collected;
        // Actor order follows the first event, even across a clock reset.
        // A late concurrent update doesn't reorder previous actors.
        pieces.sort_by_key(|(_, b)| b.sequence);
        let mut rows: Vec<Row> = Vec::new();
        let mut index = HashMap::new();
        for (actor, bar) in pieces {
            let i = *index.entry(actor.clone()).or_insert_with(|| {
                rows.push(Row {
                    actor,
                    bars: vec![],
                });
                rows.len() - 1
            });
            rows[i].bars.push(bar);
        }
        let through = if run.execution_state.is_terminal() {
            run.facts.ended_ms
        } else {
            Some(now)
        };
        let axis = Axis::from_rows(&rows, started, through, untimed.is_empty());
        Self {
            rows,
            axis,
            untimed,
            through,
        }
    }
}
