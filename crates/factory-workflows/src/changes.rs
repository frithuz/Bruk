//! Immutable review manifests. A patch belongs to its content version.
//! Only the producer compares checkouts. Replaying does no file I/O.
use crate::NodePath;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Complete,
    Partial,
    Unavailable,
    /// A baseline existed but collecting the checkout failed.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub renamed_from: Option<String>,
    pub before_mode: Option<String>,
    pub mode: Option<String>,
    pub binary: bool,
    pub additions: usize,
    pub deletions: usize,
    /// Both content identities, names and modes, even for binary edits.
    pub version: String,
    pub content: Option<String>,
}

/// Half-open, zero-based ranges in the original and resulting text.
/// The header uses one-based positions except at empty insertion points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub before: std::ops::Range<u32>,
    pub after: std::ops::Range<u32>,
}
impl std::fmt::Display for Hunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let start = |r: &std::ops::Range<u32>| r.start + u32::from(!r.is_empty());
        write!(
            f,
            "@@ -{},{} +{},{} @@",
            start(&self.before),
            self.before.len(),
            start(&self.after),
            self.after.len()
        )
    }
}

/// The same coordinates can be streamed into a tool result or retained
/// in a review. An absent old coordinate is an addition.
pub enum PatchPart<'a> {
    Header(Hunk),
    Row {
        old: Option<u32>,
        new: Option<u32>,
        text: &'a str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

impl File {
    /// Verify that the retained lines cover all measured edits. Gaps
    /// between hunks must skip the same number of unchanged lines on
    /// both sides. Metadata-only changes do not require a text patch.
    pub fn complete_patch(&self, patch: Option<&[Line]>) -> bool {
        let mut old = 0;
        let mut new = 0;
        let mut removed = 0;
        let mut added = 0;
        for line in patch.unwrap_or_default() {
            let gap = |pos: u32, last: u32| pos.checked_sub(last)?.checked_sub(1);
            let Some(skip) = line
                .old
                .and_then(|n| gap(n, old))
                .or_else(|| line.new.and_then(|n| gap(n, new)))
            else {
                return false;
            };
            if line.old.is_some_and(|n| gap(n, old) != Some(skip))
                || line.new.is_some_and(|n| gap(n, new) != Some(skip))
            {
                return false;
            }
            let (Some(a), Some(b)) = (old.checked_add(skip), new.checked_add(skip)) else {
                return false;
            };
            old = line.old.unwrap_or(a);
            new = line.new.unwrap_or(b);
            removed += usize::from(line.new.is_none());
            added += usize::from(line.old.is_none());
        }
        self.additions == added && self.deletions == removed
    }
}

/// An approval can only authorize the original checkout. A request
/// to inspect new manual edits authorizes no version for delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckoutPolicy {
    #[default]
    Unchanged,
    RecheckEdits,
}

/// Identity of the checkout when the worker first opened this occurrence.
/// File versions include both paths, modes and content identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSeal {
    pub key: String,
    pub coverage: Coverage,
    pub lane: Option<NodePath>,
}

impl Snapshot {
    pub fn seal(&self) -> ReviewSeal {
        ReviewSeal {
            key: self.key.clone(),
            coverage: self.coverage,
            lane: self.lane.clone(),
        }
    }
}

pub type Patch = Arc<Vec<Line>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delta {
    pub coverage: Coverage,
    pub files: Vec<File>,
    pub provisional: bool,
    pub shared: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// An isolated checkout stays separate until a recorded merge.
    pub lane: Option<NodePath>,
    pub key: String,
    pub coverage: Coverage,
    pub files: Vec<File>,
    pub writers: Vec<String>,
    pub attempts: BTreeMap<String, Delta>,
    pub patches: BTreeMap<String, Patch>,
    pub gate: Option<String>,
    pub merged: Vec<NodePath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedFile {
    pub file: File,
    pub contributors: Vec<String>,
    /// Empty means unknown, multiple means ambiguous.
    pub last: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub key: String,
    pub coverage: Coverage,
    pub files: Vec<ReviewedFile>,
    pub lane: Option<NodePath>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub latest: Option<Snapshot>,
    pub lanes: BTreeMap<NodePath, Snapshot>,
    pub gates: BTreeMap<String, Snapshot>,
    pub attempts: BTreeMap<String, Delta>,
    pub patches: BTreeMap<String, Patch>,
}

impl Changes {
    pub fn apply(&mut self, update: &Update) {
        self.patches.extend(update.patches.clone());
        self.attempts.extend(update.attempts.clone());
        let previous = match &update.lane {
            Some(path) => self.lanes.get(path),
            None => self.latest.as_ref(),
        };
        let known = previous.filter(|s| s.coverage == Coverage::Complete);
        let by_name = known
            .into_iter()
            .flat_map(|s| s.files.iter())
            .map(|f| (f.file.path.as_str(), f))
            .collect::<BTreeMap<_, _>>();
        let files = update
            .files
            .iter()
            .map(|file| {
                let prior = by_name
                    .get(file.path.as_str())
                    .or_else(|| by_name.get(file.renamed_from.as_deref()?));
                if let Some(old) = prior
                    && old.file.version == file.version
                {
                    return (*old).clone();
                }
                let mut contributors = prior.map(|f| f.contributors.clone()).unwrap_or_default();
                let mut last = if update.coverage == Coverage::Complete && known.is_some() {
                    update.writers.clone()
                } else {
                    Vec::new()
                };
                if !update.merged.is_empty() {
                    for original in self
                        .lanes
                        .values()
                        .filter(|s| {
                            s.coverage == Coverage::Complete
                                && s.lane.as_ref().is_some_and(|l| update.merged.contains(l))
                        })
                        .flat_map(|s| &s.files)
                        .filter(|f| {
                            f.file.path == file.path
                                && f.file.mode == file.mode
                                && f.file.content == file.content
                        })
                    {
                        for id in &original.contributors {
                            if !contributors.contains(id) {
                                contributors.push(id.clone());
                            }
                        }
                        last.extend_from_slice(&original.last);
                    }
                }
                for id in &last {
                    if !contributors.contains(id) {
                        contributors.push(id.clone());
                    }
                }
                ReviewedFile {
                    file: file.clone(),
                    contributors,
                    last,
                }
            })
            .collect();
        let next = Snapshot {
            key: update.key.clone(),
            coverage: update.coverage,
            files,
            lane: update.lane.clone(),
        };
        if let Some(id) = &update.gate {
            // Reopening a held gate must not bind it to a later copy.
            self.gates.entry(id.clone()).or_insert_with(|| next.clone());
        }
        // Consume only the lanes named by the recorded merge, after
        // attributing files. Their review snapshots stay in gates.
        for lane in &update.merged {
            self.lanes.remove(lane);
        }
        if let Some(path) = &update.lane {
            self.lanes.insert(path.clone(), next);
        } else {
            self.latest = Some(next);
        }
    }
}
