//! What a workflow run needs from its agents to go on, and where it stopped when one of them can't
//! be reached (BRUK-105).
//!
//! A run stops before its next step, rather than failing at the step, as soon as a step it could
//! still reach uses an agent or model that can't be reached: every step ahead counts, those behind
//! conditions and in loops included, since nothing tells beforehand which of them won't run.
//! [`agent_steps`] lists them, with the agent and model each runs with. A run held that way keeps
//! a [`HeldRunRecord`]: the workflow it ran, the steps still ahead, and, once it had started, the
//! [`RunResume`] it goes on from.
//!
//! A run whose agent step went quiet for the project's step timeout (BRUK-116) is held the same
//! way, at that step rather than before it: its record says how long the step was quiet, and
//! going on runs the step again (Retry Step). So is one whose agent step found its agent signed
//! out (BRUK-117), which its record says, and which goes on once the agent is signed in again.
//!
//! An agent step that can write and changes the agents' settings, hooks or rules (BRUK-154) leaves
//! the run a [`StepSettingsChange`] to settle: the run holds before its next agent step until
//! someone keeps the change or puts those files back. It's carried in [`RunResume`] while
//! nobody has, so a run held for another reason meanwhile holds for it too once it goes on.

use std::collections::BTreeMap;
use std::path::PathBuf;

use factory_types::{AgentProviderId, AgentSettingsChange, LoopExhaustedAction};
use serde::{Deserialize, Serialize};

use crate::definitions::{
    AgentTaskStepDef, BrukCatalog, LoopNodeDef, WorkflowDef, WorkflowNodeDef,
};
use crate::node_path::NodePath;
use crate::step_context::{TemplateContext, step_provider_and_model};
use crate::workflow_run::RunStepStatus;

/// The agent and model an agent step runs with, as the step, its agent definition and the
/// project's settings resolve them. `None` for the model leaves it to the agent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StepAgent {
    pub provider: AgentProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// An agent step a run could still reach, with the agent and model it runs with.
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

/// The agent steps `nodes` could run, in the order they come ([`visit_agent_steps`]).
pub fn agent_steps(
    nodes: &[WorkflowNodeDef],
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    let mut out = Vec::new();
    visit_agent_steps(nodes, defaults.catalog, &mut |step| {
        out.extend(defaults.agent_step(step));
    });
    out
}

/// Calls `visit` with each agent step `nodes` could run, in the order they come: the steps of the
/// composites they use, as `catalog` has them, and of their loops, with the fallback step of a
/// loop that goes to it once it runs out of attempts. A composite that uses itself isn't looked
/// into again.
pub fn visit_agent_steps(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    visit_nodes(nodes, catalog, &mut Vec::new(), visit);
}

fn visit_nodes(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    for node in nodes {
        visit_node(node, catalog, composite_stack, visit);
    }
}

fn visit_node(
    node: &WorkflowNodeDef,
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    match node {
        WorkflowNodeDef::AgentTask(step) => visit(step),
        WorkflowNodeDef::Loop(lp) => {
            visit_nodes(&lp.steps, catalog, composite_stack, visit);
            if let Some(fallback) = loop_fallback(lp) {
                visit_node(fallback, catalog, composite_stack, visit);
            }
        }
        WorkflowNodeDef::Composite(step) => {
            let Some(comp) = catalog.resolve_composite(&step.uses) else {
                return;
            };
            let id = comp.canonical_id();
            if composite_stack.contains(&id) {
                return;
            }
            composite_stack.push(id);
            visit_nodes(&comp.nodes, catalog, composite_stack, visit);
            composite_stack.pop();
        }
        WorkflowNodeDef::ShellCommand(_)
        | WorkflowNodeDef::ApprovalGate(_)
        | WorkflowNodeDef::CommentOnIssue(_)
        | WorkflowNodeDef::SetIssueStatus(_)
        | WorkflowNodeDef::OpenPullRequest(_)
        | WorkflowNodeDef::Condition(_)
        | WorkflowNodeDef::ModuleStep(_) => {}
    }
}

/// The step a loop goes to once it runs out of attempts, if it goes to one.
pub fn loop_fallback(lp: &LoopNodeDef) -> Option<&WorkflowNodeDef> {
    match lp.on_exhausted {
        LoopExhaustedAction::GoToFallbackStep => lp.fallback.as_deref(),
        LoopExhaustedAction::FailRun
        | LoopExhaustedAction::AskApproval
        | LoopExhaustedAction::ContinueNext => None,
    }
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
    pub issue_number: Option<u32>,
    /// The inputs the run was started with, as its steps read them. Empty for a run held
    /// before Bruk kept them, which goes on with the inputs runs were given then, made from its
    /// task and issue.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// The workflow as the run started it, which it goes on with.
    pub workflow: WorkflowDef,
    /// The step the run stopped before.
    pub before_step: HeldStep,
    /// The agent steps the run could still reach when it stopped, which have to be reachable
    /// for it to go on.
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
}

impl StepSettingsChange {
    /// What holds the run for it: `"Claude changed the agents' settings in step 'Implement'"`.
    pub fn cause(&self) -> String {
        format!(
            "{} changed the agents' settings in step '{}'",
            self.agent, self.step
        )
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
    /// What the run's diff is taken against: the commit and working tree snapshot its working
    /// directory had when it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_snapshot: Option<String>,
    /// Its place in its workflow, outermost first.
    pub frames: Vec<ResumeFrame>,
    /// What the run's own steps render with: its inputs and its steps' outputs.
    pub template: TemplateContext,
    /// The number, from 0, its run view gives the next step that runs.
    pub next_step_index: usize,
    /// Where that step is in the workflow (BRUK-164); empty in a record an older Bruk saved.
    #[serde(default, skip_serializing_if = "NodePath::is_empty")]
    pub next_step_path: NodePath,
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
}

/// One level of where a run stopped in its workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeFrame {
    /// In a list of steps (the workflow's or a composite's), before or inside its step `next`
    /// (from 0).
    Steps { next: usize },
    /// Inside a composite step, whose steps render with `template`.
    Composite { template: TemplateContext },
    /// Inside a loop, in its attempt `attempt` (from 1), before or inside its step `next` (from
    /// 0), with what the attempt's earlier steps gave.
    Loop {
        attempt: u32,
        next: usize,
        outputs: BTreeMap<String, String>,
        last: LoopStepCapture,
    },
    /// Inside a loop that ran out of attempts, before or inside its fallback step.
    LoopFallback,
}

/// What the last step a loop ran gave, which decides whether the loop is done.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopStepCapture {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub output: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_with(
        yaml_workflow: &str,
        composites: &[(&str, &str)],
    ) -> (BrukCatalog, WorkflowDef) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let bruk = root.join(crate::definitions::BRUK_CONFIG_DIR);
        let wf_dir = bruk.join(crate::definitions::BRUK_WORKFLOWS_SUBDIR);
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(wf_dir.join("wf.yaml"), yaml_workflow).unwrap();
        let comp_dir = bruk.join(crate::definitions::BRUK_COMPOSITES_SUBDIR);
        std::fs::create_dir_all(&comp_dir).unwrap();
        for (name, yaml) in composites {
            std::fs::write(comp_dir.join(format!("{name}.yaml")), yaml).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(root);
        let workflow = catalog
            .resolve_workflow("wf")
            .cloned()
            .unwrap_or_else(|| panic!("workflow loads: {:?}", catalog.load_diagnostics));
        (catalog, workflow)
    }

    #[test]
    fn every_agent_step_a_run_could_reach_counts_loops_fallbacks_and_composites_included() {
        let (catalog, workflow) = catalog_with(
            "id: wf
name: Wf
nodes:
  - kind: shell_command
    id: build
    name: Build
    command: make
  - kind: agent_task
    id: plan
    name: Plan
    provider: codex
    model: gpt-5
  - kind: loop
    id: fix
    name: Fix
    on_exhausted: go_to_fallback_step
    fallback:
      kind: agent_task
      id: rescue
      name: Rescue
    steps:
      - kind: agent_task
        id: patch
        name: Patch
  - kind: composite
    id: review
    name: Review
    uses: review-pair
",
            &[(
                "review-pair",
                "id: review-pair
name: Review pair
nodes:
  - kind: agent_task
    id: look
    name: Look
    model: claude-opus
  - kind: composite
    id: again
    name: Again
    uses: review-pair
",
            )],
        );
        let claude = AgentProviderId::from_static("claude");
        let defaults = StepAgentDefaults {
            catalog: &catalog,
            default_provider: &claude,
            model_override: Some("claude-default"),
        };
        let steps = agent_steps(&workflow.nodes, defaults);
        let seen: Vec<(&str, &str, Option<&str>)> = steps
            .iter()
            .map(|step| {
                (
                    step.step_id.as_str(),
                    step.agent.provider.as_str(),
                    step.agent.model.as_deref(),
                )
            })
            .collect();
        // The composite that uses itself is looked into once.
        assert_eq!(
            seen,
            [
                ("plan", "codex", Some("gpt-5")),
                ("patch", "claude", Some("claude-default")),
                ("rescue", "claude", Some("claude-default")),
                ("look", "claude", Some("claude-opus")),
            ]
        );
    }

    #[test]
    fn a_held_run_record_reads_back_as_it_was_saved() {
        let (_, workflow) = catalog_with(
            "id: wf\nname: Wf\nnodes:\n  - kind: agent_task\n    id: plan\n    name: Plan\n",
            &[],
        );
        let mut template = TemplateContext::default();
        template
            .inputs
            .insert("prompt".to_owned(), "Fix it".to_owned());
        template
            .step_outputs
            .insert("build.output".to_owned(), "ok".to_owned());
        let record = HeldRunRecord {
            task: "Fix it".to_owned(),
            issue_number: Some(7),
            inputs: BTreeMap::from([("issue.number".to_owned(), "7".to_owned())]),
            workflow,
            before_step: HeldStep {
                index: 1,
                title: "Plan".to_owned(),
                path: "fix/plan".parse().unwrap(),
            },
            ahead: vec![AgentStepRef {
                step_id: "plan".to_owned(),
                title: "Plan".to_owned(),
                agent: StepAgent {
                    provider: AgentProviderId::from_static("claude"),
                    model: None,
                },
            }],
            resume: Some(RunResume {
                working_dir: PathBuf::from("/tmp/run/worktree"),
                branch_name: "bruk/run-1".to_owned(),
                is_isolated_worktree: true,
                diff_base_commit: Some("abc".to_owned()),
                diff_base_snapshot: None,
                frames: vec![
                    ResumeFrame::Steps { next: 2 },
                    ResumeFrame::Loop {
                        attempt: 2,
                        next: 1,
                        outputs: BTreeMap::from([("patch.status".to_owned(), "ok".to_owned())]),
                        last: LoopStepCapture::default(),
                    },
                ],
                template,
                next_step_index: 3,
                next_step_path: "fix/plan".parse().unwrap(),
                total_tokens: 120,
                total_cost_micros: 5_000,
                cost_is_estimate: true,
                estimated_cost_micros: 5_000,
                cost_unreported: true,
                elapsed_ms: 900,
                held_at_step: Some(RunStepStatus::TimedOut),
                pending_settings: Some(StepSettingsChange {
                    step: "Implement".to_owned(),
                    agent: "Claude".to_owned(),
                    change: AgentSettingsChange {
                        files: vec![factory_types::ChangedSettingsFile {
                            path: ".claude/settings.json".to_owned(),
                            before: Some(factory_types::SettingsFileContent::Text {
                                text: "{}\n".to_owned(),
                                executable: false,
                            }),
                            diff: factory_types::DiffFileChange::default(),
                        }],
                    },
                }),
            }),
            quiet_secs: Some(1_800),
            quiet_subagents: vec!["Reviewer (reviewer-1)".to_owned()],
            signed_out: true,
            moved: Some("checked out `fix` in place of `main`".to_owned()),
            settings_changed: true,
        };
        let saved = serde_json::to_string(&record).unwrap();
        let read: HeldRunRecord = serde_json::from_str(&saved).unwrap();
        // A record saved before BRUK-117 reads as one whose agent wasn't found signed out.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("signed_out");
        assert!(
            !serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .signed_out
        );
        // And one saved before BRUK-131 as one whose step didn't move its checkout.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("moved");
        assert_eq!(
            serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .moved,
            None
        );
        // And one saved before BRUK-154 as one held for something else, with no change pending.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("settings_changed");
        older["resume"]
            .as_object_mut()
            .unwrap()
            .remove("pending_settings");
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert!(!older.settings_changed);
        assert_eq!(older.pending_settings(), None);
        // And one saved before BRUK-164 as one whose held step's place in the workflow isn't
        // known.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(older["before_step"]["path"], "fix/plan");
        older["before_step"].as_object_mut().unwrap().remove("path");
        older["resume"]
            .as_object_mut()
            .unwrap()
            .remove("next_step_path");
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert!(older.before_step.path.is_empty());
        assert!(older.resume.unwrap().next_step_path.is_empty());
        // And one saved before BRUK-128 reads without it, so Retry Step runs its step as it did.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older["resume"]
            .as_object_mut()
            .unwrap()
            .remove("held_at_step");
        assert_eq!(
            serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .resume
                .unwrap()
                .held_at_step,
            None
        );
        // And one saved while Bruk had spending limits, with whether the run went past its
        // budget, which is ignored, and from before costs that went unreported were kept.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let resume = older["resume"].as_object_mut().unwrap();
        resume.remove("cost_unreported");
        resume.insert("went_past_budget".to_owned(), serde_json::json!(true));
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        let resume = older.resume.unwrap();
        assert!(!resume.cost_unreported);
        assert_eq!(resume.total_cost_micros, 5_000);
        // Where the workflow's file is isn't saved with it.
        let mut expected = record;
        expected.workflow.origin = read.workflow.origin.clone();
        assert_eq!(read, expected);
    }
}
