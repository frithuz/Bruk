//! A workflow's diagram (BRUK-168): its steps and blocks as the run view and the workflow editor
//! draw them, laid out from its graph. A block holds its steps in rows, stacked inside it: one for
//! a loop or a composite, and one for each case of a branch and each lane of a parallel block once
//! those come (BRUK-173, BRUK-175). A loop says how many attempts it has, when one passes, and
//! what happens once it runs out of them.
//!
//! A run keeps the diagram of its workflow as it was when it started, in its start event and in its
//! view, so its view draws the same diagram after Bruk restarts, whatever became of the workflow
//! since. [`WorkflowRunViewData::path_over_diagram`](crate::workflow_run::WorkflowRunViewData::path_over_diagram)
//! lays the run's steps over it.

use factory_types::LoopRepeatMode;
use serde::{Deserialize, Serialize};

use super::{EdgeKind, EdgeTarget, NodeId, RegionId, RegionKind, RunEnd, WorkflowGraph};
use crate::definitions::{LoopNodeDef, WorkflowNodeDef};
use crate::node_path::NodePath;
use crate::workflows_overview::module_step_actor;

/// A workflow's diagram: its steps and blocks in the order the workflow lists them, which is the
/// order a run goes through them, left to right in the run view and top to bottom in the editor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDiagram {
    pub items: Vec<DiagramItem>,
}

impl WorkflowDiagram {
    /// Whether it draws nothing, as the diagram of a run an older Bruk saved reads.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// One step or block of a diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagramItem {
    Step(DiagramStep),
    Block(DiagramBlock),
}

impl DiagramItem {
    /// Where it is in the workflow.
    pub fn path(&self) -> &NodePath {
        match self {
            Self::Step(step) => &step.path,
            Self::Block(block) => &block.path,
        }
    }

    /// Whether the step at `path` is this one, or in this block.
    pub fn holds(&self, path: &NodePath) -> bool {
        match self {
            Self::Step(step) => step.path == *path,
            Self::Block(block) => path.is_within(&block.path),
        }
    }
}

/// A step of a diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramStep {
    /// Where it is in the workflow, as the run's events about it say.
    pub path: NodePath,
    pub title: String,
    /// What kind of step it is, as [`StepKind`](factory_module_api::steps::StepKind) writes it;
    /// empty for a module step whose `uses:` names no step type.
    #[serde(default)]
    pub step_kind: String,
    /// Who or what runs it ([`step_actor_badge`]).
    #[serde(default)]
    pub actor_badge: String,
}

impl DiagramStep {
    fn new(path: &NodePath, step: &WorkflowNodeDef) -> Self {
        Self {
            path: path.clone(),
            title: step.name().to_owned(),
            step_kind: step
                .step_kind()
                .map(|kind| kind.to_string())
                .unwrap_or_default(),
            actor_badge: step_actor_badge(step),
        }
    }
}

/// A block of a diagram, with its steps inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramBlock {
    /// Its own path, which its steps' paths are under.
    pub path: NodePath,
    pub title: String,
    pub kind: BlockKind,
    /// Its steps, a row for each set of them, drawn stacked: a loop and a composite have one.
    pub rows: Vec<Vec<DiagramItem>>,
    /// What runs once it fails: for a loop, once it runs out of attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<DiagramHandler>,
}

/// What a block is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    /// A loop, which runs its steps again until an attempt passes, up to `max_attempts`.
    Loop {
        repeat: LoopRepeatMode,
        max_attempts: u32,
        /// When an attempt passes, as the diagram says it (`steps.test.exit_code = 0`); `None`
        /// for a loop that repeats a fixed number of times.
        passes_when: Option<String>,
    },
    /// A composite step's composite, by the name its step uses.
    Composite { uses: String },
}

/// The steps that run once a block fails, and how the run goes on from them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramHandler {
    /// In the order they run; none when the run only goes on.
    pub steps: Vec<DiagramItem>,
    pub then: HandlerThen,
}

/// How a run goes on once a block's failure handler is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandlerThen {
    /// The run fails: after a loop's fallback step.
    Fail,
    /// The run goes on after the block: after a loop's gate once someone approves it, or at once
    /// for a loop set to continue.
    Continue,
}

impl WorkflowGraph {
    /// Its diagram: its steps and blocks in the order its nodes are, each block with what's in it.
    /// A loop's check is the block itself, and what comes after the check in the loop (its
    /// fallback step, or its gate) is what it does once it runs out of attempts.
    pub fn diagram(&self) -> WorkflowDiagram {
        let layout = Layout { graph: self };
        WorkflowDiagram {
            items: layout.items(&layout.members(None)),
        }
    }
}

/// Who or what runs `step`, as the run view's step cards say: its agent, `Shell`, `You` for a
/// gate…
pub fn step_actor_badge(step: &WorkflowNodeDef) -> String {
    match step {
        WorkflowNodeDef::Composite(s) => format!("Composite · {}", s.uses),
        WorkflowNodeDef::AgentTask(s) => s.agent.clone().unwrap_or_else(|| "Agent".to_owned()),
        WorkflowNodeDef::ShellCommand(_) => "Shell".to_owned(),
        WorkflowNodeDef::ApprovalGate(_) => "You".to_owned(),
        WorkflowNodeDef::CommentOnIssue(_) | WorkflowNodeDef::SetIssueStatus(_) => {
            "Issue source".to_owned()
        }
        WorkflowNodeDef::OpenPullRequest(_) => "GitHub PR".to_owned(),
        WorkflowNodeDef::Condition(_) => "Condition".to_owned(),
        WorkflowNodeDef::ModuleStep(s) => module_step_actor(&s.uses),
        WorkflowNodeDef::Loop(_) => "Loop".to_owned(),
    }
}

/// When an attempt of `lp` passes, as its block says.
fn passes_when(lp: &LoopNodeDef) -> Option<String> {
    match lp.repeat {
        LoopRepeatMode::FixedCount => None,
        _ if lp.exit_conditions.is_empty() => Some("its last step succeeds".to_owned()),
        _ => Some(
            lp.exit_conditions
                .iter()
                .map(|condition| {
                    format!(
                        "steps.{}.{} {} {}",
                        condition.step,
                        condition.field.value(),
                        condition.operator.symbol(),
                        condition.expected
                    )
                })
                .collect::<Vec<_>>()
                .join(" && "),
        ),
    }
}

/// What's directly in a block of the graph (or in the workflow itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Member {
    Node(NodeId),
    Region(RegionId),
}

struct Layout<'g> {
    graph: &'g WorkflowGraph,
}

impl Layout<'_> {
    /// What's directly in `region` (the workflow itself for `None`), in the order of its nodes:
    /// its own nodes, and each block in it where its first node is. A block's nodes come one after
    /// another, as the compiler adds them.
    fn members(&self, region: Option<RegionId>) -> Vec<Member> {
        let mut members: Vec<Member> = Vec::new();
        for (index, node) in self.graph.nodes().iter().enumerate() {
            if let Some(member) = self.member_of(region, NodeId(index), node.region)
                && members.last() != Some(&member)
            {
                members.push(member);
            }
        }
        members
    }

    /// What of `region` the node `id`, directly in `at`, is: itself, or the block of `region`
    /// it's in; `None` when it isn't in `region`.
    fn member_of(
        &self,
        region: Option<RegionId>,
        id: NodeId,
        mut at: Option<RegionId>,
    ) -> Option<Member> {
        if at == region {
            return Some(Member::Node(id));
        }
        while let Some(inner) = at {
            let parent = self.graph.region(inner).parent;
            if parent == region {
                return Some(Member::Region(inner));
            }
            at = parent;
        }
        None
    }

    /// `members` as the diagram draws them: each step, and each block with what's in it. A loop's
    /// check is drawn as its block.
    fn items(&self, members: &[Member]) -> Vec<DiagramItem> {
        members
            .iter()
            .filter_map(|member| match *member {
                Member::Node(id) => {
                    let node = self.graph.node(id);
                    node.step()
                        .map(|step| DiagramItem::Step(DiagramStep::new(&node.path, step)))
                }
                Member::Region(region) => Some(DiagramItem::Block(self.block(region))),
            })
            .collect()
    }

    fn block(&self, id: RegionId) -> DiagramBlock {
        let region = self.graph.region(id);
        let members = self.members(Some(id));
        match &region.kind {
            RegionKind::Loop { def, check } => {
                let at = members
                    .iter()
                    .position(|member| *member == Member::Node(*check))
                    .unwrap_or(members.len());
                let handler = members.get(at + 1..).unwrap_or_default();
                DiagramBlock {
                    path: region.path.clone(),
                    title: def.name.clone(),
                    kind: BlockKind::Loop {
                        repeat: def.repeat,
                        max_attempts: def.max_attempts.max(1),
                        passes_when: passes_when(def),
                    },
                    rows: vec![self.items(&members[..at])],
                    on_failure: self.out_of_attempts(id, *check, handler),
                }
            }
            RegionKind::Composite { step, .. } => DiagramBlock {
                path: region.path.clone(),
                title: step.name.clone(),
                kind: BlockKind::Composite {
                    uses: step.uses.clone(),
                },
                rows: vec![self.items(&members)],
                on_failure: None,
            },
        }
    }

    /// What the loop of `region`, which judges its attempts at `check`, does once it runs out of
    /// them: run `handler`, what comes after its check in it (its fallback step, after which the
    /// run fails, or its gate, after which it goes on), or go on after it at once. `None` when
    /// the run fails at once, or the loop never runs out.
    fn out_of_attempts(
        &self,
        region: RegionId,
        check: NodeId,
        handler: &[Member],
    ) -> Option<DiagramHandler> {
        if handler.is_empty() {
            return self
                .graph
                .edges_from(check)
                .any(|edge| edge.kind == EdgeKind::Failure)
                .then_some(DiagramHandler {
                    steps: Vec::new(),
                    then: HandlerThen::Continue,
                });
        }
        let fails = (check.0 + 1..self.graph.nodes().len())
            .map(NodeId)
            .filter(|&node| self.graph.is_in(node, region))
            .any(|node| {
                self.graph
                    .edges_from(node)
                    .any(|edge| edge.to == EdgeTarget::End(RunEnd::Failed))
            });
        Some(DiagramHandler {
            steps: self.items(handler),
            then: if fails {
                HandlerThen::Fail
            } else {
                HandlerThen::Continue
            },
        })
    }
}
