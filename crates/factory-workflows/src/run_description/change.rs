//! One part per owning step of a single recorded snapshot. An earlier
//! contributor is evidence about the history of the file, never a
//! substitute for an unknown last writer.
mod bookmark;
pub use bookmark::{Bookmark, BookmarkStatus};

use super::{Description, Entry, EntryKey, StepKey, View, VisitId};
use crate::{
    NodePath,
    changes::{Coverage, Patch, ReviewedFile, Snapshot},
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    pub lane: Option<NodePath>,
    pub coverage: Coverage,
    pub parts: Vec<Part>,
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub path: Option<NodePath>,
    pub title: String,
    pub description: Option<DescriptionBy>,
    pub commands: Vec<(EntryKey, String)>,
    pub files: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescriptionBy {
    pub agent: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub recorded: ReviewedFile,
    pub earlier: Vec<String>,
    pub possible: Vec<String>,
    pub patch: Option<Patch>,
}

#[derive(Default)]
struct Group {
    writers: BTreeSet<usize>,
    files: Vec<Item>,
}

impl Description {
    pub fn change(&self, view: &View, snapshot: &Snapshot) -> Change {
        let visits = self
            .visits
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let VisitId::Attempt(id) = &v.id else {
                    return None;
                };
                Some((id.as_str(), i))
            })
            .collect::<HashMap<_, _>>();
        let mut result = Change {
            key: snapshot.key.clone(),
            lane: snapshot.lane.clone(),
            coverage: snapshot.coverage,
            files: snapshot.files.len(),
            additions: 0,
            deletions: 0,
            parts: vec![],
            incomplete: snapshot.coverage != Coverage::Complete,
        };
        let mut groups: BTreeMap<usize, Group> = BTreeMap::new();
        for recorded in &snapshot.files {
            let file = &recorded.file;
            let writer = match recorded.last.as_slice() {
                [id] => visits.get(id.as_str()).copied(),
                _ => None,
            };
            let owner = writer
                .map(|i| self.visits[i].step)
                .filter(|&i| matches!(self.steps[i].key, StepKey::Path(_)));
            let group = groups.entry(owner.unwrap_or(usize::MAX)).or_default();
            if let (Some(_), Some(i)) = (owner, writer) {
                group.writers.insert(i);
            }
            let mut earlier = BTreeSet::new();
            let mut possible = BTreeSet::new();
            for id in &recorded.contributors {
                let Some(&i) = visits.get(id.as_str()) else {
                    continue;
                };
                let step = self.visits[i].step;
                if Some(step) == owner {
                    continue;
                }
                if recorded.last.contains(id) {
                    possible.insert(step);
                } else {
                    earlier.insert(step);
                }
            }
            let name = |i: &usize| self.steps[*i].title.clone();
            let patch = view.facts.changes.patches.get(&file.version).cloned();
            result.additions += file.additions;
            result.deletions += file.deletions;
            result.incomplete |=
                file.binary || !file.complete_patch(patch.as_deref().map(Vec::as_slice));
            group.files.push(Item {
                recorded: recorded.clone(),
                earlier: earlier.difference(&possible).map(name).collect(),
                possible: possible.iter().map(name).collect(),
                patch,
            });
        }
        for (index, group) in groups {
            let step = self.steps.get(index);
            let path = step.and_then(|s| match &s.key {
                StepKey::Path(p) => Some(p.clone()),
                _ => None,
            });
            let title = step.map_or_else(|| "Other changes".to_owned(), |s| s.title.clone());
            let description = group.writers.last().and_then(|&i| {
                let visit = &self.visits[i];
                let record = visit.record(view)?;
                if record.kind != "agent_task" {
                    return None;
                }
                let message = record.final_message.as_ref()?;
                if message.trim().is_empty() {
                    return None;
                }
                let agent = visit.actor.as_deref().filter(|s| !s.is_empty())?;
                Some(DescriptionBy {
                    agent: agent.to_owned(),
                    message: message.to_owned(),
                })
            });
            let mut commands = vec![];
            for &i in &group.writers {
                if self.visits[i].kind != "shell_command" {
                    continue;
                }
                for location in self.entries.iter().filter(|l| l.visit == Some(i)) {
                    if let Some(Entry::ToolCall {
                        record: Some(r),
                        target,
                        ..
                    }) = location.get(view)
                        && r.parent.is_none()
                        && r.child.is_none()
                        && !target.trim().is_empty()
                    {
                        commands.push((location.key.clone(), target.clone()));
                    }
                }
            }
            result.parts.push(Part {
                path,
                title,
                description,
                commands,
                files: group.files,
            });
        }
        result
    }
}

#[cfg(test)]
mod tests;
