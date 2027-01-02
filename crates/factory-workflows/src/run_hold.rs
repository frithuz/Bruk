//! Live agent checks and the operator-facing details of a suspended run.

use std::collections::BTreeMap;
use std::path::PathBuf;

use factory_types::{AgentProviderId, AgentSettingsChange, WorkKey};
use serde::{Deserialize, Serialize};

use crate::definitions::{AgentTaskStepDef, BrukCatalog, WorkflowDef};

use crate::node_path::NodePath;
use crate::step_context::step_provider_and_model;
use crate::workflow_run::RunStepStatus;

/// The agent and model an agent step runs with, as the step, its agent definition and the
/// project's settings resolve them. `None` for the model leaves it to the agent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StepAgent {
    pub provider: AgentProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// An agent step a run may reach, with the agent and model it runs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStepRef {
    pub step_id: String,
    pub title: String,
    pub agent: StepAgent,
}

/// What resolves an agent step's agent and model besides the step: the catalog its agent
/// definition comes from, and the project's default agent and model override.
#[derive(Debug, Clone, Copy)]
pub struct StepAgentDefaults<'a> {
    pub catalog: &'a BrukCatalog,
    pub default_provider: &'a AgentProviderId,
    pub model_override: Option<&'a str>,
}

impl StepAgentDefaults<'_> {
    /// The agent and model `step` runs with. `None` when its agent definition isn't in the
    /// catalog: the step fails saying so, whatever its agent.
    pub fn agent_of(&self, step: &AgentTaskStepDef) -> Option<StepAgent> {
        let agent = match step
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(reference) => Some(self.catalog.resolve_agent(reference).ok()?),
            None => None,
        };
        let (provider, model) = step_provider_and_model(
            step,
            agent.as_ref(),
            self.default_provider.clone(),
            self.model_override,
        );
        Some(StepAgent { provider, model })
    }

    /// The agent step `step` is, when it is one.
    pub fn agent_step(&self, step: &AgentTaskStepDef) -> Option<AgentStepRef> {
        Some(AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: self.agent_of(step)?,
        })
    }
}

/// Only static agent fields participate in provider and access checks.
pub fn preflight_agent(
    id: &str,
    title: &str,
    mut input: serde_json::Value,
) -> Option<AgentTaskStepDef> {
    let map = input.as_object_mut()?;
    map.remove("lanes");
    map.remove("conversation");
    map.remove("artifacts");
    map.remove("artifact_versions");
    map.insert("inputs".into(), serde_json::json!({}));
    map.insert("id".into(), id.into());
    map.insert("name".into(), title.into());
    serde_json::from_value(input).ok()
}

pub fn visit_agent_steps(
    workflow: &WorkflowDef,
    catalog: &BrukCatalog,
    visit: &mut impl FnMut(&AgentTaskStepDef),
) {
    fn walk(
        doc: &crate::chart::Document,
        catalog: &BrukCatalog,
        seen: &mut std::collections::BTreeSet<String>,
        visit: &mut impl FnMut(&AgentTaskStepDef),
    ) {
        for site in crate::registry::sites(doc.machine()) {
            if site.kind != crate::registry::Kind::Invoke {
                continue;
            }
            let src = site.value["src"].as_str().unwrap_or_default();
            if src == "bruk.agent" {
                if let Some(step) = preflight_agent(
                    site.value["id"].as_str().unwrap_or_default(),
                    &site.title(doc.machine()),
                    site.value["input"].clone(),
                ) {
                    visit(&step);
                }
            } else if let Some(id) = src.strip_prefix("composite/")
                && let Some(entry) = catalog.charts.composite(id)
                && seen.insert(entry.canonical_id())
            {
                walk(&entry.document, catalog, seen, visit);
            }
        }
    }
    if let Ok(doc) = workflow.document() {
        walk(&doc, catalog, &mut Default::default(), visit)
    }
}

pub fn agent_steps(workflow: &WorkflowDef, defaults: StepAgentDefaults<'_>) -> Vec<AgentStepRef> {
    let mut result = vec![];
    visit_agent_steps(workflow, defaults.catalog, &mut |step| {
        result.extend(defaults.agent_step(step))
    });
    result
}

pub fn definite_agent_steps_from_start(
    workflow: &WorkflowDef,
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    let charts = &defaults.catalog.charts;
    charts
        .freeze(&workflow.canonical_id())
        .and_then(|f| f.planned_work(&charts.registry, &[]))
        .unwrap_or_default()
        .into_iter()
        .filter(|w| w.src == "bruk.agent")
        .filter_map(|w| preflight_agent(w.path.id()?, &w.title, w.input))
        .filter_map(|step| defaults.agent_step(&step))
        .collect()
}

pub fn case_agent_steps(
    workflow: &WorkflowDef,
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    let definite = definite_agent_steps_from_start(workflow, defaults);
    agent_steps(workflow, defaults)
        .into_iter()
        .filter(|a| !definite.contains(a))
        .collect()
}

/// The step a held run stopped before, as its run view numbers it from 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldStep {
    pub index: usize,
    pub title: String,
    /// Where it is in the workflow (BRUK-164); empty in a record an older Bruk saved.
    #[serde(default, skip_serializing_if = "NodePath::is_empty")]
    pub path: NodePath,
}

/// What a run held before a step keeps, to go on from there or start again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRunRecord {
    /// The run's title: its issue's title, or else its workflow's name.
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_key: Option<WorkKey>,
    /// Every work input, so Restart Fresh can check authors beyond the primary work item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_keys: Vec<WorkKey>,
    /// Private checkout metadata retained for a fresh start, even after the queue changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<factory_module_api::issues::PullRequest>,
    #[serde(default)]
    pub checkout_retry: factory_types::CheckoutRetrySettings,
    /// A pull request checkout exhausted its attempts. Retry starts before step one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_attempts: Option<u16>,
    /// The inputs the run was started with, as its steps read them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// The workflow as the run started it, which it goes on with.
    pub workflow: WorkflowDef,
    /// The step the run stopped before.
    pub before_step: HeldStep,
    /// The agent steps the run would definitely reach when it stopped (BRUK-169), which have to be
    /// reachable for it to go on.
    pub ahead: Vec<AgentStepRef>,
    /// Where the run goes on from; `None` for a run held before it started, which Resume starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<RunResume>,
    /// For a run that timed out at `before_step` (BRUK-116): how long, in seconds, the step's
    /// agent had sent nothing when Bruk stopped it. Going on runs that step again (Retry Step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_secs: Option<u64>,
    /// For a run that timed out at `before_step` while its agent waited for subagents: the ones
    /// still running, which had gone quiet too (BRUK-123), as people read them (`Reviewer
    /// (reviewer-1)`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quiet_subagents: Vec<String>,
    /// For a run whose step `before_step` found its agent signed out (BRUK-117): going on runs
    /// that step again (Retry Step), once the agent is signed in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_out: bool,
    /// For a run whose read-only step `before_step` moved its checkout in a way Bruk doesn't undo
    /// (BRUK-131): what its agent did, for people to read after its name ("checked out `fix` in
    /// place of `main`"). Going on runs that step again (Retry Step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<String>,
    /// For a run held before the agent step `before_step` because an earlier step changed the
    /// agents' settings, hooks or rules (BRUK-154): the change is its resume's
    /// [`RunResume::pending_settings`], and going on keeps it or puts those files back first (Keep
    /// or Undo).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settings_changed: bool,
    /// For a run held at a parallel block's join because its lanes' changes conflict (BRUK-176):
    /// the files and the lanes. Going on (Resume) checks the files again; Keep <lane>'s version
    /// puts that lane's version of each file it changed in place first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_conflict: Option<MergeConflict>,
}

impl HeldRunRecord {
    /// The change to the agents' settings nobody has kept or put back yet, when there is one.
    pub fn pending_settings(&self) -> Option<&StepSettingsChange> {
        self.resume.as_ref()?.pending_settings.as_ref()
    }
}

/// What an agent step changed in the agents' settings, hooks or rules (BRUK-154), which no later
/// agent step of its run loads before someone keeps it or puts those files back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSettingsChange {
    /// The step that changed them, as its run view titles it.
    pub step: String,
    /// Its agent, as people read it (`Claude`).
    pub agent: String,
    pub change: AgentSettingsChange,
    /// The lane of a parallel block the step ran in, when it ran in a writing lane's copy of the
    /// run's files (BRUK-176), by its id: the change holds that lane before its own next agent step,
    /// and once the block's join brings the lane's changes in, the run before its next one after
    /// the block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Where the changed files are, when that isn't the run's working directory: the copy of the
    /// writing lane the step ran in (BRUK-176), which Keep and Undo act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    /// The steps of other lanes that changed some of the same files, once a join merged what they
    /// did: `change` is then all of it, as it can only be kept or undone together (BRUK-924).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<SettingsChangedBy>,
}

/// An agent step that changed the agents' settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsChangedBy {
    pub step: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
}

impl StepSettingsChange {
    /// Takes in `other`, a change in the same folder to some of the same files.
    pub fn join(&mut self, other: Self) {
        self.also.push(SettingsChangedBy {
            step: other.step,
            agent: other.agent,
            lane: other.lane,
        });
        self.also.extend(other.also);
        self.change.absorb(other.change);
    }

    /// What holds the run for it: `"Claude changed the agents' settings in step 'Implement'"`,
    /// or in a lane, `"… in step 'Implement' of lane 'claude'"`.
    pub fn cause(&self) -> String {
        let mut cause = if self.change.files.is_empty() && !self.change.truncated.is_empty() {
            format!(
                "Bruk couldn't check all the agents' settings in step '{}'",
                self.step
            )
        } else {
            format!(
                "{} changed the agents' settings in step '{}'",
                self.agent, self.step
            )
        };
        if let Some(lane) = &self.lane {
            cause.push_str(&format!(" of lane '{lane}'"));
        }
        for by in &self.also {
            cause.push_str(&format!(", and {} in step '{}'", by.agent, by.step));
            if let Some(lane) = &by.lane {
                cause.push_str(&format!(" of lane '{lane}'"));
            }
        }
        cause
    }

    /// Where the changed files are: [`Self::dir`], or else `working_dir`, the run's.
    pub fn dir_or<'p>(&'p self, working_dir: &'p std::path::Path) -> &'p std::path::Path {
        self.dir.as_deref().unwrap_or(working_dir)
    }
}

/// Where a run that stopped before a step goes on from: its checkout, its place in its workflow,
/// what its steps gave, and what it has used so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResume {
    /// The run's working directory: its worktree, or the project's checkout.
    pub working_dir: PathBuf,
    pub branch_name: String,
    pub is_isolated_worktree: bool,
    /// The PR merge base or the checkout's initial commit and working tree snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_snapshot: Option<String>,
    /// The number, from 0, its run view gives the next step that runs.
    pub next_step_index: usize,
    pub total_tokens: u64,
    /// What the run has cost, in millionths of a dollar.
    pub total_cost_micros: u64,
    pub cost_is_estimate: bool,
    pub estimated_cost_micros: u64,
    /// Some of the run's steps used tokens without reporting a cost, so `total_cost_micros`
    /// covers only the others. Records saved while Bruk had spending limits can also hold
    /// `went_past_budget`, which is ignored.
    #[serde(default)]
    pub cost_unreported: bool,
    /// How long the run had run, in milliseconds.
    pub elapsed_ms: u64,
    /// For a run held at its step rather than before it (timed out, found signed out, or with its
    /// checkout moved): how that step ended, so going on runs the step again (Retry Step). What
    /// it used already counts toward the run's tokens and cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_at_step: Option<RunStepStatus>,
    /// What an agent step changed in the agents' settings that nobody has kept or put back yet
    /// (BRUK-154): the run holds before its next agent step until someone does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_settings: Option<StepSettingsChange>,
    /// The answers given, while the run was held, at the approval gates it was held waiting at
    /// (BRUK-175), by gate id: each gate takes its own as it opens again once the run goes on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gate_answers: BTreeMap<String, GateAnswer>,
    /// The changes to the agents' settings that writing lanes' steps made in their copies of the
    /// run's files (BRUK-176) besides [`Self::pending_settings`], each with its lane and copy:
    /// each holds its lane before the lane's own next agent step once the run goes on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_settings: Vec<StepSettingsChange>,
    /// The copies of the run's files its writing lanes worked in that are still there (BRUK-176):
    /// those of lanes whose changes weren't kept (failed, stopped, or in a block that failed), and
    /// those of the lanes it goes on in. They stay until the run ends, and then go as the run's
    /// worktree would.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_copies: Vec<PathBuf>,
    /// The folders whose agents' settings the step it is held before would load (BRUK-924), as the
    /// runner found them: the run's working directory, then the copy of each writing lane the step
    /// is in, outermost first. A change waiting in one of them is settled before the step runs.
    /// Empty for a step that loads none and makes no lane's copy. `None` in a record an older Bruk
    /// saved, and for a run that isn't held before a step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_dirs: Option<Vec<PathBuf>>,
    /// For a run that failed at a step that can run again (BRUK-250): what that step is. Its one
    /// position is where the run was as the step started, and going on runs the step again
    /// (Retry Step); [`Self::held_at_step`] is `Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<RetryableStep>,
}

impl RunResume {
    /// All changes in recording order, including those in other lanes.
    pub fn waiting_settings(&self) -> impl Iterator<Item = &StepSettingsChange> {
        self.pending_settings.iter().chain(&self.other_settings)
    }

    /// Keep the first change in the original field for older saved runs.
    pub fn set_waiting_settings(&mut self, changes: impl IntoIterator<Item = StepSettingsChange>) {
        let mut changes = changes.into_iter();
        self.pending_settings = changes.next();
        self.other_settings = changes.collect();
    }

    /// Remove the change shown to the operator without dropping or reordering another.
    pub fn take_settings_change(&mut self, index: usize) -> Option<StepSettingsChange> {
        if index == 0 && self.pending_settings.is_some() {
            let reviewed = self.pending_settings.take();
            if !self.other_settings.is_empty() {
                self.pending_settings = Some(self.other_settings.remove(0));
            }
            return reviewed;
        }
        let offset = index - usize::from(self.pending_settings.is_some());
        (offset < self.other_settings.len()).then(|| self.other_settings.remove(offset))
    }

    /// Whether going on runs again the step the run failed at (Retry Step, BRUK-250), rather than
    /// going on from where it was held.
    pub fn retries_failed_step(&self) -> bool {
        self.failed_step.is_some()
    }
}

/// An answer given at an approval gate while its run was held there (BRUK-175), kept for the
/// gate to take as it opens again once the run goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum GateAnswer {
    Approve {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    RequestChanges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// One of the gate's own choices (BRUK-171), by its id.
    Choice {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// The copy of the run's files a writing lane of a parallel block works in (BRUK-176): a worktree
/// of the run's repository of its own, detached at the run's `HEAD` with an index of its own, in
/// the run's folder, holding what the directory the block works in held when the block started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCopy {
    /// The parallel block's path.
    pub block: NodePath,
    /// The lane's id.
    pub lane: String,
    /// Where the copy is.
    pub dir: PathBuf,
    /// A git tree of the directory the block works in, as it was when the block started: what the
    /// lane's changes are taken against, and merged onto.
    pub start: String,
    /// Checked out rather than cloned, on a disk that can't clone: it has the block's files and the
    /// ignored files, but not the ignored folders (build caches).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked_out: bool,
    /// The symbolic links pointed again in the copy, for a run in the project's checkout: relative
    /// links that leave the checkout, each with its path in the copy and the target it had, which
    /// the lane's changes keep.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<(String, String)>,
}

/// What a parallel block's join left to resolve (BRUK-176): its kept lanes' changes conflict in
/// some files, which hold conflict markers naming the lanes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflict {
    /// The block's name, as the workflow has it.
    pub block: String,
    /// The directory the lanes' changes went into: the run's working directory, or the copy of
    /// the lane the block is in.
    pub dir: PathBuf,
    /// The files that conflict, in the order git listed them, each with the lanes that changed it.
    pub files: Vec<ConflictFile>,
    /// The kept lanes, in lane order, each with a git tree of its files as it ended.
    pub lanes: Vec<ConflictLane>,
}

/// A file a parallel block's lanes changed in ways that conflict (BRUK-176).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictFile {
    /// From the top of the directory the block works in.
    pub path: String,
    /// The lanes that changed it, by id, in lane order.
    pub lanes: Vec<String>,
}

/// A kept lane of a block whose join conflicted (BRUK-176).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictLane {
    /// Its id.
    pub lane: String,
    /// A git tree of its files as it ended.
    pub tree: String,
}

impl MergeConflict {
    /// A line for each file, naming the lanes that changed it, as `src/app.ts (lint-lane,
    /// tests-lane)`.
    pub fn lines(&self) -> String {
        self.files
            .iter()
            .map(|file| format!("{} ({})", file.path, file.lanes.join(", ")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What `steps.<block>.conflicts.files` gives: the files' paths, one to a line.
    pub fn paths(&self) -> String {
        self.files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The lanes that changed a file that conflicts, in lane order: those Keep <lane>'s version
    /// is offered for.
    pub fn lanes_in_conflict(&self) -> Vec<&str> {
        self.lanes
            .iter()
            .map(|lane| lane.lane.as_str())
            .filter(|lane| {
                self.files
                    .iter()
                    .any(|file| file.lanes.iter().any(|of| of == lane))
            })
            .collect()
    }

    /// What holds the run for it: `"the lanes of parallel block 'Checks' changed src/app.ts (lint,
    /// test) in ways that conflict"`.
    pub fn cause(&self) -> String {
        let files: Vec<String> = self
            .files
            .iter()
            .map(|file| format!("{} ({})", file.path, file.lanes.join(", ")))
            .collect();
        let files = match files.as_slice() {
            [] => "files".to_owned(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        format!(
            "the lanes of parallel block '{}' changed {files} in ways that conflict",
            self.block
        )
    }
}

/// A step that Retry Step can run again once its run failed at it (BRUK-250): a shell command
/// or a Comment on issue step. It runs again in the run's checkout, as the same
/// step of the run view and with what the steps before it gave, and the run goes on from there.
/// Agent steps, gates, `fail` steps, module steps and the steps that change an issue's labels or
/// status aren't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryableStep {
    ShellCommand,
    /// Running it again posts its comment again, if the issue source took it before the step
    /// failed.
    CommentOnIssue,
}
