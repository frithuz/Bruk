//! One group per frozen parallel state at its absolute call site. A
//! join result belongs to one pass. Keep earlier passes in the log.
use super::super::upcoming::join_words;
use super::*;
use crate::route::JoinResult;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parallel {
    pub path: NodePath,
    pub policy: String,
    pub lanes: Vec<Lane>,
    /// Indices of the actual join results, including previous rounds.
    pub joins: Vec<usize>,
    pub joined: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    pub path: NodePath,
    pub name: String,
    pub jobs: Vec<StopId>,
    pub state: State,
    pub canceled: bool,
}
impl Lane {
    pub fn label(&self) -> String {
        format!(
            "{} · {}",
            self.name,
            if self.canceled {
                "Canceled after another lane succeeded"
            } else {
                self.state.text()
            }
        )
    }
}
impl Parallel {
    pub fn rule(&self) -> &'static str {
        join_words(&self.policy)
    }
    pub fn summary(&self) -> String {
        let mut text = format!("{} parallel lanes", self.lanes.len());
        for state in [
            State::Done,
            State::Failed,
            State::Now,
            State::NeedsYou,
            State::Held,
            State::TimedOut,
            State::Stopped,
            State::Skipped,
        ] {
            let n = self.lanes.iter().filter(|lane| lane.state == state).count();
            if n > 0 {
                text.push_str(&format!(" · {n} {}", state.text().to_lowercase()))
            }
        }
        text
    }
    pub fn jobs(&self) -> impl Iterator<Item = StopId> + '_ {
        self.lanes.iter().flat_map(|lane| lane.jobs.iter().copied())
    }
}
impl Plan {
    pub(super) fn groups(&self, g: &Graph<'_>, r: &View, d: &Description) -> Vec<Parallel> {
        let mut result = vec![];
        for block in g.nodes.iter().filter(|node| node.fork) {
            let joins = r
                .facts
                .route
                .taken
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    t.frame == block.frame
                        && t.join.is_some()
                        && block.card.edges.iter().any(|e| e.index == Some(t.edge))
                })
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            let mut group = Parallel {
                path: block.path.clone(),
                policy: block
                    .card
                    .edges
                    .iter()
                    .find_map(|e| e.join.clone())
                    .unwrap_or_else(|| "all".into()),
                lanes: vec![],
                joins,
                joined: false,
            };
            for card in block
                .links
                .iter()
                .filter(|l| l.via.is_none())
                .map(|l| &g.nodes[l.to])
                .filter(|n| n.card.lane)
            {
                let jobs = self
                    .stops
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| s.lanes.contains(&card.path).then_some(i))
                    .collect();
                group.lanes.push(Lane {
                    path: card.path.clone(),
                    name: card.card.title.clone(),
                    jobs,
                    state: State::Future,
                    canceled: false,
                });
            }
            let latest = group.joins.last().copied();
            let resumed = group.jobs().any(|i| {
                matches!(
                    self.progress.marks[i].state,
                    State::Now | State::NeedsYou | State::Held
                ) || latest.is_some_and(|n| {
                    self.stops[i]
                        .visits
                        .last()
                        .and_then(|&v| d.visits[v].record(r)?.route_start)
                        .is_some_and(|start| start > n)
                })
            });
            let join = latest
                .filter(|_| !resumed)
                .and_then(|n| r.facts.route.taken[n].join.as_ref());
            group.joined = join.is_some();
            for lane in &mut group.lanes {
                lane.state = self.lane_state(lane, latest.filter(|_| resumed), r, d);
                if let Some(join) = join {
                    lane.outcome(join, &group.policy)
                }
            }
            result.push(group);
        }
        result
    }
    fn lane_state(&self, lane: &Lane, since: Option<usize>, r: &View, d: &Description) -> State {
        let mut last = None;
        for &job in &lane.jobs {
            let stop = &self.stops[job];
            let state = self.progress.marks[job].state;
            if matches!(state, State::Now | State::NeedsYou | State::Held) {
                return state;
            }
            let Some(&at) = stop.visits.last() else {
                continue;
            };
            if since.is_some_and(|n| {
                d.visits[at]
                    .record(r)
                    .and_then(|v| v.route_start)
                    .is_none_or(|start| start <= n)
            }) {
                continue;
            }
            if last.is_none_or(|(i, _)| at > i) {
                last = Some((at, state))
            }
        }
        if let Some((_, state)) = last {
            if state == State::Done
                && lane
                    .jobs
                    .iter()
                    .any(|&i| self.progress.marks[i].state == State::Future)
            {
                return State::Future;
            }
            return state;
        }
        if !lane.jobs.is_empty()
            && lane
                .jobs
                .iter()
                .all(|&i| self.progress.marks[i].state == State::Skipped)
        {
            State::Skipped
        } else if r.execution_state.is_terminal() {
            State::Unknown
        } else {
            State::Future
        }
    }
}
impl Lane {
    fn outcome(&mut self, join: &JoinResult, policy: &str) {
        let Some(item) = join
            .lanes
            .iter()
            .find(|item| self.path.id() == Some(&item.id))
        else {
            return;
        };
        self.state = match item.status.as_str() {
            "ok" => State::Done,
            "failed" => State::Failed,
            "stopped" => State::Stopped,
            _ => State::Unknown,
        };
        self.canceled = self.state == State::Stopped
            && policy == "first"
            && join.ok
            && join
                .lanes
                .iter()
                .any(|other| other.kept && other.id != item.id && other.status == "ok");
    }
}
