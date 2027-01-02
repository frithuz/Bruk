//! Workspace host for chart invocations. Only pending machine work can
//! request a merge, and the host never decides which results to retain.

use super::{
    LANE_COPY_PREFIX, RunnerEvent, lanes,
    steps::{LaneScope, StepEnv},
};
use factory_secrets::SecretRedactor;
use factory_workflow_runtime::execution::{Execution, Lane};
use factory_workflows::{
    NodePath,
    machine::{Work, WorkId},
    registry::Operation,
    run_hold::{LaneCopy, MergeConflict, StepSettingsChange},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::mpsc::Sender,
};

mod merge;

/// Branch movement requires an operator decision. Other unsafe writes
/// are restored and sent to the invocation's error transition.
#[derive(Debug)]
pub(crate) struct WorkspaceFailure {
    pub message: String,
    pub moved: Option<String>,
}

impl From<String> for WorkspaceFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            moved: None,
        }
    }
}
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Active {
    id: WorkId,
    lanes: Vec<Lane>,
    dir: PathBuf,
    canceled: bool,
    checked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Block {
    visit: String,
    parent: PathBuf,
    start: Option<String>,
    copies: BTreeMap<String, LaneCopy>,
    stopped: BTreeSet<String>,
    merge: Option<merge::Applied>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ChartLanes {
    root: PathBuf,
    checkout: PathBuf,
    blocks: BTreeMap<NodePath, Block>,
    retired: Vec<LaneCopy>,
    // Uncertain work is tracked by the journal. Only cancellation
    // barriers must still wait when a checkpoint is reopened.
    #[serde(default, serialize_with = "stopping_workers")]
    active: Vec<Active>,
    #[serde(skip)]
    checks: BTreeMap<PathBuf, factory_modules::WorkspaceSnapshot>,
    #[serde(skip)]
    tx: Option<Sender<RunnerEvent>>,
    #[serde(skip, default = "SecretRedactor::empty")]
    redactor: SecretRedactor,
}

fn stopping_workers<S: serde::Serializer>(
    active: &[Active],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    active
        .iter()
        .filter(|job| job.canceled)
        .collect::<Vec<_>>()
        .serialize(serializer)
}

impl ChartLanes {
    /// The run coordinator has reconciled outstanding effects and confirmed
    /// that no workers from the preceding process can still be running.
    pub(crate) fn acknowledged_after_recovery(&mut self) {
        let canceled: Vec<_> = self
            .active
            .iter()
            .filter(|job| job.canceled)
            .map(|job| job.id.clone())
            .collect();
        for id in canceled {
            self.stopped(&id);
        }
    }

    pub(crate) fn new(run_dir: PathBuf, checkout: PathBuf) -> Self {
        Self {
            root: run_dir,
            checkout,
            blocks: BTreeMap::new(),
            retired: vec![],
            active: vec![],
            checks: BTreeMap::new(),
            tx: None,
            redactor: SecretRedactor::empty(),
        }
    }

    /// Checks that lanes read from a checkpoint are this run's own before anything is looked at or
    /// written in them: in its folder `root` and its `checkout`, with no copy but those the
    /// checkpoint lists in `copies` (BRUK-924).
    pub(crate) fn check_folders(
        &mut self,
        root: &Path,
        checkout: &Path,
        copies: &[LaneCopy],
    ) -> Result<(), String> {
        let own = self.copies();
        if self.blocks.is_empty() && own.is_empty() {
            // Nothing is there yet. Copies go in the run's folder as it is now.
            self.root = root.to_path_buf();
        }
        let is_copy = |dir: &Path| own.iter().any(|copy| copy.dir == dir);
        let is_own = |dir: &Path| dir == checkout || is_copy(dir);
        let fits = self.root == root
            && self.checkout == checkout
            && own.iter().all(|copy| {
                factory_runner_api::is_run_lane(root, &copy.dir)
                    && copies.iter().any(|listed| listed.dir == copy.dir)
            })
            && self.blocks.values().all(|block| {
                let conflict = block.merge.as_ref().and_then(|merge| merge.conflict());
                is_own(&block.parent) && conflict.is_none_or(|c| c.dir == block.parent)
            })
            && self.active.iter().all(|job| is_own(&job.dir));
        if fits {
            Ok(())
        } else {
            Err("The saved lane folders aren't this run's own.".into())
        }
    }

    pub(crate) fn set_redactor(&mut self, redactor: &SecretRedactor) {
        self.redactor = redactor.clone();
    }

    pub(crate) fn prepare(
        &mut self,
        lanes: Vec<Lane>,
        work: &Work,
        index: usize,
        descriptor: &factory_workflows::registry::Descriptor,
        env: &mut StepEnv<'_>,
    ) -> Result<(), String> {
        let checked = matches!(
            descriptor.operation,
            Operation::Shell | Operation::Module(..)
        ) && !descriptor.writes_workspace(&work.input);
        self.tx = Some(env.tx.clone());
        self.set_redactor(&env.redactor);
        let (dir, copy, shared) = self.begin(lanes, work, checked)?;
        if checked && !self.checks.contains_key(&dir) {
            log::warn!(target: "bruk::workflow",
                "workflow.step.read_only_unchecked {} step_index={index} err=snapshot_failed",
                work.id.log_fields());
        }
        env.working_dir = dir;
        env.shared_working_dir = shared;
        if let Some(copy) = copy {
            env.diff_base.scratch_index = self.root.join(format!("diff-{}.index", work.id.attempt));
            env.lane = Some(LaneScope {
                block_name: copy.block.to_string(),
                block: copy.block,
                lane: copy.lane,
                start: copy.start,
            });
        }
        Ok(())
    }

    /// The folders a step in `lanes` works in or takes its files from: the run's checkout, then
    /// the copy of each writing lane, outermost first. Also whether starting the step would first
    /// make a lane's copy of the last one.
    pub(crate) fn workspaces(&self, lanes: &[Lane]) -> (Vec<PathBuf>, bool) {
        let mut dirs = vec![self.checkout.clone()];
        for lane in lanes.iter().filter(|lane| lane.writes) {
            let copy = self
                .blocks
                .get(&lane.block)
                .filter(|block| block.visit == lane.visit)
                .and_then(|block| block.copies.get(&lane.id));
            let Some(copy) = copy else {
                return (dirs, true);
            };
            dirs.push(copy.dir.clone());
        }
        (dirs, false)
    }

    /// The lanes still going that undoing `change` in `dir` would leave with it, or unable to merge.
    /// Their copies come from `dir`, at any depth, and don't have its files as they were before it,
    /// or their block started from `dir` with the change, which a merge then expects to find there.
    /// Only a checkpoint an older Bruk saved has them: a change is settled before a copy is made of
    /// it. A copy that can't be checked is an error.
    pub(crate) fn with_change(
        &self,
        dir: &Path,
        change: &factory_types::AgentSettingsChange,
    ) -> Result<Vec<String>, String> {
        let mut from = vec![dir];
        let mut found = vec![];
        // A block's path sorts before those of the blocks within its lanes.
        for block in self.blocks.values().filter(|block| block.merge.is_none()) {
            if !from.contains(&block.parent.as_path()) {
                continue;
            }
            let mut without = vec![];
            for (id, copy) in &block.copies {
                if block.stopped.contains(id) {
                    continue;
                }
                from.push(&copy.dir);
                let differing = change
                    .differing_in(&copy.dir)
                    .map_err(|err| format!("the copy of lane '{id}' can't be checked: {err}"))?;
                let lanes = if differing.is_empty() {
                    &mut without
                } else {
                    &mut found
                };
                lanes.push(id.clone());
            }
            if !without.is_empty() && block.parent == dir && self.undo_moves_start(block, change)? {
                found.extend(without);
            }
        }
        Ok(found)
    }

    /// Whether `block`'s parent still is as the block started, as its merge needs, and undoing
    /// `change` there would end that. What git ignores is in no tree, so it doesn't count.
    fn undo_moves_start(
        &self,
        block: &Block,
        change: &factory_types::AgentSettingsChange,
    ) -> Result<bool, String> {
        let Some(start) = &block.start else {
            return Ok(false);
        };
        let differing = change.differing_in(&block.parent)?;
        if differing.is_empty() {
            return Ok(false);
        }
        let scratch = self.root.join("undo.index");
        if lanes::tree_of(&block.parent, &scratch, &[])? != *start {
            return Ok(false);
        }
        for path in differing {
            if !lanes::is_ignored(&block.parent, path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn begin(
        &mut self,
        lanes: Vec<Lane>,
        work: &Work,
        checked: bool,
    ) -> Result<(PathBuf, Option<LaneCopy>, bool), String> {
        let mut dir = self.checkout.clone();
        let mut copy = None;
        for lane in &lanes {
            if let Some(block) = self.blocks.get(&lane.block)
                && block.visit != lane.visit
            {
                let previous = self.blocks.remove(&lane.block).unwrap();
                self.retired.extend(previous.copies.into_values());
            }
            let block = self
                .blocks
                .entry(lane.block.clone())
                .or_insert_with(|| Block {
                    parent: dir.clone(),
                    visit: lane.visit.clone(),
                    start: None,
                    copies: BTreeMap::new(),
                    stopped: BTreeSet::new(),
                    merge: None,
                });
            if !lane.writes {
                continue;
            }
            if !block.copies.contains_key(&lane.id) {
                if let Some(error) = lanes::needs_git(&dir) {
                    return Err(format!(
                        "Parallel state '{}' has lanes that change files. {error}",
                        lane.block
                    ));
                }
                std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
                let scratch = self.root.join("copy.index");
                let start = lanes::tree_of(&dir, &scratch, &[])?;
                if block
                    .start
                    .as_ref()
                    .is_some_and(|previous| previous != &start)
                {
                    return Err(format!(
                        "Workspace changed during parallel entry for {}",
                        lane.block
                    ));
                }
                let at = copy_dir(&self.root, lane);
                let made = lanes::make_copy(&dir, &at, &start, &lane.block, &lane.id, &scratch)?;
                block.start = Some(start);
                block.copies.insert(lane.id.clone(), made);
            }
            let owned = &block.copies[&lane.id];
            dir = owned.dir.clone();
            copy = Some(owned.clone());
        }
        // Gates consume no process slot and do not hold a read-only check
        // open. Shared read-only steps close one check at the last exit.
        if checked
            && !self.checks.contains_key(&dir)
            && let Ok(snapshot) = factory_modules::workspace_snapshot(&dir)
        {
            self.checks.insert(dir.clone(), snapshot);
        }
        let shared = lanes.last().is_some_and(|l| !l.writes);
        if !self.active.iter().any(|job| job.id == work.id) {
            self.active.push(Active {
                id: work.id.clone(),
                dir: dir.clone(),
                lanes,
                canceled: false,
                checked,
            });
        }
        Ok((dir, copy, shared))
    }

    fn end(&mut self, id: &WorkId) -> Result<Active, WorkspaceFailure> {
        let index = self
            .active
            .iter()
            .position(|a| &a.id == id)
            .ok_or_else(|| "Lane work is not running".to_owned())?;
        let job = self.active.remove(index);
        if job.checked
            && !self
                .active
                .iter()
                .any(|active| active.checked && active.dir == job.dir)
            && let Some(snapshot) = self.checks.remove(&job.dir)
        {
            let check = factory_modules::check_read_only(&snapshot)?;
            if !check.is_clean() {
                return Err(WorkspaceFailure {
                    message: super::read_only_failure(&[(id.path.to_string(), true)], &check),
                    moved: check.head_moved,
                });
            }
        }
        Ok(job)
    }

    pub(crate) fn complete(
        &mut self,
        id: &WorkId,
        result: &mut Value,
    ) -> Result<(), WorkspaceFailure> {
        let job = self.end(id)?;
        if job.canceled {
            return Err("Lane was canceled".to_owned().into());
        }
        let Some(lane) = job.lanes.last() else {
            return Ok(());
        };
        let changes = if let Some(copy) = self
            .blocks
            .get(&lane.block)
            .and_then(|b| b.copies.get(&lane.id))
        {
            let tree = lanes::tree_of(&copy.dir, &self.root.join("changes.index"), &copy.links)?;
            let mut changes = lanes::changes_between(&copy.dir, &copy.start, &tree)?;
            self.redactor.redact_diffs(&mut changes.files);
            let files = changes
                .files
                .iter()
                .map(factory_types::DiffFileChange::without_contents)
                .collect::<Vec<_>>();
            self.publish(lane, changes.files);
            json!({"summary":self.redactor.redact(&changes.summary),"diff":self.redactor.redact(&changes.diff),"files":files})
        } else {
            json!({"summary":lanes::NO_CHANGES,"diff":"","files":[]})
        };
        if let Some(map) = result.as_object_mut() {
            // A provider can publish its own field called changes.
            map.entry("changes").or_insert(changes);
        }
        Ok(())
    }

    fn publish(&self, lane: &Lane, diffs: Vec<factory_types::DiffFileChange>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(RunnerEvent::LaneDiffUpdated {
                block: lane.block.clone(),
                block_name: lane.block.to_string(),
                lane: lane.id.clone(),
                diffs,
            });
        }
    }

    pub(crate) fn cancel(&mut self, id: &WorkId) {
        if let Some(job) = self.active.iter_mut().find(|job| &job.id == id) {
            job.canceled = true;
        }
    }

    /// A held lane can be withdrawn on resume before it gets a new worker.
    /// Drop the last displayed diff as soon as this region loses its work.
    pub(crate) fn withdrawn(&mut self, id: &WorkId, run: &Execution) -> Vec<RunnerEvent> {
        let mut events = vec![];
        for (path, block) in &mut self.blocks {
            if !id.path.is_within(path) {
                continue;
            }
            let lane = &id.path.ids()[path.ids().len()];
            if !block.copies.contains_key(lane)
                || run
                    .pending()
                    .iter()
                    .any(|w| w.id.path.is_within(&path.child(lane)))
            {
                continue;
            }
            if block.stopped.insert(lane.clone()) {
                events.push(RunnerEvent::LaneDiffUpdated {
                    block: path.clone(),
                    block_name: path.to_string(),
                    lane: lane.clone(),
                    diffs: vec![],
                });
            }
        }
        events
    }

    pub(crate) fn stopped(&mut self, id: &WorkId) {
        let Ok(job) = self.end(id) else {
            return;
        };
        if !job.canceled {
            return;
        }
        if let Some(lane) = job.lanes.last() {
            if let Some(block) = self.blocks.get_mut(&lane.block)
                && block.visit == lane.visit
            {
                block.stopped.insert(lane.id.clone());
            }
            self.publish(lane, vec![]);
        }
    }

    pub(crate) fn copies(&self) -> Vec<LaneCopy> {
        self.blocks
            .values()
            .flat_map(|b| b.copies.values())
            .chain(&self.retired)
            .cloned()
            .collect()
    }

    pub(crate) fn cleanup(&mut self) {
        if !self.active.is_empty() {
            return;
        }
        for copy in self.copies() {
            if copy.dir.parent() == Some(self.root.as_path())
                && copy
                    .dir
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(LANE_COPY_PREFIX))
            {
                lanes::remove_copy(&copy.dir);
            }
        }
        self.blocks.clear();
        self.retired.clear();
    }
}

fn copy_dir(root: &Path, lane: &Lane) -> PathBuf {
    let base = format!(
        "{LANE_COPY_PREFIX}{}-{}",
        lane.block.to_string().replace('/', "-"),
        lane.id
    );
    std::iter::once(root.join(&base))
        .chain((2..).map(|n| root.join(format!("{base}-{n}"))))
        .find(|dir| !dir.exists())
        .expect("a free lane name")
}
