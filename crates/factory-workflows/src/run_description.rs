//! One reading of the frozen run, shared by all its presentations. Keep
//! addresses into the source snapshot, never copies of output or patches.
use crate::{
    NodePath, RunStepStatus as Status, StepTranscriptEntry as Entry, WorkflowRunViewData as View,
    changes::Delta, run_facts::TryRecord, transcript::EntryId,
};
use std::collections::{BTreeMap, HashMap, HashSet};

pub mod change;
mod evidence;
pub mod graph;
pub mod headline;
pub mod map;
pub mod review;
pub mod story;
pub mod timeline;
pub mod upcoming;
pub use upcoming::Upcoming;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StepKey {
    Path(NodePath),
    /// Only meaningful within the displayed run. Empty paths don't match.
    Row(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VisitId {
    Attempt(String),
    Row(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub key: StepKey,
    pub title: String,
    pub part: Option<String>,
    /// Positions in Description::visits, in order of first observation.
    pub visits: Vec<usize>,
    /// Actual tries. A branch may skip this step many times before it runs.
    pub tries: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub id: VisitId,
    pub step: usize,
    pub row: usize,
    pub ordinal: usize,
    pub title: String,
    pub kind: String,
    pub actor: Option<String>,
    pub status: Status,
    pub parallel: bool,
    pub consequence: Consequence,
    pub returned_by: Option<String>,
    pub failure: Option<EntryId>,
    pub calls: usize,
    record: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Consequence {
    pub adverse: bool,
    /// This particular decision led back to previously visited work.
    pub sent_back: bool,
    pub route: Option<String>,
    pub exit_code: Option<i64>,
    pub choice: Option<String>,
}

impl Visit {
    pub fn record<'a>(&self, view: &'a View) -> Option<&'a TryRecord> {
        let VisitId::Attempt(id) = &self.id else {
            return None;
        };
        view.facts
            .tries
            .get(self.record?)
            .filter(|record| record.id == *id)
    }

    pub fn files<'a>(&self, view: &'a View) -> Option<&'a Delta> {
        view.facts.changes.attempts.get(&self.record(view)?.id)
    }

    /// The worker stays identifiable while an operator is answering.
    pub fn responsible(&self) -> Option<&str> {
        match self.status {
            Status::WaitingForAnswers | Status::NeedsApproval => Some("You"),
            _ => self.actor.as_deref(),
        }
    }

    /// Give a skipped pass its own address without calling it a try.
    pub fn occurrence(&self) -> String {
        if self.status == Status::Skipped {
            format!("Skip {}", self.ordinal)
        } else {
            format!("Try {}", self.ordinal)
        }
    }

    pub fn label(&self) -> &'static str {
        match self.status {
            Status::Done if self.consequence.adverse => "Didn’t pass",
            Status::Done => "Done",
            Status::Failed => "Failed",
            Status::Stopped => "Stopped",
            Status::Skipped => "Skipped",
            Status::Running => "Running",
            Status::TimedOut => "Timed out",
            Status::Paused
            | Status::Queued
            | Status::WaitingForAnswers
            | Status::NeedsApproval
            | Status::NeedsSignIn => "Waiting",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntryKey {
    Recorded(EntryId),
    Position(usize, Vec<usize>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub key: EntryKey,
    pub visit: Option<usize>,
    pub row: usize,
    pub path: Vec<usize>,
    /// Distinct calls made by this subagent, including its children.
    pub child_calls: usize,
    pub initial: Option<crate::transcript::Order>,
}

impl Location {
    pub fn get<'a>(&self, view: &'a View) -> Option<&'a Entry> {
        let (first, rest) = self.path.split_first()?;
        let mut entry = view.steps.get(self.row)?.transcript.get(*first)?;
        for i in rest {
            let Entry::Subagent { run, .. } = entry else {
                return None;
            };
            entry = run.entries.get(*i)?;
        }
        match &self.key {
            EntryKey::Recorded(id) if entry.id() != Some(*id) => None,
            _ => Some(entry),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Description {
    pub upcoming: Upcoming,
    pub steps: Vec<Step>,
    pub visits: Vec<Visit>,
    pub entries: Vec<Location>,
    pub calls: usize,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct FailureEvidence {
    pub call: Option<EntryKey>,
    pub diagnostic: Option<EntryKey>,
}
impl Description {
    /// A failed tool in the transcript can be incidental. Only link
    /// a recorded operation error or the result of the step itself
    /// when it took an adverse exit-code route.
    pub fn failure_evidence(&self, view: &View) -> FailureEvidence {
        let mut evidence = FailureEvidence::default();
        if view.execution_state != crate::RunExecutionState::Failed {
            return evidence;
        }
        let Some(index) = self
            .visits
            .iter()
            .rposition(|v| v.row == view.active_step_index)
        else {
            return evidence;
        };
        let v = &self.visits[index];
        let mut calls = 0;
        for loc in self
            .entries
            .iter()
            .filter(|loc| loc.visit == Some(index) && loc.path.len() == 1)
        {
            match loc.get(view) {
                Some(Entry::Failure { .. }) => evidence.diagnostic = Some(loc.key.clone()),
                Some(Entry::ToolCall {
                    record: Some(m), ..
                }) if (m.step_error && matches!(v.status, Status::Failed | Status::TimedOut))
                    || (v.kind == "shell_command"
                        && v.consequence.adverse
                        && m.exit_code.is_some_and(|code| {
                            code != 0 && Some(i64::from(code)) == v.consequence.exit_code
                        })) =>
                {
                    calls += 1;
                    evidence.call = Some(loc.key.clone());
                }
                _ => {}
            }
        }
        if calls > 1 {
            evidence.call = None;
        }
        evidence
    }
    pub fn step(&self, key: &StepKey) -> Option<&Step> {
        self.steps.iter().find(|step| &step.key == key)
    }
    pub fn visit(&self, id: &VisitId) -> Option<&Visit> {
        self.visits.iter().find(|visit| &visit.id == id)
    }
    pub fn at_row(&self, row: usize) -> Option<&Visit> {
        self.visits.iter().rev().find(|v| v.row == row)
    }

    /// The same live facts for a neighboring run, without walking
    /// potentially thousands of transcript entries for its summary.
    pub fn overview(view: &View) -> (headline::Headline, Option<upcoming::RequestAhead>) {
        let d = Self::build(view, false);
        (d.headline(view), d.upcoming.next_request(view))
    }

    pub fn from_view(view: &View) -> Self {
        Self::build(view, true)
    }

    fn build(view: &View, index_entries: bool) -> Self {
        let mut description = Self::default();
        let recorded: HashSet<_> = view.facts.tries.iter().map(|t| t.row).collect();
        let mut rows = view
            .steps
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                !recorded.contains(i) && (s.status != Status::Queued || !s.transcript.is_empty())
            })
            .map(|(i, _)| i)
            .peekable();
        let mut steps = HashMap::new();
        let mut attempts = HashMap::new();
        let mut legacy = HashMap::new();
        // Skips have no work ID. Insert these and older rows around
        // recorded visits without ever sorting redispatches by row.
        for (i, t) in view.facts.tries.iter().enumerate() {
            while let Some(row) = rows.next_if(|row| *row < t.row) {
                legacy.insert(row, description.push(view, &mut steps, row, None));
            }
            attempts.insert(
                t.id.as_str(),
                description.push(view, &mut steps, t.row, Some(i)),
            );
        }
        for row in rows {
            legacy.insert(row, description.push(view, &mut steps, row, None));
        }
        description.add_evidence(view);
        description.upcoming = Upcoming::from_view(view);
        if !index_entries {
            return description;
        }
        let mut seen = HashSet::new();
        for (row, step) in view.steps.iter().enumerate() {
            let mut path = Vec::new();
            let mut ancestors = Vec::<Option<usize>>::new();
            walk(&step.transcript, &mut path, &mut |path, entry| {
                ancestors.truncate(path.len() - 1);
                let key = if let Some(id) = entry.id() {
                    if !seen.insert(id) {
                        ancestors.push(None);
                        return;
                    }
                    EntryKey::Recorded(id)
                } else {
                    EntryKey::Position(row, path.to_vec())
                };
                let visit = entry
                    .record()
                    .and_then(|m| attempts.get(m.attempt.as_str()))
                    .or_else(|| legacy.get(&row))
                    .copied();
                if matches!(entry, Entry::ToolCall { .. }) {
                    description.calls += 1;
                    for &parent in ancestors.iter().flatten() {
                        description.entries[parent].child_calls += 1;
                    }
                    if let Some(i) = visit {
                        description.visits[i].calls += 1;
                    }
                }
                if matches!(entry, Entry::Failure { .. })
                    && let Some(i) = visit
                {
                    description.visits[i].failure = entry.id();
                }
                ancestors.push(Some(description.entries.len()));
                description.entries.push(Location {
                    child_calls: 0,
                    initial: entry.record().map(|m| m.initial),
                    key,
                    visit,
                    row,
                    path: path.to_vec(),
                });
            });
        }
        description
    }

    fn push(
        &mut self,
        view: &View,
        steps: &mut HashMap<StepKey, usize>,
        row: usize,
        record: Option<usize>,
    ) -> usize {
        let saved = view.steps.get(row);
        let t = record.map(|i| &view.facts.tries[i]);
        let path = t
            .map(|t| &t.path)
            .or_else(|| saved.map(|s| &s.node_path))
            .filter(|p| !p.is_empty());
        let key = path
            .cloned()
            .map(StepKey::Path)
            .unwrap_or(StepKey::Row(row));
        let title = t
            .map(|t| &t.title)
            .or_else(|| saved.map(|s| &s.title))
            .cloned()
            .unwrap_or_default();
        let step = *steps.entry(key.clone()).or_insert_with(|| {
            let i = self.steps.len();
            let part = path.and_then(|path| evidence::part(view.chart.as_ref()?, path));
            self.steps.push(Step {
                key,
                title: title.clone(),
                part,
                visits: vec![],
                tries: 0,
            });
            i
        });
        let group = &mut self.steps[step];
        let index = self.visits.len();
        group.visits.push(index);
        let status = t
            .and_then(|t| t.outcome)
            .or_else(|| saved.map(|s| s.status))
            .unwrap_or_default();
        let ordinal = if status == Status::Skipped {
            group.visits.len() - group.tries
        } else {
            group.tries += 1;
            group.tries
        };
        let kind = t
            .map(|t| &t.kind)
            .or_else(|| saved.map(|s| &s.step_kind))
            .cloned()
            .unwrap_or_default();
        self.visits.push(Visit {
            id: t.map_or(VisitId::Row(row), |t| VisitId::Attempt(t.id.clone())),
            step,
            row,
            ordinal,
            title,
            kind,
            actor: None,
            status,
            parallel: false,
            consequence: Consequence::default(),
            returned_by: None,
            failure: None,
            calls: 0,
            record,
        });
        index
    }
}

fn walk(entries: &[Entry], path: &mut Vec<usize>, f: &mut impl FnMut(&[usize], &Entry)) {
    for (i, entry) in entries.iter().enumerate() {
        path.push(i);
        f(path, entry);
        if let Entry::Subagent { run, .. } = entry {
            walk(&run.entries, path, f);
        }
        path.pop();
    }
}
