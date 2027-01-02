//! A run route has two independent inputs. The frozen machine determines
//! the stops, order, track geometry and reserved text boxes. Recorded
//! visits and transitions supply their state without moving any boxes.
mod layout;
mod network;
mod parallel;
pub use parallel::{Lane, Parallel};
mod progress;
pub use progress::{Mark, Progress, State, Travel};
#[cfg(test)]
mod tests;

use super::{
    Description, StepKey, View,
    graph::{Graph, Index},
    upcoming::Repeat,
};
use crate::{NodePath, chart::diagram::Diagram};
use std::collections::{BTreeMap, BTreeSet};

pub use layout::{Caption, GroupHeader, Layout, Metrics, Point, Rect, Station, Track, TrackSource};

pub type StopId = usize;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub key: StepKey,
    pub title: String,
    pub part: Option<String>,
    pub required: bool,
    pub lanes: Vec<NodePath>,
    /// Visit offsets in Description, including skipped passes.
    pub visits: Vec<usize>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Stop(StopId),
    Finish(NodePath),
    Failure(NodePath),
    State(NodePath),
}

/// A transition is still addressable when the state carrying it has
/// no stop of its own. Keep the exact evidence, even for two edges
/// with the same pair of endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub frame: NodePath,
    pub edge: Option<usize>,
    pub from: NodePath,
    pub trigger: String,
    pub invoke: Option<String>,
    pub words: Option<String>,
    pub guard: Option<String>,
    pub counter: Option<(String, u32)>,
    pub effects: Vec<String>,
    /// Indices in the saved route, in occurrence order.
    pub occurrences: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    pub from: Option<StopId>,
    pub to: Destination,
    pub decisions: Vec<usize>,
    pub retry: Option<usize>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loop {
    pub origin: StopId,
    pub target: StopId,
    pub info: Repeat,
    /// These steps only lead back into the loop (or fail).
    pub via: Vec<StopId>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Simple {
    Dense,
    Ambiguous,
    MultiTarget,
    Narrow,
    NoFinish,
    Incomplete,
    /// Only the sequence of saved occurrences is safe to show.
    Recorded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub stops: Vec<Stop>,
    pub connections: Vec<Connection>,
    pub decisions: Vec<Decision>,
    pub main: Vec<StopId>,
    pub loops: Vec<Loop>,
    pub progress: Progress,
    /// Skipped endpoints and expanded calls without a stop of their own.
    pub bypasses: Vec<usize>,
    pub parallel: Vec<Parallel>,
    pub simple: Option<Simple>,
}

impl Plan {
    pub fn new(run: &View, description: &Description) -> Self {
        if let Some(diagram) = run.chart.as_ref() {
            let mut p = Self::read(diagram, run, description);
            let mut seen = vec![false; description.visits.len()];
            for stop in &p.stops {
                for &id in &stop.visits {
                    seen[id] = true;
                }
            }
            // Endpoints are part of a track. An expanded composite
            // has child stops instead of a separate call stop. Keep
            // their recorded skips selectable below the drawing.
            for (i, v) in description.visits.iter().enumerate() {
                if seen[i] || v.status != crate::RunStepStatus::Skipped {
                    continue;
                }
                if let StepKey::Path(path) = &description.steps[v.step].key
                    && let Some((owner, card)) = diagram.resolve(path)
                    && card.invocations.iter().any(|c| {
                        owner.child(&c.id) == *path
                            && (c.src == "bruk.fail" || diagram.scope(path).0 == *path)
                    })
                {
                    p.bypasses.push(i);
                    seen[i] = true;
                }
            }
            if seen.iter().all(|ok| *ok) {
                return p;
            }
        }
        // An occurrence gets its own place on the line. Never expand a
        // saved attempt counter into imaginary visits, or consult a
        // current workflow to fill gaps in a frozen one.
        let stops = description
            .visits
            .iter()
            .enumerate()
            .map(|(index, v)| {
                let step = &description.steps[v.step];
                let title = if v.title.is_empty() {
                    format!("Step {}", v.row + 1)
                } else {
                    v.title.clone()
                };
                let title = if step.visits.len() > 1 {
                    format!("{title} · {}", v.occurrence())
                } else {
                    title
                };
                Stop {
                    title,
                    key: step.key.clone(),
                    part: None,
                    required: false,
                    lanes: vec![],
                    visits: vec![index],
                }
            })
            .collect::<Vec<_>>();
        let mut plan = Self {
            main: (0..stops.len()).collect(),
            stops,
            simple: Some(Simple::Recorded),
            ..Self::default()
        };
        plan.progress = plan.progress(run, description);
        plan
    }
    pub fn layout(&self, metrics: Metrics, folded: &BTreeSet<String>) -> Layout {
        Layout::place(self, metrics, folded)
    }
    pub fn outgoing(&self, id: StopId) -> impl Iterator<Item = (usize, &Connection)> {
        self.connections
            .iter()
            .enumerate()
            .filter(move |(_, c)| c.from == Some(id))
    }
}
