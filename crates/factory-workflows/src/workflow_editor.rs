//! Visual Workflow Editor domain model, step palette catalog, loop configuration,
//! validation logic, and mocked fixtures matching `13 WorkflowEditor.png`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use factory_module_api::{settings::SettingsSchema, steps::StepTypeDescriptor};
use factory_types::{AgentProviderId, ProviderLabel};

use crate::{
    definitions::{
        AgentDef, AgentModels, AgentTaskStepDef, ApprovalGateStepDef, BranchCaseDef, BranchNodeDef,
        BrukCatalog, CaseWhen, CatalogError, CommentOnIssueStepDef, CompositeDef, CompositeStepDef,
        ConditionDef, DefinitionOrigin, DiagnosticSeverity, ELSE_CASE, FailStepDef, GateChoices,
        JoinMode, LaneDef, LaneFailure, LoopNodeDef, ModuleStepDef, OpenPullRequestStepDef,
        ParallelNodeDef, ResolvedAgent, SetIssueStatusStepDef, ShellCommandStepDef,
        SubagentProblem, TRIGGERS_DO_NOTHING, WorkflowDef, WorkflowInputSpec, WorkflowNodeDef,
        invalid_branch_cases, invalid_module_steps, invalid_parallel_blocks, invalid_step_ids,
    },
    graph::{BlockKind, DiagramHandler, DiagramItem, GraphProblem, WorkflowDiagram, WorkflowGraph},
    shell_safety::{ShellStepProblem, workflow_shell_step_problems},
    workflows_overview::{
        WorkflowCasePreview, WorkflowOverviewEntry, WorkflowStepGroup, WorkflowStepPreview,
        module_step_actor, shell_step_actor,
    },
};

/// Category grouping shown in the left-hand step palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteCategory {
    Agents,
    Control,
    Composites,
    Issues,
    /// Was `from_extensions` before Extensions were renamed to Modules.
    #[serde(alias = "from_extensions")]
    FromModules,
}

impl PaletteCategory {
    pub const ALL: &'static [Self] = &[
        Self::Agents,
        Self::Control,
        Self::Composites,
        Self::Issues,
        Self::FromModules,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Control => "Control",
            Self::Composites => "Composites",
            Self::Issues => "Issues",
            Self::FromModules => "From modules",
        }
    }
}

/// Step type entries available in the Workflow Editor palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepTypeKind {
    ClaudeTask,
    CodexTask,
    AntigravityTask,
    Loop,
    /// A branch (BRUK-173), which runs the steps of the first of its cases that holds. Added from
    /// the palette, it's a branch block; a branch inside a block shows as a step of this kind.
    Branch,
    /// A parallel block (BRUK-175), which runs its lanes of steps at once. Added from the palette,
    /// it's a parallel block; one inside a block shows as a step of this kind.
    Parallel,
    /// A `fail` step (BRUK-170), which fails on purpose with its message.
    Fail,
    ApprovalGate,
    ShellCommand,
    CompositeFixUntilTestsPass,
    CompositeReviewAndOpenPr,
    CommentOnIssue,
    SetIssueStatus,
    /// A step of a type a module contributes (`step.type`); [`EditorStep::module_step`] says
    /// which. The palette offers each type a module that is on contributes, rather than this
    /// kind on its own. Reads the made-up "Post update" step the palette used to offer, too.
    #[serde(alias = "extension_post_update", alias = "module_post_update")]
    ModuleStep,
}

impl StepTypeKind {
    pub const ALL: &'static [Self] = &[
        Self::ClaudeTask,
        Self::CodexTask,
        Self::AntigravityTask,
        Self::Loop,
        Self::Branch,
        Self::Parallel,
        Self::Fail,
        Self::ApprovalGate,
        Self::ShellCommand,
        Self::CompositeFixUntilTestsPass,
        Self::CompositeReviewAndOpenPr,
        Self::CommentOnIssue,
        Self::SetIssueStatus,
    ];

    pub fn category(self) -> PaletteCategory {
        match self {
            Self::ClaudeTask | Self::CodexTask | Self::AntigravityTask => PaletteCategory::Agents,
            Self::Loop
            | Self::Branch
            | Self::Parallel
            | Self::Fail
            | Self::ApprovalGate
            | Self::ShellCommand => PaletteCategory::Control,
            Self::CompositeFixUntilTestsPass | Self::CompositeReviewAndOpenPr => {
                PaletteCategory::Composites
            }
            Self::CommentOnIssue | Self::SetIssueStatus => PaletteCategory::Issues,
            Self::ModuleStep => PaletteCategory::FromModules,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ClaudeTask => "Claude task",
            Self::CodexTask => "Codex task",
            Self::AntigravityTask => "Antigravity task",
            Self::Loop => "Loop",
            Self::Branch => "Branch",
            Self::Parallel => "Parallel",
            Self::Fail => "Fail",
            Self::ApprovalGate => "Approval gate",
            Self::ShellCommand => "Shell command",
            Self::CompositeFixUntilTestsPass => "Fix until tests pass",
            Self::CompositeReviewAndOpenPr => "Review and open PR",
            Self::CommentOnIssue => "Comment on issue",
            Self::SetIssueStatus => "Set issue status",
            Self::ModuleStep => "Module step",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::ClaudeTask => "Claude in the project",
            Self::CodexTask => "Codex in the project",
            Self::AntigravityTask => "Antigravity in the project",
            Self::Loop => "Repeat steps until a check passes",
            Self::Branch => "Run one set of steps or another",
            Self::Parallel => "Run lanes of steps at once",
            Self::Fail => "Fails with a message",
            Self::ApprovalGate => "Waits for a person",
            Self::ShellCommand => "Allow-listed commands only",
            Self::CompositeFixUntilTestsPass => "Repository · plan → diff, tests",
            Self::CompositeReviewAndOpenPr => "Repository · diff → pr_url",
            Self::CommentOnIssue => "Uses the project's issue source",
            Self::SetIssueStatus => "Label or column",
            Self::ModuleStep => "From a module",
        }
    }

    /// Short monogram displayed inside the palette badge, or `None` when rendered as an icon.
    pub fn badge_monogram(self) -> Option<&'static str> {
        match self {
            Self::ClaudeTask => Some("Cl"),
            Self::CodexTask => Some("Cx"),
            Self::AntigravityTask => Some("Ag"),
            Self::Loop => None,
            Self::Branch => Some("Br"),
            Self::Parallel => Some("Pa"),
            Self::Fail => Some("Fl"),
            Self::ApprovalGate => Some("Ap"),
            Self::ShellCommand => Some("Sh"),
            Self::CompositeFixUntilTestsPass | Self::CompositeReviewAndOpenPr => None,
            Self::CommentOnIssue => Some("Co"),
            Self::SetIssueStatus => Some("St"),
            Self::ModuleStep => Some("Md"),
        }
    }

    pub fn is_composite(self) -> bool {
        matches!(
            self,
            Self::CompositeFixUntilTestsPass | Self::CompositeReviewAndOpenPr
        )
    }

    pub fn default_actor_badge(self) -> &'static str {
        match self {
            Self::ClaudeTask => "Claude",
            Self::CodexTask => "Codex",
            Self::AntigravityTask => "Antigravity",
            Self::Loop => "Loop",
            Self::Branch => "Branch",
            Self::Parallel => "Parallel",
            Self::Fail => "Fail",
            Self::ApprovalGate => "You",
            Self::ShellCommand => "Shell · npm test",
            Self::CompositeFixUntilTestsPass => "Composite",
            Self::CompositeReviewAndOpenPr => "Composite",
            Self::CommentOnIssue => "Issue source",
            Self::SetIssueStatus => "Issue source",
            Self::ModuleStep => "Module",
        }
    }

    pub fn test_id(self) -> &'static str {
        match self {
            Self::ClaudeTask => "wfe-palette-claude-task",
            Self::CodexTask => "wfe-palette-codex-task",
            Self::AntigravityTask => "wfe-palette-antigravity-task",
            Self::Loop => "wfe-palette-loop",
            Self::Branch => "wfe-palette-branch",
            Self::Parallel => "wfe-palette-parallel",
            Self::Fail => "wfe-palette-fail",
            Self::ApprovalGate => "wfe-palette-approval-gate",
            Self::ShellCommand => "wfe-palette-shell-command",
            Self::CompositeFixUntilTestsPass => "wfe-palette-comp-fix-tests",
            Self::CompositeReviewAndOpenPr => "wfe-palette-comp-review-pr",
            Self::CommentOnIssue => "wfe-palette-comment-issue",
            Self::SetIssueStatus => "wfe-palette-set-issue-status",
            Self::ModuleStep => "wfe-palette-module-step",
        }
    }

    pub fn matches_query(self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        self.title().to_ascii_lowercase().contains(&q)
            || self.subtitle().to_ascii_lowercase().contains(&q)
            || self.category().label().to_ascii_lowercase().contains(&q)
    }
}

pub use factory_types::{ExitField, ExitOperator, LoopRepeatMode, LoopWaitBetween};

/// One structured exit condition evaluated after each loop attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopExitCondition {
    pub id: String,
    pub step_id: String,
    pub field: ExitField,
    pub operator: ExitOperator,
    pub expected: String,
}

/// Individual step node on the visual canvas (either top-level or inside a loop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorStep {
    pub id: String,
    pub name: String,
    pub kind: StepTypeKind,
    pub actor_badge: String,
    pub subtitle: Option<String>,
    pub detail: String,
    /// Optional agent reference (`planner`, `builtin/implementer`, `acme/reviewer`) for agent tasks.
    #[serde(default)]
    pub agent_ref: Option<String>,
    /// Optional composite reference (`fix-until-tests-pass`, `acme/deploy`) for composite steps.
    #[serde(default)]
    pub composite_ref: Option<String>,
    /// Extra step-level skills injected alongside the agent's own skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// MCP servers the step needs (`mcp:`), kept so saving from the editor doesn't drop them.
    #[serde(default)]
    pub mcp: Vec<String>,
    /// For a module step (`StepTypeKind::ModuleStep`): its step type and inputs.
    #[serde(default)]
    pub module_step: Option<EditorModuleStep>,
    /// For a shell command: it says it doesn't change the run's files (`writes: false`), so it
    /// can run in a parallel block's lane (BRUK-175).
    #[serde(default)]
    pub read_only: bool,
}

impl EditorStep {
    /// Whether it is a loop, a branch or a parallel block inside a block, which the editor shows
    /// as a step.
    fn is_block(&self) -> bool {
        matches!(
            self.kind,
            StepTypeKind::Loop | StepTypeKind::Branch | StepTypeKind::Parallel
        )
    }

    /// What kind of step it is, as the workflow it saves to names it
    /// ([`WorkflowNodeDef::step_kind`]); `None` for a module step whose `uses:` names no step type.
    pub fn step_kind(&self) -> Option<factory_module_api::steps::StepKind> {
        match self.kind {
            // Saved as a placeholder command; it is a loop all the same.
            StepTypeKind::Loop => Some(factory_module_api::steps::StepKind::Loop),
            StepTypeKind::Branch => Some(factory_module_api::steps::StepKind::Branch),
            StepTypeKind::Parallel => Some(factory_module_api::steps::StepKind::Parallel),
            _ => editor_step_to_workflow_node(self).step_kind(),
        }
    }
}

/// What a module step runs (`step.type`), and the values of its inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorModuleStep {
    /// The step type, as `<module id>/<step type id>`.
    pub uses: String,
    /// The step's `with:`: its inputs' values, as set in the step inspector.
    #[serde(default)]
    pub with: BTreeMap<String, Value>,
}

/// A step type a module that is on contributes (`step.type`), as the editor offers it in the
/// palette, draws its inspector form, and checks the steps that use it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleStepType {
    /// What a step's `uses:` names it by: `<module id>/<step type id>`.
    pub uses: String,
    /// The module it comes from, for its badge.
    pub module_name: String,
    pub descriptor: StepTypeDescriptor,
    /// The step inspector's form.
    pub schema: SettingsSchema,
}

impl ModuleStepType {
    /// The palette card's test id: `wfe-palette-module-step-<uses>`, with anything that isn't a
    /// letter or a digit as `-` (`wfe-palette-module-step-acme-chat-post`).
    pub fn palette_test_id(&self) -> String {
        let slug: String = self
            .uses
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("wfe-palette-module-step-{slug}")
    }

    /// What the palette card says under the title: the module's badge, then the type's subtitle.
    pub fn palette_subtitle(&self) -> String {
        let badge = format!("Module · {}", self.module_name);
        if self.descriptor.subtitle.trim().is_empty() {
            badge
        } else {
            format!("{badge} · {}", self.descriptor.subtitle)
        }
    }

    /// Whether the palette's filter `query` matches the type.
    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        q.is_empty()
            || [
                self.descriptor.title.as_str(),
                self.descriptor.subtitle.as_str(),
                self.module_name.as_str(),
                self.uses.as_str(),
                PaletteCategory::FromModules.label(),
            ]
            .iter()
            .any(|text| text.to_ascii_lowercase().contains(&q))
    }

    /// Problems with a step's `with:` for this type, as running it would find them, except that a
    /// value with a `{{ }}` expression is only known once the run renders it, so only whether it
    /// is there is checked.
    pub fn input_problems(&self, with: &BTreeMap<String, Value>) -> Vec<String> {
        let templated = |id: &str| {
            with.get(id)
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("{{"))
        };
        match self.descriptor.prepare_inputs(&self.schema, with) {
            Ok(_) => Vec::new(),
            Err(problems) => problems
                .into_iter()
                .filter(|problem| {
                    !templated(&problem.field) || self.descriptor.input(&problem.field).is_none()
                })
                .map(|problem| problem.to_string())
                .collect(),
        }
    }
}

/// Visual loop container wrapping one or more child steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorLoopBlock {
    pub id: String,
    pub name: String,
    pub repeat_mode: LoopRepeatMode,
    pub exit_conditions: Vec<LoopExitCondition>,
    /// Its `stop_conditions:` (BRUK-226): once an attempt fails, these end the loop at once as
    /// failed. None never stops it.
    #[serde(default)]
    pub stop_conditions: Vec<LoopExitCondition>,
    /// Whether one stop condition holding is enough (`{ any: [ … ] }`), rather than all.
    #[serde(default)]
    pub stop_any: bool,
    pub max_attempts: u32,
    pub wait_between: LoopWaitBetween,
    pub pass_previous_outputs: bool,
    pub discard_file_changes: bool,
    pub steps: Vec<EditorStep>,
}

impl EditorLoopBlock {
    pub fn header_badge_label(&self) -> String {
        match self.repeat_mode {
            LoopRepeatMode::UntilCheckPasses => {
                format!("Repeat until · max {}", self.max_attempts)
            }
            LoopRepeatMode::ForEachItem => format!("For each · max {}", self.max_attempts),
            LoopRepeatMode::FixedCount => format!("Repeat · {} times", self.max_attempts),
        }
    }

    pub fn exit_expression(&self) -> String {
        if self.exit_conditions.is_empty() {
            return "no exit condition configured".to_owned();
        }
        self.conditions_text(&self.exit_conditions, " && ")
    }

    /// When a failed attempt stops it at once (BRUK-226), as its card says it: its stop
    /// conditions joined with `&&`, or with `||` when one is enough; `None` with none.
    pub fn stop_expression(&self) -> Option<String> {
        if self.stop_conditions.is_empty() {
            return None;
        }
        let joiner = if self.stop_any { " || " } else { " && " };
        Some(self.conditions_text(&self.stop_conditions, joiner))
    }

    /// The stop conditions as the workflow it saves to writes them.
    fn stop_when(&self) -> CaseWhen {
        let conditions = self.stop_conditions.iter().map(condition_def).collect();
        if self.stop_any {
            CaseWhen::Any(conditions)
        } else {
            CaseWhen::All(conditions)
        }
    }

    fn conditions_text(&self, conditions: &[LoopExitCondition], joiner: &str) -> String {
        conditions
            .iter()
            .map(|cond| {
                let step_slug = self
                    .steps
                    .iter()
                    .find(|s| s.id == cond.step_id)
                    .map(|s| slugify_identifier(&s.name))
                    .unwrap_or_else(|| "step".to_owned());
                format!(
                    "steps.{step_slug}.{} {} {}",
                    cond.field.value(),
                    cond.operator.symbol(),
                    cond.expected
                )
            })
            .collect::<Vec<_>>()
            .join(joiner)
    }

    /// Its exit and stop conditions, to change.
    fn conditions_mut(&mut self) -> impl Iterator<Item = &mut LoopExitCondition> {
        self.exit_conditions
            .iter_mut()
            .chain(self.stop_conditions.iter_mut())
    }
}

/// One of a branch block's cases (BRUK-173): when the branch takes it, and the steps it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorBranchCase {
    /// What `{{ steps.<branch>.case }}` gives once the branch takes it; empty for `case-<n>`.
    #[serde(default)]
    pub id: String,
    /// Whether one of its conditions holding is enough (`{ any: [ … ] }`), rather than all.
    #[serde(default)]
    pub any: bool,
    /// Its conditions, each with an id of its own among the branch's.
    #[serde(default)]
    pub conditions: Vec<LoopExitCondition>,
    #[serde(default)]
    pub steps: Vec<EditorStep>,
}

/// Visual branch block (BRUK-173): its cases side by side, then its `else:`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorBranchBlock {
    pub id: String,
    pub name: String,
    pub cases: Vec<EditorBranchCase>,
    /// The steps it runs when none of its cases holds; `None` without an `else:`.
    #[serde(default)]
    pub else_steps: Option<Vec<EditorStep>>,
}

impl EditorBranchBlock {
    /// What `{{ steps.<branch>.case }}` gives once it takes its case of place `index` (from 0):
    /// the case's id, or `case-<n>` for one without.
    pub fn case_label(&self, index: usize) -> String {
        match self.cases.get(index).map(|case| case.id.trim()) {
            Some(id) if !id.is_empty() => id.to_owned(),
            _ => format!("case-{}", index + 1),
        }
    }

    /// When it takes its case of place `index`, as its card says it
    /// (`steps.review.choice = approve`): its conditions joined with `&&`, or with `||` when one
    /// is enough; `always` with none.
    pub fn case_when(&self, index: usize) -> String {
        let Some(case) = self.cases.get(index) else {
            return String::new();
        };
        if case.conditions.is_empty() {
            return if case.any { "never" } else { "always" }.to_owned();
        }
        case.conditions
            .iter()
            .map(|cond| {
                format!(
                    "steps.{}.{} {} {}",
                    cond.step_id,
                    cond.field.value(),
                    cond.operator.symbol(),
                    cond.expected
                )
            })
            .collect::<Vec<_>>()
            .join(if case.any { " || " } else { " && " })
    }

    /// Its steps, its cases' in order, then its `else:`'s.
    pub fn steps(&self) -> impl Iterator<Item = &EditorStep> {
        self.cases
            .iter()
            .flat_map(|case| case.steps.iter())
            .chain(self.else_steps.iter().flatten())
    }

    /// Its lists of steps, to change: its cases', then its `else:`'s.
    fn step_lists_mut(&mut self) -> impl Iterator<Item = &mut Vec<EditorStep>> {
        self.cases
            .iter_mut()
            .map(|case| &mut case.steps)
            .chain(self.else_steps.as_mut())
    }

    /// The condition with `id`, among those of all its cases.
    fn condition_mut(&mut self, id: &str) -> Option<&mut LoopExitCondition> {
        self.cases
            .iter_mut()
            .flat_map(|case| case.conditions.iter_mut())
            .find(|cond| cond.id == id)
    }
}

/// One of a parallel block's lanes (BRUK-175): its id and the steps it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorLane {
    /// Unique within its block; `{{ steps.<block>.lanes.<lane>.status }}` names it by it.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub steps: Vec<EditorStep>,
}

/// Visual parallel block (BRUK-175): its lanes side by side, and when it's done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorParallelBlock {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub join: JoinMode,
    /// What a lane that fails does to the others, under `join: all`; `None` for the default
    /// (stop them).
    #[serde(default)]
    pub on_lane_failure: Option<LaneFailure>,
    pub lanes: Vec<EditorLane>,
}

impl EditorParallelBlock {
    /// Its steps, its lanes' in order.
    pub fn steps(&self) -> impl Iterator<Item = &EditorStep> {
        self.lanes.iter().flat_map(|lane| lane.steps.iter())
    }

    /// Its lists of steps, to change: its lanes'.
    fn step_lists_mut(&mut self) -> impl Iterator<Item = &mut Vec<EditorStep>> {
        self.lanes.iter_mut().map(|lane| &mut lane.steps)
    }

    /// When it's done, as its card says it.
    pub fn joins_when(&self) -> &'static str {
        match (self.join, self.on_lane_failure) {
            (JoinMode::All, Some(LaneFailure::Wait)) => "all lanes, each to its end",
            (JoinMode::All, _) => "all lanes",
            (JoinMode::First, _) => "first lane to succeed",
            (JoinMode::Pick, _) => "the lane it picks",
        }
    }
}

/// Top-level node in the visual workflow spine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditorNode {
    Step(EditorStep),
    Loop(EditorLoopBlock),
    /// A branch block (BRUK-173).
    Branch(EditorBranchBlock),
    /// A parallel block (BRUK-175).
    Parallel(EditorParallelBlock),
}

impl EditorNode {
    /// The steps it is or holds, in the order they come.
    pub fn steps(&self) -> Vec<&EditorStep> {
        match self {
            Self::Step(step) => vec![step],
            Self::Loop(block) => block.steps.iter().collect(),
            Self::Branch(block) => block.steps().collect(),
            Self::Parallel(block) => block.steps().collect(),
        }
    }
}

/// One item of the editor's spine, top to bottom, laid out from the workflow's diagram
/// ([`WorkflowEditorDocument::spine`]), each with its `on_failure:` handler (BRUK-170), drawn
/// under it as the diagram has it: the steps that run once it fails, and how the run goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpineItem<'d> {
    Step {
        step: &'d EditorStep,
        on_failure: Option<DiagramHandler>,
    },
    Loop {
        block: &'d EditorLoopBlock,
        /// Its steps, in the order its block draws them, each with its `on_failure:` handler.
        steps: Vec<(&'d EditorStep, Option<DiagramHandler>)>,
        /// What runs once it runs out of attempts.
        on_failure: Option<DiagramHandler>,
    },
    /// A branch block (BRUK-173), its cases side by side.
    Branch {
        block: &'d EditorBranchBlock,
        /// Each case's steps, then its `else:`'s when it has one, in the order its block draws
        /// them, each with its `on_failure:` handler.
        cases: Vec<Vec<(&'d EditorStep, Option<DiagramHandler>)>>,
        /// What runs once it fails.
        on_failure: Option<DiagramHandler>,
    },
    /// A parallel block (BRUK-175), its lanes side by side.
    Parallel {
        block: &'d EditorParallelBlock,
        /// Each lane's steps, in the order its block draws them, each with its `on_failure:`
        /// handler.
        lanes: Vec<Vec<(&'d EditorStep, Option<DiagramHandler>)>>,
        /// What chooses the lane it keeps once its lanes are done, under `join: pick` (`pick:`,
        /// BRUK-178), as the diagram draws it; none without `pick:` steps. The editor shows them
        /// as the workflow file has them; they are edited there.
        pick: Vec<DiagramItem>,
        /// What runs once its lanes' changes conflict (`on_merge_conflict:`, BRUK-177), as the
        /// diagram draws it; none without a handler. The editor shows it as the workflow file has
        /// it; it is edited there.
        on_merge_conflict: Vec<DiagramItem>,
        /// What runs once it fails.
        on_failure: Option<DiagramHandler>,
    },
}

impl SpineItem<'_> {
    /// Its `on_failure:` handler, if it has one.
    pub fn on_failure(&self) -> Option<&DiagramHandler> {
        match self {
            Self::Step { on_failure, .. }
            | Self::Loop { on_failure, .. }
            | Self::Branch { on_failure, .. }
            | Self::Parallel { on_failure, .. } => on_failure.as_ref(),
        }
    }
}

/// Currently selected element in the Visual Workflow Editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditorSelection {
    /// The workflow's inputs, at the top of the canvas.
    Inputs,
    Step(String),
    Loop(String),
    /// A branch block, by its id (BRUK-173).
    Branch(String),
    /// A parallel block, by its id (BRUK-175).
    Parallel(String),
}

/// One of the editor's lists of steps (BRUK-217): the workflow's own steps and blocks, top to
/// bottom, or the steps of one of its loops, branch cases or parallel lanes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StepList {
    /// The workflow's own steps and blocks: its spine.
    Spine,
    /// The steps of the loop `loop_id`.
    Loop { loop_id: String },
    /// The steps of the case of place `case` (from 0) of the branch `branch_id`, or of its
    /// `else:` for `None`.
    Branch {
        branch_id: String,
        case: Option<usize>,
    },
    /// The steps of the lane of place `lane` (from 0) of the parallel block `block_id`.
    Lane { block_id: String, lane: usize },
}

/// Where a step or block dragged on the canvas goes (BRUK-217): into `list`, before what is at
/// `index` there now (the dragged one counted), or after its last for its length.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DropSlot {
    pub list: StepList,
    pub index: usize,
}

/// What dropping a step or block at a slot does ([`WorkflowEditorDocument::move_item`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// It moves there.
    Moved,
    /// It is there already: nothing changes.
    Unchanged,
    /// It can't go there: nothing changes.
    Refused(MoveRefusal),
}

/// Why a step or block can't go where it was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MoveRefusal {
    /// Nothing in the workflow has its id, or the slot names a list the workflow doesn't have.
    #[error("That step or block isn't in the workflow any more.")]
    Unknown,
    /// It is the only step of its loop, which would be left with none, as removing it can't.
    #[error("A loop keeps at least one step.")]
    LoopsLastStep,
    /// It is a loop, a branch or a parallel block, dropped among another block's steps: the editor
    /// edits only the workflow's own blocks, and shows a block inside another as one of its steps.
    #[error("Loops, branches and parallel blocks can't go inside another block.")]
    BlockInBlock,
}

/// What a loop's first step says under its name while the loop passes each attempt's outputs to
/// the next.
const LOOP_PREVIOUS_SUBTITLE: &str = "reads $loop.previous on attempt 2+";

/// Recorded revision entry shown in the Version History drawer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorRevision {
    pub version: u32,
    pub label: String,
    pub timestamp: String,
}

/// Result of running `Validate` on a workflow document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub is_valid: bool,
    pub summary: String,
    /// What keeps the workflow from running as it is.
    pub issues: Vec<String>,
    /// What lets it run, but not quite as written: a subagent's own subagents, which it never
    /// gets, or a model its agent doesn't offer (BRUK-114).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl ValidationReport {
    /// Adds `warnings` (each once), saying so in the summary.
    pub fn add_warnings(&mut self, warnings: impl IntoIterator<Item = String>) {
        let before = self.warnings.len();
        for warning in warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
        if self.warnings.len() == before {
            return;
        }
        self.summary = if self.is_valid {
            let base = self
                .summary
                .split(", with ")
                .next()
                .unwrap_or(&self.summary)
                .to_owned();
            valid_summary_with_warnings(&base, self.warnings.len())
        } else {
            invalid_summary(self.issues.len(), self.warnings.len())
        };
    }

    /// Adds `issues` (each once), and says the workflow isn't valid when there are any.
    pub fn add_issues(&mut self, issues: impl IntoIterator<Item = String>) {
        for issue in issues {
            if !self.issues.contains(&issue) {
                self.issues.push(issue);
            }
        }
        if !self.issues.is_empty() {
            self.is_valid = false;
            self.summary = invalid_summary(self.issues.len(), self.warnings.len());
        }
    }
}

/// The summary of a report that found `issues` issues, at least one, and `warnings` warnings.
fn invalid_summary(issues: usize, warnings: usize) -> String {
    let found = format!(
        "Found {issues} validation issue{}",
        if issues == 1 { "" } else { "s" }
    );
    match warnings {
        0 => format!("{found}."),
        n => format!("{found} and {n} warning{}.", if n == 1 { "" } else { "s" }),
    }
}

/// `summary`, a valid workflow's, saying it has `warnings` warnings.
fn valid_summary_with_warnings(summary: &str, warnings: usize) -> String {
    format!(
        "{}, with {warnings} warning{}.",
        summary.trim_end_matches('.'),
        if warnings == 1 { "" } else { "s" }
    )
}

/// Complete editable workflow document backing the Visual Workflow Editor page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEditorDocument {
    pub project_name: String,
    pub workflow_id: String,
    pub workflow_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub origin: Option<DefinitionOrigin>,
    pub has_unsaved_changes: bool,
    /// Keep rows in edit order, including temporary blank or duplicate names.
    #[serde(default)]
    pub inputs: Vec<WorkflowInputSpec>,
    pub nodes: Vec<EditorNode>,
    pub selected: EditorSelection,
    pub revisions: Vec<EditorRevision>,
    next_id_counter: u32,
    /// The workflow this document was opened from, so saving keeps what the editor can't edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loaded_from: Option<Box<LoadedWorkflow>>,
}

/// A workflow as it was opened in the editor, and how the editor showed its nodes then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LoadedWorkflow {
    workflow: WorkflowDef,
    nodes: Vec<EditorNode>,
}

impl WorkflowEditorDocument {
    /// Reference `Fix issue` workflow matching `13 WorkflowEditor.png`.
    pub fn sample_fix_issue(project_name: &str) -> Self {
        Self {
            project_name: project_name.to_owned(),
            workflow_id: "fix-issue".to_owned(),
            workflow_name: "Fix issue".to_owned(),
            description: String::new(),
            is_draft: false,
            origin: None,
            has_unsaved_changes: true,
            inputs: vec![WorkflowInputSpec::issue("issue").required()],
            nodes: vec![
                EditorNode::Step(EditorStep {
                    id: "step-read-plan".to_owned(),
                    name: "Read issue & plan".to_owned(),
                    kind: StepTypeKind::ClaudeTask,
                    actor_badge: "Claude".to_owned(),
                    subtitle: None,
                    detail: "Inspect the linked issue, reproduce the bug, and draft a concise fix plan.".to_owned(),
                    agent_ref: None,
                    composite_ref: None,
                    skills: Vec::new(),
                    mcp: Vec::new(),
                    module_step: None,
                    read_only: false,
                }),
                EditorNode::Loop(EditorLoopBlock {
                    id: "loop-fix-tests".to_owned(),
                    name: "Fix until tests pass".to_owned(),
                    repeat_mode: LoopRepeatMode::UntilCheckPasses,
                    exit_conditions: vec![LoopExitCondition {
                        id: "cond-1".to_owned(),
                        step_id: "step-run-tests".to_owned(),
                        field: ExitField::ExitCode,
                        operator: ExitOperator::Equals,
                        expected: "0".to_owned(),
                    }],
                    stop_conditions: Vec::new(),
                    stop_any: false,
                    max_attempts: 5,
                    wait_between: LoopWaitBetween::None,
                    pass_previous_outputs: true,
                    discard_file_changes: false,
                    steps: vec![
                        EditorStep {
                            id: "step-implement-fix".to_owned(),
                            name: "Implement fix".to_owned(),
                            kind: StepTypeKind::CodexTask,
                            actor_badge: "Codex".to_owned(),
                            subtitle: Some(LOOP_PREVIOUS_SUBTITLE.to_owned()),
                            detail: "Apply the planned code change and address any failing test diagnostics from prior attempts.".to_owned(),
                            agent_ref: None,
                            composite_ref: None,
                            skills: Vec::new(),
                            mcp: Vec::new(),
                            module_step: None,
                            read_only: false,
                        },
                        EditorStep {
                            id: "step-run-tests".to_owned(),
                            name: "Run tests".to_owned(),
                            kind: StepTypeKind::ShellCommand,
                            actor_badge: "Shell · npm test".to_owned(),
                            subtitle: None,
                            detail: "npm test".to_owned(),
                            agent_ref: None,
                            composite_ref: None,
                            skills: Vec::new(),
                            mcp: Vec::new(),
                            module_step: None,
                            read_only: false,
                        },
                    ],
                }),
                EditorNode::Step(EditorStep {
                    id: "step-review-gate".to_owned(),
                    name: "Review gate".to_owned(),
                    kind: StepTypeKind::ApprovalGate,
                    actor_badge: "You".to_owned(),
                    subtitle: None,
                    detail: "Pause for human diff review before opening a pull request.".to_owned(),
                    agent_ref: None,
                    composite_ref: None,
                    skills: Vec::new(),
                    mcp: Vec::new(),
                    module_step: None,
                    read_only: false,
                }),
                EditorNode::Step(EditorStep {
                    id: "step-open-pr".to_owned(),
                    name: "Open pull request".to_owned(),
                    kind: StepTypeKind::ClaudeTask,
                    actor_badge: "Claude".to_owned(),
                    subtitle: None,
                    detail: "Push the fix branch and open a pull request referencing the source issue.".to_owned(),
                    agent_ref: None,
                    composite_ref: None,
                    skills: Vec::new(),
                    mcp: Vec::new(),
                    module_step: None,
                    read_only: false,
                }),
                EditorNode::Step(EditorStep {
                    id: "step-comment-issue".to_owned(),
                    name: "Comment on issue".to_owned(),
                    kind: StepTypeKind::CommentOnIssue,
                    actor_badge: "Issue source".to_owned(),
                    subtitle: None,
                    detail: "Post a summary comment with the pull request link on the originating issue.".to_owned(),
                    agent_ref: None,
                    composite_ref: None,
                    skills: Vec::new(),
                    mcp: Vec::new(),
                    module_step: None,
                    read_only: false,
                }),
            ],
            selected: EditorSelection::Loop("loop-fix-tests".to_owned()),
            revisions: vec![
                EditorRevision {
                    version: 4,
                    label: "Working draft · updated loop exit condition".to_owned(),
                    timestamp: "Unsaved".to_owned(),
                },
                EditorRevision {
                    version: 3,
                    label: "Added Report failure to the loop's on_failure".to_owned(),
                    timestamp: "Today · 08:12".to_owned(),
                },
                EditorRevision {
                    version: 2,
                    label: "Switched Implement fix step to Codex".to_owned(),
                    timestamp: "Yesterday · 16:40".to_owned(),
                },
            ],
            next_id_counter: 10,
            loaded_from: None,
        }
    }

    /// Builds an editable workflow document from an overview entry, using the rich
    /// `Fix issue` reference fixture whenever the entry is `Fix issue`.
    pub fn from_overview_entry(project_name: &str, entry: &WorkflowOverviewEntry) -> Self {
        Self::from_overview_entry_with_demo(project_name, entry, true)
    }

    /// Builds an editable workflow document from an overview entry, optionally using
    /// the mocked `Fix issue` demo fixture when `use_demo_fixture` is enabled.
    pub fn from_overview_entry_with_demo(
        project_name: &str,
        entry: &WorkflowOverviewEntry,
        use_demo_fixture: bool,
    ) -> Self {
        if use_demo_fixture
            && (entry.id == "fix-issue" || entry.name.eq_ignore_ascii_case("Fix issue"))
        {
            let mut doc = Self::sample_fix_issue(project_name);
            doc.workflow_id = entry.id.clone();
            doc.workflow_name = entry.name.clone();
            return doc;
        }

        let mut counter: u32 = 1;
        let mut nodes = Vec::new();
        let mut default_selection: Option<EditorSelection> = None;

        for group in &entry.step_groups {
            match group {
                WorkflowStepGroup::Single(step) => {
                    let id = format!("step-{counter}");
                    counter += 1;
                    if default_selection.is_none() {
                        default_selection = Some(EditorSelection::Step(id.clone()));
                    }
                    nodes.push(EditorNode::Step(EditorStep {
                        id,
                        name: step.name.clone(),
                        kind: infer_step_kind(&step.actor, &step.name),
                        actor_badge: step.actor.clone(),
                        subtitle: None,
                        detail: format!("Execute '{}' via {}.", step.name, step.actor),
                        agent_ref: None,
                        composite_ref: None,
                        skills: Vec::new(),
                        mcp: Vec::new(),
                        module_step: None,
                        read_only: false,
                    }));
                }
                WorkflowStepGroup::Loop { title, steps, .. } => {
                    let loop_id = format!("loop-{counter}");
                    counter += 1;
                    let mut inner_steps = Vec::new();
                    for child in steps {
                        let sid = format!("step-{counter}");
                        counter += 1;
                        inner_steps.push(EditorStep {
                            id: sid,
                            name: child.name.clone(),
                            kind: infer_step_kind(&child.actor, &child.name),
                            actor_badge: child.actor.clone(),
                            subtitle: if inner_steps.is_empty() {
                                Some(LOOP_PREVIOUS_SUBTITLE.to_owned())
                            } else {
                                None
                            },
                            detail: format!("Execute '{}' via {}.", child.name, child.actor),
                            agent_ref: None,
                            composite_ref: None,
                            skills: Vec::new(),
                            mcp: Vec::new(),
                            module_step: None,
                            read_only: false,
                        });
                    }
                    let exit_step_id = inner_steps
                        .last()
                        .map(|s| s.id.clone())
                        .unwrap_or_else(|| "step-1".to_owned());
                    let clean_title = title.split(" · ").next().unwrap_or(title).trim().to_owned();
                    default_selection = Some(EditorSelection::Loop(loop_id.clone()));
                    nodes.push(EditorNode::Loop(EditorLoopBlock {
                        id: loop_id,
                        name: clean_title,
                        repeat_mode: LoopRepeatMode::UntilCheckPasses,
                        exit_conditions: vec![LoopExitCondition {
                            id: format!("cond-{counter}"),
                            step_id: exit_step_id,
                            field: ExitField::ExitCode,
                            operator: ExitOperator::Equals,
                            expected: "0".to_owned(),
                        }],
                        stop_conditions: Vec::new(),
                        stop_any: false,
                        max_attempts: 5,
                        wait_between: LoopWaitBetween::None,
                        pass_previous_outputs: true,
                        discard_file_changes: false,
                        steps: inner_steps,
                    }));
                }
                WorkflowStepGroup::Branch { title, cases } => {
                    let branch_id = format!("branch-{counter}");
                    counter += 1;
                    let mut editor_steps = |steps: &[WorkflowStepPreview]| -> Vec<EditorStep> {
                        steps
                            .iter()
                            .map(|child| {
                                let mut step = palette_step(
                                    format!("step-{counter}"),
                                    infer_step_kind(&child.actor, &child.name),
                                );
                                counter += 1;
                                step.name = child.name.clone();
                                step.actor_badge = child.actor.clone();
                                step
                            })
                            .collect()
                    };
                    let mut block = EditorBranchBlock {
                        id: branch_id,
                        name: title.clone(),
                        cases: Vec::new(),
                        else_steps: None,
                    };
                    for case in cases {
                        let steps = editor_steps(&case.steps);
                        if case.label == ELSE_CASE {
                            block.else_steps = Some(steps);
                        } else {
                            block.cases.push(EditorBranchCase {
                                id: case.label.clone(),
                                steps,
                                ..EditorBranchCase::default()
                            });
                        }
                    }
                    nodes.push(EditorNode::Branch(block));
                }
                WorkflowStepGroup::Parallel { title, lanes } => {
                    let block_id = format!("parallel-{counter}");
                    counter += 1;
                    let lanes = lanes
                        .iter()
                        .map(|lane| EditorLane {
                            id: lane.label.clone(),
                            steps: lane
                                .steps
                                .iter()
                                .map(|child| {
                                    let mut step = palette_step(
                                        format!("step-{counter}"),
                                        infer_step_kind(&child.actor, &child.name),
                                    );
                                    counter += 1;
                                    step.name = child.name.clone();
                                    step.actor_badge = child.actor.clone();
                                    step
                                })
                                .collect(),
                        })
                        .collect();
                    nodes.push(EditorNode::Parallel(EditorParallelBlock {
                        id: block_id,
                        name: title.clone(),
                        join: JoinMode::All,
                        on_lane_failure: None,
                        lanes,
                    }));
                }
            }
        }

        Self {
            project_name: project_name.to_owned(),
            workflow_id: entry.id.clone(),
            workflow_name: entry.name.clone(),
            description: String::new(),
            is_draft: false,
            origin: None,
            has_unsaved_changes: false,
            inputs: entry.inputs.clone(),
            nodes,
            selected: default_selection.unwrap_or(EditorSelection::Inputs),
            revisions: vec![EditorRevision {
                version: 1,
                label: format!("Initial '{}' workflow definition", entry.name),
                timestamp: entry.edited_label.clone(),
            }],
            next_id_counter: counter + 10,
            loaded_from: None,
        }
    }

    /// Clean blank workflow document with no demo steps or fake revision history.
    pub fn empty(project_name: &str, workflow_name: &str) -> Self {
        let name = if workflow_name.trim().is_empty() {
            "Untitled workflow"
        } else {
            workflow_name.trim()
        };
        Self {
            project_name: project_name.to_owned(),
            workflow_id: slugify_kebab(name),
            workflow_name: name.to_owned(),
            description: String::new(),
            is_draft: false,
            origin: None,
            has_unsaved_changes: false,
            inputs: Vec::new(),
            nodes: Vec::new(),
            selected: EditorSelection::Inputs,
            revisions: Vec::new(),
            next_id_counter: 1,
            loaded_from: None,
        }
    }

    /// Fallback constructor when opening an editor by workflow name without an overview entry.
    pub fn for_workflow_name(project_name: &str, workflow_name: &str) -> Self {
        if workflow_name.eq_ignore_ascii_case("Fix issue") {
            return Self::sample_fix_issue(project_name);
        }
        let mut doc = Self::sample_fix_issue(project_name);
        doc.workflow_id = slugify_kebab(workflow_name);
        doc.workflow_name = workflow_name.to_owned();
        doc.has_unsaved_changes = false;
        doc
    }

    /// The workflow's diagram, from its graph (BRUK-168), as the run view draws a run's: its
    /// composite steps stay steps, as the editor edits them.
    pub fn diagram(&self) -> WorkflowDiagram {
        WorkflowGraph::compile(&self.to_workflow_def(), &BrukCatalog::default()).diagram()
    }

    /// The editor's spine, laid out from [`Self::diagram`] so that the editor draws the structure
    /// the run view does (BRUK-168): each step and loop of the diagram as the editor's step or loop
    /// with its id (the second with an id another has too as the second, and so on). A loop
    /// inside a loop, which the editor shows as a step, is that step.
    pub fn spine(&self) -> Vec<SpineItem<'_>> {
        let steps: Vec<&EditorStep> = self.nodes.iter().flat_map(EditorNode::steps).collect();
        let loops: Vec<&EditorLoopBlock> = self
            .nodes
            .iter()
            .filter_map(|node| match node {
                EditorNode::Loop(block) => Some(block),
                _ => None,
            })
            .collect();
        let branches: Vec<&EditorBranchBlock> = self
            .nodes
            .iter()
            .filter_map(|node| match node {
                EditorNode::Branch(block) => Some(block),
                _ => None,
            })
            .collect();
        let mut seen_steps: BTreeMap<String, usize> = BTreeMap::new();
        let mut seen_loops: BTreeMap<String, usize> = BTreeMap::new();
        let blocks: Vec<&EditorParallelBlock> = self
            .nodes
            .iter()
            .filter_map(|node| match node {
                EditorNode::Parallel(block) => Some(block),
                _ => None,
            })
            .collect();
        let mut seen_branches: BTreeMap<String, usize> = BTreeMap::new();
        let mut seen_blocks: BTreeMap<String, usize> = BTreeMap::new();
        let nth = |seen: &mut BTreeMap<String, usize>, id: &str| {
            let count = seen.entry(id.to_owned()).or_default();
            *count += 1;
            *count - 1
        };
        let mut step_for = |item: &DiagramItem| {
            let id = item.path().id().unwrap_or_default();
            let n = nth(&mut seen_steps, id);
            steps.iter().copied().filter(|step| step.id == id).nth(n)
        };

        let mut spine = Vec::new();
        for item in &self.diagram().items {
            if let DiagramItem::Block(diagram_block) = item
                && let BlockKind::Loop { .. } = diagram_block.kind
            {
                let id = item.path().id().unwrap_or_default();
                let n = nth(&mut seen_loops, id);
                if let Some(block) = loops.iter().copied().filter(|lp| lp.id == id).nth(n) {
                    spine.push(SpineItem::Loop {
                        block,
                        steps: diagram_block
                            .rows
                            .iter()
                            .flatten()
                            .filter_map(|item| {
                                step_for(item).map(|step| (step, item.on_failure().cloned()))
                            })
                            .collect(),
                        on_failure: diagram_block.on_failure.clone(),
                    });
                    continue;
                }
            }
            if let DiagramItem::Block(diagram_block) = item
                && let BlockKind::Branch { .. } = diagram_block.kind
            {
                let id = item.path().id().unwrap_or_default();
                let n = nth(&mut seen_branches, id);
                if let Some(block) = branches.iter().copied().filter(|b| b.id == id).nth(n) {
                    spine.push(SpineItem::Branch {
                        block,
                        cases: diagram_block
                            .rows
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .filter_map(|item| {
                                        step_for(item)
                                            .map(|step| (step, item.on_failure().cloned()))
                                    })
                                    .collect()
                            })
                            .collect(),
                        on_failure: diagram_block.on_failure.clone(),
                    });
                    continue;
                }
            }
            if let DiagramItem::Block(diagram_block) = item
                && let BlockKind::Parallel { .. } = diagram_block.kind
            {
                let id = item.path().id().unwrap_or_default();
                let n = nth(&mut seen_blocks, id);
                if let Some(block) = blocks.iter().copied().filter(|b| b.id == id).nth(n) {
                    spine.push(SpineItem::Parallel {
                        block,
                        lanes: diagram_block
                            .rows
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .filter_map(|item| {
                                        step_for(item)
                                            .map(|step| (step, item.on_failure().cloned()))
                                    })
                                    .collect()
                            })
                            .collect(),
                        pick: diagram_block.pick.clone(),
                        on_merge_conflict: diagram_block.on_merge_conflict.clone(),
                        on_failure: diagram_block.on_failure.clone(),
                    });
                    continue;
                }
            }
            if let Some(step) = step_for(item) {
                spine.push(SpineItem::Step {
                    step,
                    on_failure: item.on_failure().cloned(),
                });
            }
        }
        spine
    }

    /// Returns the step number (1-indexed) for a given step ID across top-level, loop and branch
    /// steps.
    pub fn step_number(&self, step_id: &str) -> Option<u32> {
        self.nodes
            .iter()
            .flat_map(EditorNode::steps)
            .position(|step| step.id == step_id)
            .and_then(|at| u32::try_from(at + 1).ok())
    }

    /// Returns the `(first_step_number, last_step_number)` wrapped by a loop block.
    pub fn loop_step_range(&self, loop_id: &str) -> Option<(u32, u32)> {
        let mut num = 1u32;
        for node in &self.nodes {
            match node {
                EditorNode::Step(_) => {
                    num += 1;
                }
                EditorNode::Branch(block) => {
                    num += block.steps().count() as u32;
                }
                EditorNode::Parallel(block) => {
                    num += block.steps().count() as u32;
                }
                EditorNode::Loop(block) => {
                    let count = block.steps.len() as u32;
                    if block.id == loop_id {
                        return if count == 0 {
                            None
                        } else {
                            Some((num, num + count - 1))
                        };
                    }
                    num += count;
                }
            }
        }
        None
    }

    /// The step type (`uses`) of the selected step, when it's a module step, for the palette to
    /// highlight its card.
    pub fn highlighted_module_step(&self) -> Option<String> {
        match &self.selected {
            EditorSelection::Step(step_id) => self
                .find_step(step_id)
                .and_then(|step| step.module_step.as_ref())
                .map(|module| module.uses.clone()),
            _ => None,
        }
    }

    /// Returns the currently highlighted palette step type matching the active selection.
    pub fn highlighted_palette_kind(&self) -> Option<StepTypeKind> {
        match &self.selected {
            EditorSelection::Loop(_) => Some(StepTypeKind::Loop),
            EditorSelection::Branch(_) => Some(StepTypeKind::Branch),
            EditorSelection::Parallel(_) => Some(StepTypeKind::Parallel),
            EditorSelection::Step(step_id) => self.find_step(step_id).map(|s| s.kind),
            EditorSelection::Inputs => None,
        }
    }

    pub fn find_step(&self, step_id: &str) -> Option<&EditorStep> {
        self.nodes
            .iter()
            .flat_map(EditorNode::steps)
            .find(|step| step.id == step_id)
    }

    pub fn find_step_mut(&mut self, step_id: &str) -> Option<&mut EditorStep> {
        for node in &mut self.nodes {
            match node {
                EditorNode::Step(step) if step.id == step_id => return Some(step),
                EditorNode::Loop(block) => {
                    if let Some(step) = block.steps.iter_mut().find(|s| s.id == step_id) {
                        return Some(step);
                    }
                }
                EditorNode::Branch(block) => {
                    if let Some(step) = block
                        .step_lists_mut()
                        .flat_map(|steps| steps.iter_mut())
                        .find(|s| s.id == step_id)
                    {
                        return Some(step);
                    }
                }
                EditorNode::Parallel(block) => {
                    if let Some(step) = block
                        .step_lists_mut()
                        .flat_map(|steps| steps.iter_mut())
                        .find(|s| s.id == step_id)
                    {
                        return Some(step);
                    }
                }
                EditorNode::Step(_) => {}
            }
        }
        None
    }

    /// The steps before the branch `branch_id`, which its cases' conditions read (BRUK-173).
    pub fn steps_before_branch(&self, branch_id: &str) -> Vec<&EditorStep> {
        self.nodes
            .iter()
            .take_while(|node| !matches!(node, EditorNode::Branch(block) if block.id == branch_id))
            .flat_map(EditorNode::steps)
            .collect()
    }

    pub fn find_branch(&self, branch_id: &str) -> Option<&EditorBranchBlock> {
        self.nodes.iter().find_map(|node| match node {
            EditorNode::Branch(block) if block.id == branch_id => Some(block),
            _ => None,
        })
    }

    pub fn find_branch_mut(&mut self, branch_id: &str) -> Option<&mut EditorBranchBlock> {
        self.nodes.iter_mut().find_map(|node| match node {
            EditorNode::Branch(block) if block.id == branch_id => Some(block),
            _ => None,
        })
    }

    pub fn find_parallel(&self, block_id: &str) -> Option<&EditorParallelBlock> {
        self.nodes.iter().find_map(|node| match node {
            EditorNode::Parallel(block) if block.id == block_id => Some(block),
            _ => None,
        })
    }

    pub fn find_parallel_mut(&mut self, block_id: &str) -> Option<&mut EditorParallelBlock> {
        self.nodes.iter_mut().find_map(|node| match node {
            EditorNode::Parallel(block) if block.id == block_id => Some(block),
            _ => None,
        })
    }

    pub fn find_loop(&self, loop_id: &str) -> Option<&EditorLoopBlock> {
        self.nodes.iter().find_map(|node| match node {
            EditorNode::Loop(block) if block.id == loop_id => Some(block),
            _ => None,
        })
    }

    pub fn find_loop_mut(&mut self, loop_id: &str) -> Option<&mut EditorLoopBlock> {
        self.nodes.iter_mut().find_map(|node| match node {
            EditorNode::Loop(block) if block.id == loop_id => Some(block),
            _ => None,
        })
    }

    pub fn total_step_count(&self) -> usize {
        self.nodes.iter().map(|node| node.steps().len()).sum()
    }

    pub fn loop_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|node| matches!(node, EditorNode::Loop(_)))
            .count()
    }

    /// Appends a new step or loop block from the left palette and selects it.
    pub fn add_from_palette(&mut self, kind: StepTypeKind) -> String {
        let id_num = self.next_id_counter;
        self.next_id_counter += 1;

        if kind == StepTypeKind::Loop {
            let loop_id = format!("loop-{id_num}");
            let step_a_id = format!("step-{id_num}-a");
            let step_b_id = format!("step-{id_num}-b");
            self.nodes.push(EditorNode::Loop(EditorLoopBlock {
                id: loop_id.clone(),
                name: "Retry until check passes".to_owned(),
                repeat_mode: LoopRepeatMode::UntilCheckPasses,
                exit_conditions: vec![LoopExitCondition {
                    id: format!("cond-{id_num}"),
                    step_id: step_b_id.clone(),
                    field: ExitField::ExitCode,
                    operator: ExitOperator::Equals,
                    expected: "0".to_owned(),
                }],
                stop_conditions: Vec::new(),
                stop_any: false,
                max_attempts: 3,
                wait_between: LoopWaitBetween::None,
                pass_previous_outputs: true,
                discard_file_changes: false,
                steps: vec![
                    EditorStep {
                        id: step_a_id,
                        name: "Apply adjustment".to_owned(),
                        kind: StepTypeKind::CodexTask,
                        actor_badge: "Codex".to_owned(),
                        subtitle: Some(LOOP_PREVIOUS_SUBTITLE.to_owned()),
                        detail: "Apply the next fix iteration.".to_owned(),
                        agent_ref: None,
                        composite_ref: None,
                        skills: Vec::new(),
                        mcp: Vec::new(),
                        module_step: None,
                        read_only: false,
                    },
                    EditorStep {
                        id: step_b_id,
                        name: "Verify check".to_owned(),
                        kind: StepTypeKind::ShellCommand,
                        actor_badge: "Shell · npm test".to_owned(),
                        subtitle: None,
                        detail: "npm test".to_owned(),
                        agent_ref: None,
                        composite_ref: None,
                        skills: Vec::new(),
                        mcp: Vec::new(),
                        module_step: None,
                        read_only: false,
                    },
                ],
            }));
            self.selected = EditorSelection::Loop(loop_id.clone());
            self.has_unsaved_changes = true;
            return loop_id;
        }

        if kind == StepTypeKind::Branch {
            let branch_id = format!("branch-{id_num}");
            // It starts on what the step before it gave: a case for when it passed, and an
            // `else:` for when it didn't.
            let previous = self
                .nodes
                .iter()
                .flat_map(EditorNode::steps)
                .last()
                .map(|step| step.id.clone())
                .unwrap_or_default();
            let mut passed = palette_step(format!("step-{id_num}-a"), StepTypeKind::ClaudeTask);
            passed.name = "When it passed".to_owned();
            let mut otherwise = palette_step(format!("step-{id_num}-b"), StepTypeKind::ClaudeTask);
            otherwise.name = "When it didn't".to_owned();
            self.nodes.push(EditorNode::Branch(EditorBranchBlock {
                id: branch_id.clone(),
                name: "Branch on a result".to_owned(),
                cases: vec![EditorBranchCase {
                    id: "passed".to_owned(),
                    any: false,
                    conditions: vec![LoopExitCondition {
                        id: format!("cond-{id_num}"),
                        step_id: previous,
                        field: ExitField::Status,
                        operator: ExitOperator::Equals,
                        expected: "ok".to_owned(),
                    }],
                    steps: vec![passed],
                }],
                else_steps: Some(vec![otherwise]),
            }));
            self.selected = EditorSelection::Branch(branch_id.clone());
            self.has_unsaved_changes = true;
            return branch_id;
        }

        if kind == StepTypeKind::Parallel {
            let block_id = format!("parallel-{id_num}");
            // It starts with two lanes of checks that only read the run's files, as lanes can
            // for now.
            let check = |id: String, name: &str, command: &str| {
                let mut step = palette_step(id, StepTypeKind::ShellCommand);
                step.name = name.to_owned();
                step.detail = command.to_owned();
                step.actor_badge = shell_step_actor(command);
                step.read_only = true;
                step
            };
            self.nodes.push(EditorNode::Parallel(EditorParallelBlock {
                id: block_id.clone(),
                name: "Check at once".to_owned(),
                join: JoinMode::All,
                on_lane_failure: None,
                lanes: vec![
                    EditorLane {
                        id: "lint".to_owned(),
                        steps: vec![check(format!("step-{id_num}-a"), "Lint", "npm run lint")],
                    },
                    EditorLane {
                        id: "test".to_owned(),
                        steps: vec![check(format!("step-{id_num}-b"), "Test", "npm test")],
                    },
                ],
            }));
            self.selected = EditorSelection::Parallel(block_id.clone());
            self.has_unsaved_changes = true;
            return block_id;
        }

        let step_id = format!("step-{id_num}");
        self.nodes
            .push(EditorNode::Step(palette_step(step_id.clone(), kind)));
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        step_id
    }

    /// Adds a step of `kind` at the end of the case of place `case` (from 0) of the branch
    /// `branch_id`, or of its `else:` for `None` (made when it has none), and selects it.
    pub fn add_branch_step(
        &mut self,
        branch_id: &str,
        case: Option<usize>,
        kind: StepTypeKind,
    ) -> Option<String> {
        if matches!(
            kind,
            StepTypeKind::Loop | StepTypeKind::Branch | StepTypeKind::Parallel
        ) {
            return None;
        }
        let id_num = self.next_id_counter;
        let block = self.find_branch_mut(branch_id)?;
        let steps = match case {
            Some(index) => &mut block.cases.get_mut(index)?.steps,
            None => block.else_steps.get_or_insert_with(Vec::new),
        };
        let step_id = format!("step-{id_num}");
        steps.push(palette_step(step_id.clone(), kind));
        self.next_id_counter += 1;
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        Some(step_id)
    }

    /// Adds a step of `kind` at the end of the lane of place `lane` (from 0) of the parallel
    /// block `block_id`, and selects it. A shell command added there says it doesn't change the
    /// run's files, as lanes can only read them for now.
    pub fn add_parallel_step(
        &mut self,
        block_id: &str,
        lane: usize,
        kind: StepTypeKind,
    ) -> Option<String> {
        if matches!(
            kind,
            StepTypeKind::Loop | StepTypeKind::Branch | StepTypeKind::Parallel
        ) {
            return None;
        }
        let id_num = self.next_id_counter;
        let block = self.find_parallel_mut(block_id)?;
        let steps = &mut block.lanes.get_mut(lane)?.steps;
        let step_id = format!("step-{id_num}");
        let mut step = palette_step(step_id.clone(), kind);
        step.read_only = kind == StepTypeKind::ShellCommand;
        steps.push(step);
        self.next_id_counter += 1;
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        Some(step_id)
    }

    pub fn set_parallel_name(&mut self, block_id: &str, name: &str) {
        if let Some(block) = self.find_parallel_mut(block_id)
            && block.name != name
        {
            block.name = name.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    /// Sets when the parallel block is done. Under `join: first` and `join: pick`, a lane that
    /// fails doesn't stop the others, so what it says for that goes. Its `pick:` steps (BRUK-178),
    /// which the file has, stay either way.
    pub fn set_parallel_join(&mut self, block_id: &str, join: JoinMode) {
        if let Some(block) = self.find_parallel_mut(block_id)
            && block.join != join
        {
            block.join = join;
            if join != JoinMode::All {
                block.on_lane_failure = None;
            }
            self.has_unsaved_changes = true;
        }
    }

    /// Sets what a lane that fails does to the others, under `join: all`: `Cancel` is the
    /// default, and saves as nothing.
    pub fn set_parallel_lane_failure(&mut self, block_id: &str, on_lane_failure: LaneFailure) {
        let value = (on_lane_failure != LaneFailure::Cancel).then_some(on_lane_failure);
        if let Some(block) = self.find_parallel_mut(block_id)
            && block.join == JoinMode::All
            && block.on_lane_failure != value
        {
            block.on_lane_failure = value;
            self.has_unsaved_changes = true;
        }
    }

    /// Adds a lane after the block's others, with an id none of them has and no steps.
    pub fn add_parallel_lane(&mut self, block_id: &str) {
        let Some(block) = self.find_parallel_mut(block_id) else {
            return;
        };
        let id = (block.lanes.len() + 1..)
            .map(|n| format!("lane-{n}"))
            .find(|id| block.lanes.iter().all(|lane| lane.id != *id))
            .unwrap_or_default();
        block.lanes.push(EditorLane {
            id,
            steps: Vec::new(),
        });
        self.has_unsaved_changes = true;
    }

    /// Removes the block's lane of place `index` (from 0), steps and all; a block keeps at least
    /// one.
    pub fn remove_parallel_lane(&mut self, block_id: &str, index: usize) {
        if let Some(block) = self.find_parallel_mut(block_id)
            && block.lanes.len() > 1
            && index < block.lanes.len()
        {
            block.lanes.remove(index);
            self.has_unsaved_changes = true;
        }
    }

    /// Sets the id of the block's lane of place `index`.
    pub fn set_parallel_lane_id(&mut self, block_id: &str, index: usize, id: &str) {
        let id = id.trim();
        if let Some(lane) = self
            .find_parallel_mut(block_id)
            .and_then(|block| block.lanes.get_mut(index))
            && lane.id != id
        {
            lane.id = id.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    /// Sets whether the shell step `step_id` says it doesn't change the run's files
    /// (`writes: false`, BRUK-175).
    pub fn set_step_read_only(&mut self, step_id: &str, read_only: bool) {
        if let Some(step) = self.find_step_mut(step_id)
            && step.kind == StepTypeKind::ShellCommand
            && step.read_only != read_only
        {
            step.read_only = read_only;
            self.has_unsaved_changes = true;
        }
    }

    pub fn set_branch_name(&mut self, branch_id: &str, name: &str) {
        if let Some(block) = self.find_branch_mut(branch_id)
            && block.name != name
        {
            block.name = name.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    /// Adds a case after the branch's others, before its `else:`, with a condition on the step
    /// its first case's first condition reads, and no steps.
    pub fn add_branch_case(&mut self, branch_id: &str) {
        let id_num = self.next_id_counter;
        let Some(block) = self.find_branch_mut(branch_id) else {
            return;
        };
        let step_id = block
            .cases
            .iter()
            .flat_map(|case| case.conditions.first())
            .map(|cond| cond.step_id.clone())
            .next()
            .unwrap_or_default();
        block.cases.push(EditorBranchCase {
            id: String::new(),
            any: false,
            conditions: vec![LoopExitCondition {
                id: format!("cond-{id_num}"),
                step_id,
                field: ExitField::Status,
                operator: ExitOperator::Equals,
                expected: "ok".to_owned(),
            }],
            steps: Vec::new(),
        });
        self.next_id_counter += 1;
        self.has_unsaved_changes = true;
    }

    /// Removes the branch's case of place `index` (from 0), steps and all; a branch keeps at
    /// least one.
    pub fn remove_branch_case(&mut self, branch_id: &str, index: usize) {
        if let Some(block) = self.find_branch_mut(branch_id)
            && block.cases.len() > 1
            && index < block.cases.len()
        {
            block.cases.remove(index);
            self.has_unsaved_changes = true;
        }
    }

    /// Sets the id of the branch's case of place `index`, which `{{ steps.<branch>.case }}` gives
    /// once it's taken: empty for `case-<n>`.
    pub fn set_branch_case_id(&mut self, branch_id: &str, index: usize, id: &str) {
        let id = id.trim();
        if let Some(case) = self
            .find_branch_mut(branch_id)
            .and_then(|block| block.cases.get_mut(index))
            && case.id != id
        {
            case.id = id.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    /// Sets whether one of the conditions of the branch's case of place `index` holding is
    /// enough, rather than all.
    pub fn set_branch_case_any(&mut self, branch_id: &str, index: usize, any: bool) {
        if let Some(case) = self
            .find_branch_mut(branch_id)
            .and_then(|block| block.cases.get_mut(index))
            && case.any != any
        {
            case.any = any;
            self.has_unsaved_changes = true;
        }
    }

    /// Adds a condition to the branch's case of place `index`, on the step its last condition
    /// reads.
    pub fn add_branch_condition(&mut self, branch_id: &str, index: usize) {
        let id_num = self.next_id_counter;
        let Some(case) = self
            .find_branch_mut(branch_id)
            .and_then(|block| block.cases.get_mut(index))
        else {
            return;
        };
        let step_id = case
            .conditions
            .last()
            .map(|cond| cond.step_id.clone())
            .unwrap_or_default();
        case.conditions.push(LoopExitCondition {
            id: format!("cond-{id_num}"),
            step_id,
            field: ExitField::Status,
            operator: ExitOperator::Equals,
            expected: "ok".to_owned(),
        });
        self.next_id_counter += 1;
        self.has_unsaved_changes = true;
    }

    /// Removes the condition `condition_id` from whichever of the branch's cases has it. A case
    /// with none always holds.
    pub fn remove_branch_condition(&mut self, branch_id: &str, condition_id: &str) {
        let Some(block) = self.find_branch_mut(branch_id) else {
            return;
        };
        let mut removed = false;
        for case in &mut block.cases {
            let before = case.conditions.len();
            case.conditions.retain(|cond| cond.id != condition_id);
            removed |= case.conditions.len() != before;
        }
        if removed {
            self.has_unsaved_changes = true;
        }
    }

    /// Changes what's given of the branch's condition `condition_id`.
    pub fn update_branch_condition(
        &mut self,
        branch_id: &str,
        condition_id: &str,
        step_id: Option<String>,
        field: Option<ExitField>,
        operator: Option<ExitOperator>,
        expected: Option<String>,
    ) {
        let Some(cond) = self
            .find_branch_mut(branch_id)
            .and_then(|block| block.condition_mut(condition_id))
        else {
            return;
        };
        let mut changed = false;
        if let Some(sid) = step_id
            && cond.step_id != sid
        {
            cond.step_id = sid;
            changed = true;
        }
        if let Some(f) = field
            && cond.field != f
        {
            cond.field = f;
            changed = true;
        }
        if let Some(op) = operator
            && cond.operator != op
        {
            cond.operator = op;
            changed = true;
        }
        if let Some(exp) = expected
            && cond.expected != exp
        {
            cond.expected = exp;
            changed = true;
        }
        if changed {
            self.has_unsaved_changes = true;
        }
    }

    /// Gives the branch an `else:`, with no steps, or takes it away, steps and all.
    pub fn toggle_branch_else(&mut self, branch_id: &str) {
        if let Some(block) = self.find_branch_mut(branch_id) {
            block.else_steps = match block.else_steps.take() {
                Some(_) => None,
                None => Some(Vec::new()),
            };
            self.has_unsaved_changes = true;
        }
    }

    pub fn remove_step(&mut self, step_id: &str) -> bool {
        if self.total_step_count() <= 1 {
            return false;
        }
        let mut removed = false;
        self.nodes.retain_mut(|node| match node {
            EditorNode::Step(step) => {
                if step.id == step_id {
                    removed = true;
                    false
                } else {
                    true
                }
            }
            EditorNode::Loop(block) => {
                let before = block.steps.len();
                if before > 1 {
                    block.steps.retain(|s| s.id != step_id);
                    if block.steps.len() != before {
                        removed = true;
                        let fallback_step = block.steps.last().map(|s| s.id.clone());
                        if let Some(fallback_id) = fallback_step {
                            for cond in block.conditions_mut() {
                                if cond.step_id == step_id {
                                    cond.step_id = fallback_id.clone();
                                }
                            }
                        }
                    }
                }
                true
            }
            // A case may be left with no steps: the branch goes on after it at once.
            EditorNode::Branch(block) => {
                for steps in block.step_lists_mut() {
                    let before = steps.len();
                    steps.retain(|s| s.id != step_id);
                    removed |= steps.len() != before;
                }
                true
            }
            // So may a lane: it is done at once.
            EditorNode::Parallel(block) => {
                for steps in block.step_lists_mut() {
                    let before = steps.len();
                    steps.retain(|s| s.id != step_id);
                    removed |= steps.len() != before;
                }
                true
            }
        });
        if removed {
            self.has_unsaved_changes = true;
            self.selected = self
                .nodes
                .first()
                .map(|node| match node {
                    EditorNode::Step(s) => EditorSelection::Step(s.id.clone()),
                    EditorNode::Loop(l) => EditorSelection::Loop(l.id.clone()),
                    EditorNode::Branch(b) => EditorSelection::Branch(b.id.clone()),
                    EditorNode::Parallel(b) => EditorSelection::Parallel(b.id.clone()),
                })
                .unwrap_or(EditorSelection::Inputs);
        }
        removed
    }

    /// Where the step or block `id` is (BRUK-217): the list it is in and its place there.
    pub fn locate(&self, id: &str) -> Option<(StepList, usize)> {
        if let Some(at) = self
            .nodes
            .iter()
            .position(|node| editor_node_id(node) == id)
        {
            return Some((StepList::Spine, at));
        }
        let place = |steps: &[EditorStep]| steps.iter().position(|step| step.id == id);
        self.nodes.iter().find_map(|node| match node {
            EditorNode::Step(_) => None,
            EditorNode::Loop(block) => place(&block.steps).map(|at| {
                let loop_id = block.id.clone();
                (StepList::Loop { loop_id }, at)
            }),
            EditorNode::Branch(block) => {
                let list = |case| StepList::Branch {
                    branch_id: block.id.clone(),
                    case,
                };
                block
                    .cases
                    .iter()
                    .enumerate()
                    .find_map(|(index, case)| place(&case.steps).map(|at| (list(Some(index)), at)))
                    .or_else(|| {
                        let at = block.else_steps.as_deref().and_then(place)?;
                        Some((list(None), at))
                    })
            }
            EditorNode::Parallel(block) => {
                block.lanes.iter().enumerate().find_map(|(lane, steps)| {
                    place(&steps.steps).map(|at| {
                        let block_id = block.id.clone();
                        (StepList::Lane { block_id, lane }, at)
                    })
                })
            }
        })
    }

    /// The steps of `list`: none for the spine, which holds blocks as well as steps.
    fn steps_of(&self, list: &StepList) -> Option<&Vec<EditorStep>> {
        match list {
            StepList::Spine => None,
            StepList::Loop { loop_id } => self.find_loop(loop_id).map(|block| &block.steps),
            StepList::Branch { branch_id, case } => {
                let block = self.find_branch(branch_id)?;
                match case {
                    Some(index) => block.cases.get(*index).map(|case| &case.steps),
                    None => block.else_steps.as_ref(),
                }
            }
            StepList::Lane { block_id, lane } => self
                .find_parallel(block_id)?
                .lanes
                .get(*lane)
                .map(|lane| &lane.steps),
        }
    }

    /// The steps of `list`, to change: none for the spine.
    fn steps_of_mut(&mut self, list: &StepList) -> Option<&mut Vec<EditorStep>> {
        match list {
            StepList::Spine => None,
            StepList::Loop { loop_id } => self.find_loop_mut(loop_id).map(|block| &mut block.steps),
            StepList::Branch { branch_id, case } => {
                let block = self.find_branch_mut(branch_id)?;
                match case {
                    Some(index) => block.cases.get_mut(*index).map(|case| &mut case.steps),
                    None => block.else_steps.as_mut(),
                }
            }
            StepList::Lane { block_id, lane } => self
                .find_parallel_mut(block_id)?
                .lanes
                .get_mut(*lane)
                .map(|lane| &mut lane.steps),
        }
    }

    /// How many steps (or, on the spine, steps and blocks) `list` holds.
    fn list_len(&self, list: &StepList) -> Option<usize> {
        match list {
            StepList::Spine => Some(self.nodes.len()),
            other => self.steps_of(other).map(Vec::len),
        }
    }

    /// What dropping the step or block `id` at `to` would do ([`Self::move_item`]), changing
    /// nothing: for the canvas to show where a drag would land.
    pub fn check_move(&self, id: &str, to: &DropSlot) -> MoveOutcome {
        match self.plan_move(id, to) {
            Ok(Some(_)) => MoveOutcome::Moved,
            Ok(None) => MoveOutcome::Unchanged,
            Err(why) => MoveOutcome::Refused(why),
        }
    }

    /// Where the step or block `id` is, and its place in `to`'s list once there; `None` when
    /// that is where it is.
    fn plan_move(
        &self,
        id: &str,
        to: &DropSlot,
    ) -> Result<Option<(StepList, usize, usize)>, MoveRefusal> {
        let (from, at) = self.locate(id).ok_or(MoveRefusal::Unknown)?;
        let index = to
            .index
            .min(self.list_len(&to.list).ok_or(MoveRefusal::Unknown)?);
        if from == to.list {
            // Taken out first, it goes one place up when it comes from above.
            let place = if index > at { index - 1 } else { index };
            return Ok((place != at).then_some((from, at, place)));
        }
        let block = match &from {
            StepList::Spine => match &self.nodes[at] {
                EditorNode::Step(step) => step.is_block(),
                EditorNode::Loop(_) | EditorNode::Branch(_) | EditorNode::Parallel(_) => true,
            },
            list => self
                .steps_of(list)
                .and_then(|steps| steps.get(at))
                .is_some_and(EditorStep::is_block),
        };
        if block && to.list != StepList::Spine {
            return Err(MoveRefusal::BlockInBlock);
        }
        if matches!(from, StepList::Loop { .. }) && self.list_len(&from) == Some(1) {
            return Err(MoveRefusal::LoopsLastStep);
        }
        Ok(Some((from, at, index)))
    }

    /// Moves the step or block `id` to `to` (BRUK-217), as a drag on the canvas drops it, and
    /// selects it. A block of the workflow's own takes its `on_failure:`, `pick:` and
    /// `on_merge_conflict:` handlers with it, which saving writes under it as before. A step can
    /// move between the spine, the loops, the branch cases and the parallel lanes, but for a loop's
    /// only step; a block stays out of the other blocks' steps. A loop's first step says it reads
    /// the previous attempt's outputs, as opening the workflow has it, and a loop's exit conditions
    /// on a step that leaves it read its last step instead, as when removing the step. Dropped where
    /// it is, or where it can't go, nothing changes and the workflow isn't marked changed.
    pub fn move_item(&mut self, id: &str, to: &DropSlot) -> MoveOutcome {
        let (from, at, place) = match self.plan_move(id, to) {
            Ok(Some(plan)) => plan,
            Ok(None) => return MoveOutcome::Unchanged,
            Err(why) => return MoveOutcome::Refused(why),
        };
        let selected = if from == StepList::Spine && to.list == StepList::Spine {
            let node = self.nodes.remove(at);
            let selected = node_selection(&node);
            self.nodes.insert(place, node);
            selected
        } else {
            let mut step = match &from {
                StepList::Spine => match self.nodes.remove(at) {
                    EditorNode::Step(step) => step,
                    _ => unreachable!("a block moves only on the spine"),
                },
                list => self
                    .steps_of_mut(list)
                    .map(|steps| steps.remove(at))
                    .expect("the step was found in its list"),
            };
            if matches!(from, StepList::Loop { .. })
                && step.subtitle.as_deref() == Some(LOOP_PREVIOUS_SUBTITLE)
            {
                step.subtitle = None;
            }
            match &to.list {
                StepList::Spine => self.nodes.insert(place, EditorNode::Step(step)),
                list => self
                    .steps_of_mut(list)
                    .expect("the list it goes to was found")
                    .insert(place, step),
            }
            if from != to.list
                && let StepList::Loop { loop_id } = &from
                && let Some(block) = self.find_loop_mut(loop_id)
                && let Some(last) = block.steps.last().map(|step| step.id.clone())
            {
                for cond in block.conditions_mut() {
                    if cond.step_id == id {
                        cond.step_id = last.clone();
                    }
                }
            }
            EditorSelection::Step(id.to_owned())
        };
        for list in [&from, &to.list] {
            if let StepList::Loop { loop_id } = list
                && let Some(block) = self.find_loop_mut(loop_id)
            {
                show_previous_on_first_step(block);
            }
        }
        self.selected = selected;
        self.has_unsaved_changes = true;
        MoveOutcome::Moved
    }

    pub fn set_loop_name(&mut self, loop_id: &str, name: &str) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.name != name
        {
            block.name = name.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    pub fn set_loop_repeat_mode(&mut self, loop_id: &str, mode: LoopRepeatMode) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.repeat_mode != mode
        {
            block.repeat_mode = mode;
            self.has_unsaved_changes = true;
        }
    }

    pub fn set_loop_max_attempts(&mut self, loop_id: &str, max_attempts: u32) {
        let clamped = max_attempts.clamp(1, 50);
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.max_attempts != clamped
        {
            block.max_attempts = clamped;
            self.has_unsaved_changes = true;
        }
    }

    pub fn set_loop_wait_between(&mut self, loop_id: &str, wait: LoopWaitBetween) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.wait_between != wait
        {
            block.wait_between = wait;
            self.has_unsaved_changes = true;
        }
    }

    pub fn toggle_loop_pass_previous(&mut self, loop_id: &str) {
        if let Some(block) = self.find_loop_mut(loop_id) {
            block.pass_previous_outputs = !block.pass_previous_outputs;
            if let Some(first_step) = block.steps.first_mut() {
                first_step.subtitle = if block.pass_previous_outputs {
                    Some(LOOP_PREVIOUS_SUBTITLE.to_owned())
                } else {
                    None
                };
            }
            self.has_unsaved_changes = true;
        }
    }

    pub fn toggle_loop_discard_changes(&mut self, loop_id: &str) {
        if let Some(block) = self.find_loop_mut(loop_id) {
            block.discard_file_changes = !block.discard_file_changes;
            self.has_unsaved_changes = true;
        }
    }

    pub fn add_loop_exit_condition(&mut self, loop_id: &str) {
        let next_id = self.next_id_counter;
        self.next_id_counter += 1;
        if let Some(block) = self.find_loop_mut(loop_id) {
            let default_step_id = block
                .steps
                .last()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "step-1".to_owned());
            block.exit_conditions.push(LoopExitCondition {
                id: format!("cond-{next_id}"),
                step_id: default_step_id,
                field: ExitField::Status,
                operator: ExitOperator::Equals,
                expected: "ok".to_owned(),
            });
            self.has_unsaved_changes = true;
        }
    }

    pub fn remove_loop_exit_condition(&mut self, loop_id: &str, condition_id: &str) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.exit_conditions.len() > 1
        {
            let before = block.exit_conditions.len();
            block.exit_conditions.retain(|c| c.id != condition_id);
            if block.exit_conditions.len() != before {
                self.has_unsaved_changes = true;
            }
        }
    }

    pub fn update_loop_exit_condition(
        &mut self,
        loop_id: &str,
        condition_id: &str,
        step_id: Option<String>,
        field: Option<ExitField>,
        operator: Option<ExitOperator>,
        expected: Option<String>,
    ) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && let Some(cond) = block
                .exit_conditions
                .iter_mut()
                .find(|c| c.id == condition_id)
            && update_condition(cond, step_id, field, operator, expected)
        {
            self.has_unsaved_changes = true;
        }
    }

    /// Adds a stop condition to the loop `loop_id` (BRUK-226): its last step's exit code being
    /// 127, the shell's "command not found".
    pub fn add_loop_stop_condition(&mut self, loop_id: &str) {
        let next_id = self.next_id_counter;
        self.next_id_counter += 1;
        if let Some(block) = self.find_loop_mut(loop_id) {
            let default_step_id = block
                .steps
                .last()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "step-1".to_owned());
            block.stop_conditions.push(LoopExitCondition {
                id: format!("stop-{next_id}"),
                step_id: default_step_id,
                field: ExitField::ExitCode,
                operator: ExitOperator::Equals,
                expected: "127".to_owned(),
            });
            self.has_unsaved_changes = true;
        }
    }

    /// Removes a stop condition of the loop `loop_id`; unlike its exit conditions, it can be left
    /// with none, when nothing stops it early.
    pub fn remove_loop_stop_condition(&mut self, loop_id: &str, condition_id: &str) {
        if let Some(block) = self.find_loop_mut(loop_id) {
            let before = block.stop_conditions.len();
            block.stop_conditions.retain(|c| c.id != condition_id);
            if block.stop_conditions.len() != before {
                self.has_unsaved_changes = true;
            }
        }
    }

    pub fn update_loop_stop_condition(
        &mut self,
        loop_id: &str,
        condition_id: &str,
        step_id: Option<String>,
        field: Option<ExitField>,
        operator: Option<ExitOperator>,
        expected: Option<String>,
    ) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && let Some(cond) = block
                .stop_conditions
                .iter_mut()
                .find(|c| c.id == condition_id)
            && update_condition(cond, step_id, field, operator, expected)
        {
            self.has_unsaved_changes = true;
        }
    }

    /// Has one of the loop's stop conditions holding stop it (`any`), or all of them.
    pub fn set_loop_stop_any(&mut self, loop_id: &str, any: bool) {
        if let Some(block) = self.find_loop_mut(loop_id)
            && block.stop_any != any
        {
            block.stop_any = any;
            self.has_unsaved_changes = true;
        }
    }

    pub fn update_step_name(&mut self, step_id: &str, name: &str) {
        if let Some(step) = self.find_step_mut(step_id)
            && step.name != name
        {
            step.name = name.to_owned();
            self.has_unsaved_changes = true;
        }
    }

    pub fn update_step_detail(&mut self, step_id: &str, detail: &str) {
        if let Some(step) = self.find_step_mut(step_id)
            && step.detail != detail
        {
            step.detail = detail.to_owned();
            if step.kind == StepTypeKind::ShellCommand {
                step.actor_badge = shell_step_actor(detail);
            }
            self.has_unsaved_changes = true;
        }
    }

    /// Check names before collecting rows into the definition's map, where duplicates collapse.
    pub fn input_issues(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        let mut issues = Vec::new();
        for input in &self.inputs {
            if input.name.trim().is_empty() {
                issues.push("Every input must have a name.".to_owned());
            } else if !names.insert(&input.name) {
                issues.push(format!("More than one input is named '{}'.", input.name));
            }
        }
        issues
    }

    /// Validates the workflow graph and returns structured diagnostics.
    pub fn validate(&self) -> ValidationReport {
        let mut issues = self.input_issues();
        if self.workflow_name.trim().is_empty() {
            issues.push("Workflow name cannot be empty.".to_owned());
        }
        if self.total_step_count() == 0 {
            issues.push("Workflow must include at least one step.".to_owned());
        }
        for node in &self.nodes {
            match node {
                EditorNode::Step(step) => {
                    if step.name.trim().is_empty() {
                        issues.push("Every step must have a name.".to_owned());
                    }
                }
                EditorNode::Branch(block) => {
                    if block.name.trim().is_empty() {
                        issues.push("Every branch block must have a name.".to_owned());
                    }
                    if block.cases.is_empty() {
                        issues.push(format!("Branch '{}' has no cases.", block.name));
                    }
                }
                EditorNode::Parallel(block) => {
                    if block.name.trim().is_empty() {
                        issues.push("Every parallel block must have a name.".to_owned());
                    }
                    if block.lanes.is_empty() {
                        issues.push(format!("Parallel block '{}' has no lanes.", block.name));
                    }
                }
                EditorNode::Loop(block) => {
                    if block.name.trim().is_empty() {
                        issues.push("Every loop block must have a name.".to_owned());
                    }
                    if block.steps.is_empty() {
                        issues.push(format!("Loop '{}' has no inner steps.", block.name));
                    }
                    if block.max_attempts == 0 {
                        issues.push(format!(
                            "Loop '{}' must allow at least 1 attempt.",
                            block.name
                        ));
                    }
                    if block.repeat_mode == LoopRepeatMode::UntilCheckPasses
                        && block.exit_conditions.is_empty()
                    {
                        issues.push(format!(
                            "Loop '{}' requires at least one exit condition.",
                            block.name
                        ));
                    }
                }
            }
        }
        let workflow = self.to_workflow_def();
        // The editor keeps the limit it was opened with, which a file can't make 0.
        if workflow.max_concurrent_subagents == Some(0) {
            issues.push(format!(
                "The workflow's {}.",
                CatalogError::SubagentsAtOnce("0".to_owned())
            ));
        }
        issues.extend(invalid_step_ids(&workflow.nodes).into_iter().map(|id| {
            format!("Step id '{id}' can only use lowercase letters, digits, '-' and '_'.")
        }));
        issues.extend(
            workflow_shell_step_problems(&workflow, None)
                .iter()
                .map(shell_step_issue),
        );
        issues.extend(
            invalid_branch_cases(&workflow.nodes)
                .into_iter()
                .map(|(id, reason)| as_sentence(&format!("branch '{id}' {reason}"))),
        );
        issues.extend(
            invalid_parallel_blocks(&workflow.nodes)
                .into_iter()
                .map(|(id, reason)| as_sentence(&format!("parallel block '{id}' {reason}"))),
        );
        issues.extend(invalid_module_steps(&workflow.nodes).into_iter().map(|(id, uses)| {
            format!(
                "Step '{id}' uses '{uses}', which isn't a module's step type ('<module id>/<step type id>')."
            )
        }));

        let is_valid = issues.is_empty();
        let summary = if is_valid {
            let steps = self.total_step_count();
            let loops = self.loop_count();
            if loops == 1 {
                format!("Valid workflow — {steps} steps, 1 loop, all exit conditions resolved.")
            } else if loops > 1 {
                format!(
                    "Valid workflow — {steps} steps, {loops} loops, all exit conditions resolved."
                )
            } else {
                format!("Valid workflow — {steps} steps, ready to run.")
            }
        } else {
            invalid_summary(issues.len(), 0)
        };

        ValidationReport {
            is_valid,
            summary,
            issues,
            warnings: Vec::new(),
        }
    }

    /// Marks the document saved and records a snapshot in its revision history.
    pub fn mark_saved(&mut self) {
        if self.has_unsaved_changes {
            let next_version = self
                .revisions
                .first()
                .map(|r| {
                    if r.timestamp == "Unsaved" {
                        r.version
                    } else {
                        r.version + 1
                    }
                })
                .unwrap_or(1);
            if self
                .revisions
                .first()
                .is_some_and(|r| r.timestamp == "Unsaved")
            {
                self.revisions.remove(0);
            }
            self.revisions.insert(
                0,
                EditorRevision {
                    version: next_version,
                    label: format!(
                        "Saved '{}' ({} steps)",
                        self.workflow_name,
                        self.total_step_count()
                    ),
                    timestamp: "Just now".to_owned(),
                },
            );
            self.has_unsaved_changes = false;
        }
    }

    /// Converts the edited visual workflow back into `WorkflowStepGroup` previews for the
    /// Workflows overview inspector.
    pub fn to_step_groups(&self) -> Vec<WorkflowStepGroup> {
        let mut num = 1u32;
        let mut groups = Vec::new();
        for node in &self.nodes {
            match node {
                EditorNode::Step(step) => {
                    groups.push(WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: num,
                        name: step.name.clone(),
                        actor: step.actor_badge.clone(),
                    }));
                    num += 1;
                }
                EditorNode::Loop(block) => {
                    let mut child_previews = Vec::new();
                    for step in &block.steps {
                        child_previews.push(WorkflowStepPreview {
                            number: num,
                            name: step.name.clone(),
                            actor: step.actor_badge.clone(),
                        });
                        num += 1;
                    }
                    let cond_label = match block.repeat_mode {
                        LoopRepeatMode::UntilCheckPasses => "until pass",
                        LoopRepeatMode::ForEachItem => "for each",
                        LoopRepeatMode::FixedCount => "fixed",
                    };
                    groups.push(WorkflowStepGroup::Loop {
                        title: format!("{} · max {}", block.name, block.max_attempts),
                        condition_label: cond_label.to_owned(),
                        steps: child_previews,
                    });
                }
                EditorNode::Branch(block) => {
                    let mut preview = |steps: &[EditorStep]| {
                        steps
                            .iter()
                            .map(|step| {
                                let step = WorkflowStepPreview {
                                    number: num,
                                    name: step.name.clone(),
                                    actor: step.actor_badge.clone(),
                                };
                                num += 1;
                                step
                            })
                            .collect()
                    };
                    let mut cases: Vec<WorkflowCasePreview> = block
                        .cases
                        .iter()
                        .enumerate()
                        .map(|(index, case)| WorkflowCasePreview {
                            label: block.case_label(index),
                            steps: preview(&case.steps),
                        })
                        .collect();
                    if let Some(steps) = &block.else_steps {
                        cases.push(WorkflowCasePreview {
                            label: ELSE_CASE.to_owned(),
                            steps: preview(steps),
                        });
                    }
                    groups.push(WorkflowStepGroup::Branch {
                        title: block.name.clone(),
                        cases,
                    });
                }
                EditorNode::Parallel(block) => {
                    let lanes = block
                        .lanes
                        .iter()
                        .map(|lane| WorkflowCasePreview {
                            label: lane.id.clone(),
                            steps: lane
                                .steps
                                .iter()
                                .map(|step| {
                                    let step = WorkflowStepPreview {
                                        number: num,
                                        name: step.name.clone(),
                                        actor: step.actor_badge.clone(),
                                    };
                                    num += 1;
                                    step
                                })
                                .collect(),
                        })
                        .collect();
                    groups.push(WorkflowStepGroup::Parallel {
                        title: block.name.clone(),
                        lanes,
                    });
                }
            }
        }
        groups
    }

    /// Builds a [`WorkflowEditorDocument`] directly from a catalog [`WorkflowDef`].
    pub fn from_workflow_def(
        project_name: &str,
        workflow: &WorkflowDef,
        catalog: &BrukCatalog,
    ) -> Self {
        let mut nodes = Vec::new();
        let mut default_selection: Option<EditorSelection> = None;

        for node in &workflow.nodes {
            match node {
                WorkflowNodeDef::Loop(lp) => {
                    let steps: Vec<EditorStep> = lp
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(idx, child)| {
                            let mut step = editor_step_from_node(child, catalog);
                            if idx == 0 && lp.pass_previous_outputs && step.subtitle.is_none() {
                                step.subtitle = Some(LOOP_PREVIOUS_SUBTITLE.to_owned());
                            }
                            step
                        })
                        .collect();
                    let exit_conditions = lp
                        .exit_conditions
                        .iter()
                        .enumerate()
                        .map(|(idx, cond)| editor_condition(format!("cond-{}", idx + 1), cond))
                        .collect();
                    let stop_conditions = lp
                        .stop_conditions
                        .conditions()
                        .iter()
                        .enumerate()
                        .map(|(idx, cond)| editor_condition(format!("stop-{}", idx + 1), cond))
                        .collect();
                    if default_selection.is_none() {
                        default_selection = Some(EditorSelection::Loop(lp.id.clone()));
                    }
                    nodes.push(EditorNode::Loop(EditorLoopBlock {
                        id: lp.id.clone(),
                        name: lp.name.clone(),
                        repeat_mode: lp.repeat,
                        exit_conditions,
                        stop_conditions,
                        stop_any: lp.stop_conditions.is_any(),
                        max_attempts: lp.max_attempts.max(1),
                        wait_between: lp.wait_between,
                        pass_previous_outputs: lp.pass_previous_outputs,
                        discard_file_changes: lp.discard_file_changes,
                        steps,
                    }));
                }
                WorkflowNodeDef::Branch(branch) => {
                    let steps = |steps: &[WorkflowNodeDef]| -> Vec<EditorStep> {
                        steps
                            .iter()
                            .map(|child| editor_step_from_node(child, catalog))
                            .collect()
                    };
                    let mut condition = 0;
                    let cases = branch
                        .cases
                        .iter()
                        .map(|case| EditorBranchCase {
                            id: case.id.clone().unwrap_or_default(),
                            any: case.when.is_any(),
                            conditions: case
                                .when
                                .conditions()
                                .iter()
                                .map(|cond| {
                                    condition += 1;
                                    editor_condition(format!("cond-{condition}"), cond)
                                })
                                .collect(),
                            steps: steps(&case.steps),
                        })
                        .collect();
                    if default_selection.is_none() {
                        default_selection = Some(EditorSelection::Branch(branch.id.clone()));
                    }
                    nodes.push(EditorNode::Branch(EditorBranchBlock {
                        id: branch.id.clone(),
                        name: branch.name.clone(),
                        cases,
                        else_steps: branch.else_steps.as_deref().map(steps),
                    }));
                }
                WorkflowNodeDef::Parallel(block) => {
                    if default_selection.is_none() {
                        default_selection = Some(EditorSelection::Parallel(block.id.clone()));
                    }
                    nodes.push(EditorNode::Parallel(EditorParallelBlock {
                        id: block.id.clone(),
                        name: block.name.clone(),
                        join: block.join,
                        on_lane_failure: block.on_lane_failure,
                        lanes: block
                            .lanes
                            .iter()
                            .map(|lane| EditorLane {
                                id: lane.id.clone(),
                                steps: lane
                                    .steps
                                    .iter()
                                    .map(|child| editor_step_from_node(child, catalog))
                                    .collect(),
                            })
                            .collect(),
                    }));
                }
                other => {
                    let step = editor_step_from_node(other, catalog);
                    if default_selection.is_none() {
                        default_selection = Some(EditorSelection::Step(step.id.clone()));
                    }
                    nodes.push(EditorNode::Step(step));
                }
            }
        }

        let origin_path = workflow
            .origin
            .display_path("workflows", &format!("{}.yaml", workflow.id));

        let loaded_from = Some(Box::new(LoadedWorkflow {
            workflow: workflow.clone(),
            nodes: nodes.clone(),
        }));
        Self {
            project_name: project_name.to_owned(),
            workflow_id: workflow.id.clone(),
            workflow_name: workflow.name.clone(),
            description: workflow.description.clone(),
            is_draft: workflow.draft,
            origin: Some(workflow.origin.clone()),
            has_unsaved_changes: false,
            inputs: workflow.input_specs(),
            nodes,
            selected: default_selection.unwrap_or(EditorSelection::Inputs),
            revisions: vec![EditorRevision {
                version: 1,
                label: format!("Loaded from {origin_path}"),
                timestamp: workflow.origin.badge_label(),
            }],
            next_id_counter: 20,
            loaded_from,
        }
    }

    /// Converts this editor document back into a serializable [`WorkflowDef`] to save in
    /// `.agents/bruk/workflows/`, keeping the origin it was opened from so it's saved back to
    /// that file.
    ///
    /// A document opened from a workflow keeps what the editor doesn't edit (its id and
    /// subagents at once, and each step's settings the editor doesn't show), and writes back
    /// steps that weren't touched exactly as they were. A `triggers:` its file had, which does
    /// nothing, is left out.
    pub fn to_workflow_def(&self) -> WorkflowDef {
        let loaded = self.loaded_from.as_deref();
        let id = match loaded {
            Some(loaded) if loaded.workflow.id == self.workflow_id => loaded.workflow.id.clone(),
            _ => {
                let clean = slugify_kebab(&self.workflow_id);
                if clean.is_empty() {
                    slugify_kebab(&self.workflow_name)
                } else {
                    clean
                }
            }
        };
        let nodes = self
            .nodes
            .iter()
            .map(|node| match loaded {
                Some(loaded) => merge_editor_node(node, loaded),
                None => editor_node_to_workflow_node(node),
            })
            .collect();
        let inputs = self
            .inputs
            .iter()
            .map(|input| {
                // Keep existing type spellings when editing other settings.
                let ty = loaded
                    .and_then(|l| l.workflow.inputs.get(&input.name))
                    .filter(|param| param.work_kind() == input.work_kind)
                    .map_or_else(
                        || {
                            input
                                .work_kind
                                .map_or("string", |kind| kind.as_str())
                                .to_owned()
                        },
                        |param| param.r#type.clone(),
                    );
                (
                    input.name.clone(),
                    crate::InputParamDef {
                        r#type: ty,
                        required: input.required,
                        default: input.default.clone(),
                        description: input.description.clone(),
                    },
                )
            })
            .collect();
        let (max_concurrent_subagents, max_parallel_steps) = loaded
            .map(|loaded| {
                (
                    loaded.workflow.max_concurrent_subagents,
                    loaded.workflow.max_parallel_steps,
                )
            })
            .unwrap_or_default();
        WorkflowDef {
            id,
            name: self.workflow_name.clone(),
            description: self.description.clone(),
            draft: self.is_draft,
            inputs,
            nodes,
            max_concurrent_subagents,
            has_triggers: false,
            origin: self.origin.clone().unwrap_or_default(),
            max_parallel_steps,
        }
    }

    /// Appends a real composite from the catalog to the workflow spine and selects it.
    pub fn add_catalog_composite(&mut self, composite: &CompositeDef) -> String {
        let id_num = self.next_id_counter;
        self.next_id_counter += 1;
        let step_id = format!("step-{id_num}");
        self.nodes.push(EditorNode::Step(EditorStep {
            id: step_id.clone(),
            name: composite.name.clone(),
            kind: StepTypeKind::CompositeFixUntilTestsPass,
            actor_badge: format!("Composite · {}", composite.id),
            subtitle: Some(composite.origin.badge_label()),
            detail: composite.description.clone(),
            agent_ref: None,
            composite_ref: Some(composite.id.clone()),
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        }));
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        step_id
    }

    /// Appends an agent task that runs a catalog agent (one a module adds, say) to the workflow
    /// spine and selects it. The task is for the agent's provider when it's one of Bruk's own,
    /// and a Claude task otherwise, as when the agent is picked in the inspector.
    pub fn add_catalog_agent(&mut self, agent: &AgentDef, catalog: &BrukCatalog) -> String {
        let id_num = self.next_id_counter;
        self.next_id_counter += 1;
        let step_id = format!("step-{id_num}");
        let provider = catalog
            .resolve_agent(&agent.canonical_id())
            .ok()
            .and_then(|resolved| resolved.provider);
        let kind = match provider.as_ref().map(AgentProviderId::as_str) {
            Some("codex") => StepTypeKind::CodexTask,
            Some("antigravity") => StepTypeKind::AntigravityTask,
            _ => StepTypeKind::ClaudeTask,
        };
        let provider_label = provider
            .as_ref()
            .map_or_else(|| "Claude".to_owned(), ProviderLabel::label);
        self.nodes.push(EditorNode::Step(EditorStep {
            id: step_id.clone(),
            name: agent.name.clone(),
            kind,
            actor_badge: format!("{provider_label} · {}", agent.id),
            subtitle: Some(agent.origin.badge_label()),
            detail: agent.description.clone(),
            agent_ref: Some(agent.id.clone()),
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        }));
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        step_id
    }

    /// Appends a step of the step type a module contributes (`step.type`) to the workflow spine
    /// and selects it. It starts with no inputs set: the form's defaults apply until they are.
    pub fn add_module_step(&mut self, step_type: &ModuleStepType) -> String {
        let id_num = self.next_id_counter;
        self.next_id_counter += 1;
        let step_id = format!("step-{id_num}");
        self.nodes.push(EditorNode::Step(EditorStep {
            id: step_id.clone(),
            name: step_type.descriptor.title.clone(),
            kind: StepTypeKind::ModuleStep,
            actor_badge: module_step_actor(&step_type.uses),
            subtitle: None,
            detail: step_type.descriptor.subtitle.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: Some(EditorModuleStep {
                uses: step_type.uses.clone(),
                with: BTreeMap::new(),
            }),
            read_only: false,
        }));
        self.selected = EditorSelection::Step(step_id.clone());
        self.has_unsaved_changes = true;
        step_id
    }

    /// Sets the module step `step_id`'s input `input` to `value`, or clears it (`None`) so the
    /// form's default applies.
    pub fn set_module_step_input(&mut self, step_id: &str, input: &str, value: Option<Value>) {
        let Some(module) = self
            .find_step_mut(step_id)
            .and_then(|step| step.module_step.as_mut())
        else {
            return;
        };
        let changed = match value.filter(|value| !value.is_null()) {
            Some(value) => module.with.insert(input.to_owned(), value.clone()) != Some(value),
            None => module.with.remove(input).is_some(),
        };
        if changed {
            self.has_unsaved_changes = true;
        }
    }

    /// Problems with the module steps for the step types modules that are on contribute: a step
    /// whose type none of them provides, and inputs that don't fit their type.
    pub fn module_step_issues(&self, step_types: &[ModuleStepType]) -> Vec<String> {
        let mut issues = Vec::new();
        for node in &self.nodes {
            for step in node.steps() {
                let Some(module) = step.module_step.as_ref() else {
                    continue;
                };
                match step_types.iter().find(|t| t.uses == module.uses.trim()) {
                    Some(step_type) => issues.extend(
                        step_type
                            .input_problems(&module.with)
                            .into_iter()
                            .map(|problem| format!("Step '{}': {problem}.", step.name)),
                    ),
                    None => issues.push(format!(
                        "Step '{}' uses the step type '{}', which no module that is on provides.",
                        step.name, module.uses
                    )),
                }
            }
        }
        issues
    }

    /// Validate's warnings about the module steps' outputs, for the step types modules that are on
    /// contribute (BRUK-147): a `{{ steps.<id>.<name> }}` naming an output a module step's type
    /// doesn't declare reads nothing. A step whose type none of them provides is one of
    /// [`Self::module_step_issues`].
    pub fn module_step_warnings(&self, step_types: &[ModuleStepType]) -> Vec<String> {
        let declared = step_types
            .iter()
            .map(|step_type| {
                let outputs = step_type.descriptor.outputs.iter();
                (
                    step_type.uses.clone(),
                    outputs.map(|port| port.id.clone()).collect(),
                )
            })
            .collect();
        // Only the workflow's own steps are read, so it needs no composites.
        WorkflowGraph::compile(&self.to_workflow_def(), &BrukCatalog::default())
            .module_step_output_problems(&declared)
            .iter()
            .map(|problem| as_sentence(&problem.to_string()))
            .collect()
    }

    /// Assigns or clears the agent reference for an agent step.
    pub fn update_step_agent(&mut self, step_id: &str, agent_ref: Option<&str>) {
        if let Some(step) = self.find_step_mut(step_id) {
            let normalized = agent_ref
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if step.agent_ref != normalized {
                step.agent_ref = normalized.clone();
                let provider_prefix = match step.kind {
                    StepTypeKind::CodexTask => "Codex",
                    StepTypeKind::AntigravityTask => "Antigravity",
                    StepTypeKind::ClaudeTask => "Claude",
                    _ => "Agent",
                };
                step.actor_badge = match normalized {
                    Some(agent) => format!("{provider_prefix} · {agent}"),
                    None => provider_prefix.to_owned(),
                };
                self.has_unsaved_changes = true;
            }
        }
    }

    /// Updates extra step-level skills from a comma-separated input string.
    pub fn update_step_skills(&mut self, step_id: &str, raw_skills: &str) {
        if let Some(step) = self.find_step_mut(step_id) {
            let parsed: Vec<String> = raw_skills
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if step.skills != parsed {
                step.skills = parsed;
                self.has_unsaved_changes = true;
            }
        }
    }

    /// Runs structural editor validation plus catalog reference checks for agents, skills, and
    /// composites, and checks the subagents each step's agent declares (BRUK-114): one the catalog
    /// doesn't have, or whose `skills:` names a skill it doesn't have, is an issue, and one that
    /// declares subagents of its own, or asks for a model `models` says the step's agent doesn't
    /// offer, a warning. What's wrong with the agents, skills and composites the steps use, and a
    /// file that would have been one of them but doesn't load, is reported for each step that uses
    /// it too ([`BrukCatalog::used_definition_problems`], BRUK-142). What the workflow's graph finds
    /// wrong with its shape ([`WorkflowGraph::problems`], BRUK-167) is reported too: two steps with
    /// one id is an issue, and a step that never runs, a `{{ steps.<id>.<name> }}` or loop exit
    /// condition that reads nothing or may read nothing, and an agent step's `outputs`, are
    /// warnings (BRUK-147).
    pub fn validate_with_catalog(
        &self,
        catalog: &BrukCatalog,
        models: &AgentModels,
    ) -> ValidationReport {
        let mut report = self.validate();
        let workflow = self.to_workflow_def();
        let mut warnings = Vec::new();
        for node in &self.nodes {
            for step in node.steps() {
                if let Some(agent_ref) = step.agent_ref.as_deref() {
                    match catalog.resolve_agent(agent_ref) {
                        Ok(agent) => {
                            let provider = step_agent_provider(&workflow, &step.id, &agent, models);
                            for problem in
                                catalog.subagent_problems(&agent, provider.as_ref(), models)
                            {
                                let message = match &problem {
                                    SubagentProblem::Unknown { .. } => {
                                        format!("Step '{}' {problem}.", step.name)
                                    }
                                    _ => format!("Step '{}': {problem}.", step.name),
                                };
                                let list = match problem.severity() {
                                    DiagnosticSeverity::Error => &mut report.issues,
                                    DiagnosticSeverity::Warning => &mut warnings,
                                };
                                if !list.contains(&message) {
                                    list.push(message);
                                }
                            }
                        }
                        Err(err) => report.issues.push(format!("Step '{}': {err}", step.name)),
                    }
                }
                for skill_ref in &step.skills {
                    if catalog.resolve_skill(skill_ref).is_none() {
                        report.issues.push(format!(
                            "Step '{}' references unknown skill '{skill_ref}'.",
                            step.name
                        ));
                    }
                }
                if let Some(comp_ref) = step.composite_ref.as_deref()
                    && catalog.resolve_composite(comp_ref).is_none()
                {
                    report.issues.push(format!(
                        "Step '{}' references unknown composite '{comp_ref}'.",
                        step.name
                    ));
                }
            }
        }
        for problem in catalog.used_definition_problems(&workflow.nodes) {
            let message = format!("Step '{}': {}.", problem.subject, problem.message);
            let list = match problem.severity {
                DiagnosticSeverity::Error => &mut report.issues,
                DiagnosticSeverity::Warning => &mut warnings,
            };
            if !list.contains(&message) {
                list.push(message);
            }
        }
        // `validate` already read the shell steps on their own; add what the composites they use
        // pass on.
        for problem in workflow_shell_step_problems(&workflow, Some(catalog)) {
            let issue = shell_step_issue(&problem);
            if !report.issues.contains(&issue) {
                report.issues.push(issue);
            }
        }
        // A step that reads an input the workflow doesn't declare reads nothing: inputs are what
        // a run is given, by Run… or by intake for an issue.
        for reference in workflow.undeclared_input_references() {
            let mut issue = as_sentence(&reference.to_string());
            if let Some((name, _)) = reference
                .expression
                .strip_prefix("inputs.")
                .and_then(|key| key.split_once('.'))
                && let Some(kind) = workflow
                    .inputs
                    .get(name)
                    .and_then(crate::InputParamDef::work_kind)
            {
                let fields = match kind {
                    factory_types::WorkKind::Issue => crate::ISSUE_INPUT_FIELDS,
                    factory_types::WorkKind::PullRequest => crate::PULL_REQUEST_INPUT_FIELDS,
                };
                issue.push_str(&format!(
                    " Available fields for '{}': {}.",
                    name,
                    fields.join(", ")
                ));
            }
            if !report.issues.contains(&issue) {
                report.issues.push(issue);
            }
        }
        // What's wrong with the workflow's shape, as its graph finds it (BRUK-167): two steps with
        // one id, steps that never run, and a step output read where it gives nothing or may give
        // nothing, or an agent step's `outputs`, which does nothing (BRUK-147). `validate` has said
        // which ids aren't identifiers, and a composite that uses itself is among the problems of
        // the composites the steps use, above. The module steps' outputs are checked once the host
        // has said which step types are on ([`Self::module_step_warnings`]).
        for problem in WorkflowGraph::compile(&workflow, catalog).problems() {
            if matches!(
                problem,
                GraphProblem::InvalidStepId { .. } | GraphProblem::CompositeCycle { .. }
            ) {
                continue;
            }
            let message = as_sentence(&problem.to_string());
            let list = match problem.severity() {
                DiagnosticSeverity::Error => &mut report.issues,
                DiagnosticSeverity::Warning => &mut warnings,
            };
            if !list.contains(&message) {
                list.push(message);
            }
        }
        if self
            .loaded_from
            .as_deref()
            .is_some_and(|loaded| loaded.workflow.has_triggers)
        {
            warnings.push(TRIGGERS_DO_NOTHING.to_owned());
        }
        report.is_valid = report.issues.is_empty();
        report.warnings = warnings;
        if !report.is_valid {
            report.summary = invalid_summary(report.issues.len(), report.warnings.len());
        } else if !report.warnings.is_empty() {
            report.summary = valid_summary_with_warnings(&report.summary, report.warnings.len());
        }
        report
    }

    /// Validate's warning about the repository's own Claude hooks (BRUK-155), which the Claude
    /// steps that aren't read-only run outside the command sandbox, and which can approve tool
    /// calls without asking Bruk ([`claude_hook_warning`](crate::claude_hook_warning)): `hooks`
    /// are those of the project's checkout, `models` names its default agent, and
    /// `default_sandbox` is its sandbox mode.
    pub fn repository_hook_warning(
        &self,
        catalog: &BrukCatalog,
        models: &AgentModels,
        default_sandbox: factory_types::ProjectSandboxMode,
        hooks: &crate::ClaudeRepositoryHooks,
    ) -> Option<String> {
        crate::claude_hook_warning(
            &self.to_workflow_def(),
            catalog,
            models,
            default_sandbox,
            hooks,
        )
    }

    /// Validate's warning about the repository's own Claude deny rules that cover Bruk's own tools
    /// (BRUK-156), which keep the Claude steps whose agents declare subagents from them
    /// ([`claude_bruk_denial_warning`](crate::claude_bruk_denial_warning)): `denials` are those of
    /// the project's checkout, and `models` names its default agent.
    pub fn repository_deny_warning(
        &self,
        catalog: &BrukCatalog,
        models: &AgentModels,
        denials: &crate::ClaudeBrukDenials,
    ) -> Option<String> {
        crate::claude_bruk_denial_warning(&self.to_workflow_def(), catalog, models, denials)
    }
}

/// The agent the step `step_id` of `workflow` runs on, and so its subagents: the step's own, else
/// its agent definition's (`agent`), else the project's default (`models`), when there is one.
fn step_agent_provider(
    workflow: &WorkflowDef,
    step_id: &str,
    agent: &ResolvedAgent,
    models: &AgentModels,
) -> Option<AgentProviderId> {
    let own = match find_workflow_node(&workflow.nodes, step_id) {
        Some(WorkflowNodeDef::AgentTask(step)) => step.provider.clone(),
        _ => None,
    };
    own.or_else(|| agent.provider.clone())
        .or_else(|| models.default_provider.clone())
}

/// A workflow's inputs as the top of the editor's canvas lists them: `inputs: issue (issue,
/// required) · test_command (text, default "cargo test")`, or `No inputs`.
pub fn inputs_summary(inputs: &[WorkflowInputSpec]) -> String {
    if inputs.is_empty() {
        return "No inputs".to_owned();
    }
    let described: Vec<String> = inputs
        .iter()
        .map(|input| {
            let kind = input.type_label();
            match (&input.default, input.required) {
                (Some(default), _) => format!("{} ({kind}, default \"{default}\")", input.name),
                (None, true) => format!("{} ({kind}, required)", input.name),
                (None, false) => format!("{} ({kind})", input.name),
            }
        })
        .collect();
    format!("inputs: {}", described.join(" · "))
}

/// A shell step problem as a sentence in the validation report.
fn shell_step_issue(problem: &ShellStepProblem) -> String {
    as_sentence(&problem.to_string())
}

/// `message` as a sentence in the validation report: capitalized, ending in a full stop.
fn as_sentence(message: &str) -> String {
    let message = message.to_owned();
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => message,
    }
}

fn editor_step_from_node(node: &WorkflowNodeDef, catalog: &BrukCatalog) -> EditorStep {
    match node {
        WorkflowNodeDef::AgentTask(step) => {
            let resolved_provider = step.provider.clone().or_else(|| {
                step.agent
                    .as_deref()
                    .and_then(|a| catalog.resolve_agent(a).ok())
                    .and_then(|r| r.provider)
            });
            // The palette has a task for each of Bruk's own agents; a step for another module's
            // agent shows as a Claude task, and keeps its agent while its kind isn't changed.
            let kind = match resolved_provider.as_ref().map(AgentProviderId::as_str) {
                Some("codex") => StepTypeKind::CodexTask,
                Some("antigravity") => StepTypeKind::AntigravityTask,
                _ => StepTypeKind::ClaudeTask,
            };
            let provider_label = resolved_provider
                .as_ref()
                .map_or_else(|| "Claude".to_owned(), ProviderLabel::label);
            let actor_badge = match step.agent.as_deref() {
                Some(agent) => format!("{provider_label} · {agent}"),
                None => provider_label.to_owned(),
            };
            let subtitle = if !step.skills.is_empty() {
                Some(format!("skills: {}", step.skills.join(", ")))
            } else {
                None
            };
            EditorStep {
                id: step.id.clone(),
                name: step.name.clone(),
                kind,
                actor_badge,
                subtitle,
                detail: step.prompt.clone(),
                agent_ref: step.agent.clone(),
                composite_ref: None,
                skills: step.skills.clone(),
                mcp: step.mcp.clone(),
                module_step: None,
                read_only: false,
            }
        }
        WorkflowNodeDef::ShellCommand(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::ShellCommand,
            actor_badge: shell_step_actor(&step.command),
            subtitle: None,
            detail: step.command.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: !step.writes(),
        },
        WorkflowNodeDef::ApprovalGate(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::ApprovalGate,
            actor_badge: "You".to_owned(),
            subtitle: None,
            detail: step.prompt.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        WorkflowNodeDef::Composite(step) => {
            let comp = catalog.resolve_composite(&step.uses);
            let kind = match step.uses.as_str() {
                "review-and-open-pr" | "builtin/review-and-open-pr" => {
                    StepTypeKind::CompositeReviewAndOpenPr
                }
                _ => StepTypeKind::CompositeFixUntilTestsPass,
            };
            EditorStep {
                id: step.id.clone(),
                name: step.name.clone(),
                kind,
                actor_badge: format!("Composite · {}", step.uses),
                subtitle: comp.map(|c| c.origin.badge_label()),
                detail: comp
                    .map(|c| c.description.clone())
                    .unwrap_or_else(|| format!("Uses composite '{}'", step.uses)),
                agent_ref: None,
                composite_ref: Some(step.uses.clone()),
                skills: Vec::new(),
                mcp: Vec::new(),
                module_step: None,
                read_only: false,
            }
        }
        WorkflowNodeDef::CommentOnIssue(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::CommentOnIssue,
            actor_badge: "Issue source".to_owned(),
            subtitle: None,
            detail: step.body.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        WorkflowNodeDef::SetIssueStatus(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::SetIssueStatus,
            actor_badge: "Issue source".to_owned(),
            subtitle: None,
            detail: step.add_labels.join(", "),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        WorkflowNodeDef::OpenPullRequest(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::CompositeReviewAndOpenPr,
            actor_badge: "GitHub PR".to_owned(),
            subtitle: None,
            detail: step.title.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        WorkflowNodeDef::Fail(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::Fail,
            actor_badge: "Fail".to_owned(),
            subtitle: None,
            detail: step.message.clone(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        WorkflowNodeDef::ModuleStep(step) => EditorStep {
            id: step.id.clone(),
            name: step.name.clone(),
            kind: StepTypeKind::ModuleStep,
            actor_badge: module_step_actor(&step.uses),
            subtitle: None,
            detail: String::new(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: Some(EditorModuleStep {
                uses: step.uses.clone(),
                with: step.with.clone(),
            }),
            read_only: false,
        },
        WorkflowNodeDef::Loop(lp) => EditorStep {
            id: lp.id.clone(),
            name: lp.name.clone(),
            kind: StepTypeKind::Loop,
            actor_badge: "Loop".to_owned(),
            subtitle: None,
            detail: String::new(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        // A branch inside a block shows as a step, kept as it is when saved.
        WorkflowNodeDef::Branch(branch) => EditorStep {
            id: branch.id.clone(),
            name: branch.name.clone(),
            kind: StepTypeKind::Branch,
            actor_badge: "Branch".to_owned(),
            subtitle: None,
            detail: String::new(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
        // So does a parallel block (BRUK-175).
        WorkflowNodeDef::Parallel(block) => EditorStep {
            id: block.id.clone(),
            name: block.name.clone(),
            kind: StepTypeKind::Parallel,
            actor_badge: "Parallel".to_owned(),
            subtitle: None,
            detail: String::new(),
            agent_ref: None,
            composite_ref: None,
            skills: Vec::new(),
            mcp: Vec::new(),
            module_step: None,
            read_only: false,
        },
    }
}

/// `cond`, a loop's exit condition or a branch's, as the editor edits it, with the editor's `id`.
fn editor_condition(id: String, cond: &ConditionDef) -> LoopExitCondition {
    LoopExitCondition {
        id,
        step_id: cond.step.clone(),
        field: cond.field.clone(),
        operator: cond.operator,
        expected: cond.expected.clone(),
    }
}

/// Sets what of `cond` is given; whether that changed it.
fn update_condition(
    cond: &mut LoopExitCondition,
    step_id: Option<String>,
    field: Option<ExitField>,
    operator: Option<ExitOperator>,
    expected: Option<String>,
) -> bool {
    let mut changed = false;
    if let Some(sid) = step_id
        && cond.step_id != sid
    {
        cond.step_id = sid;
        changed = true;
    }
    if let Some(f) = field
        && cond.field != f
    {
        cond.field = f;
        changed = true;
    }
    if let Some(op) = operator
        && cond.operator != op
    {
        cond.operator = op;
        changed = true;
    }
    if let Some(exp) = expected
        && cond.expected != exp
    {
        cond.expected = exp;
        changed = true;
    }
    changed
}

/// `cond` as the workflow it saves to writes it.
fn condition_def(cond: &LoopExitCondition) -> ConditionDef {
    ConditionDef {
        step: cond.step_id.clone(),
        field: cond.field.clone(),
        operator: cond.operator,
        expected: cond.expected.clone(),
    }
}

/// What selecting `node` on the canvas selects.
fn node_selection(node: &EditorNode) -> EditorSelection {
    match node {
        EditorNode::Step(step) => EditorSelection::Step(step.id.clone()),
        EditorNode::Loop(block) => EditorSelection::Loop(block.id.clone()),
        EditorNode::Branch(block) => EditorSelection::Branch(block.id.clone()),
        EditorNode::Parallel(block) => EditorSelection::Parallel(block.id.clone()),
    }
}

/// Has the loop's first step, and only it, say it reads the previous attempt's outputs while the
/// loop passes them on, as opening the workflow has it: on a first step that says nothing else.
fn show_previous_on_first_step(block: &mut EditorLoopBlock) {
    let pass = block.pass_previous_outputs;
    for (at, step) in block.steps.iter_mut().enumerate() {
        let says_it = step.subtitle.as_deref() == Some(LOOP_PREVIOUS_SUBTITLE);
        if at == 0 && pass && step.subtitle.is_none() {
            step.subtitle = Some(LOOP_PREVIOUS_SUBTITLE.to_owned());
        } else if says_it && (at > 0 || !pass) {
            step.subtitle = None;
        }
    }
}

/// Whether the editor's steps `a` and `b` save the same: the subtitle a card shows under a step's
/// name isn't saved.
fn saves_alike(a: &EditorStep, b: &EditorStep) -> bool {
    a == b
        || EditorStep {
            subtitle: None,
            ..a.clone()
        } == EditorStep {
            subtitle: None,
            ..b.clone()
        }
}

fn editor_node_id(node: &EditorNode) -> &str {
    match node {
        EditorNode::Step(step) => &step.id,
        EditorNode::Loop(lp) => &lp.id,
        EditorNode::Branch(branch) => &branch.id,
        EditorNode::Parallel(block) => &block.id,
    }
}

/// The node with `id` in `nodes`, looking inside loops and branches too.
fn find_workflow_node<'a>(nodes: &'a [WorkflowNodeDef], id: &str) -> Option<&'a WorkflowNodeDef> {
    nodes.iter().find_map(|node| {
        if node.id() == id {
            return Some(node);
        }
        node.inner_step_lists()
            .into_iter()
            .find_map(|list| find_workflow_node(list, id))
    })
}

/// The editor step with `id` in `nodes`, looking inside loops and branches too.
fn find_editor_step<'a>(nodes: &'a [EditorNode], id: &str) -> Option<&'a EditorStep> {
    nodes
        .iter()
        .flat_map(EditorNode::steps)
        .find(|step| step.id == id)
}

fn rename_workflow_node(node: &mut WorkflowNodeDef, name: &str) {
    let slot = match node {
        WorkflowNodeDef::AgentTask(s) => &mut s.name,
        WorkflowNodeDef::ShellCommand(s) => &mut s.name,
        WorkflowNodeDef::ApprovalGate(s) => &mut s.name,
        WorkflowNodeDef::Composite(s) => &mut s.name,
        WorkflowNodeDef::Loop(s) => &mut s.name,
        WorkflowNodeDef::CommentOnIssue(s) => &mut s.name,
        WorkflowNodeDef::SetIssueStatus(s) => &mut s.name,
        WorkflowNodeDef::OpenPullRequest(s) => &mut s.name,
        WorkflowNodeDef::Fail(s) => &mut s.name,
        WorkflowNodeDef::ModuleStep(s) => &mut s.name,
        WorkflowNodeDef::Branch(s) => &mut s.name,
        WorkflowNodeDef::Parallel(s) => &mut s.name,
    };
    *slot = name.to_owned();
}

/// Converts an editor node back into a workflow node, starting from the node with the same id in
/// the workflow the document was opened from: an untouched node is written back as it was, and
/// an edited one keeps the settings the editor doesn't show, its `on_failure:` and a parallel
/// block's `pick:` (BRUK-178) and `on_merge_conflict:` (BRUK-177) among them.
fn merge_editor_node(node: &EditorNode, loaded: &LoadedWorkflow) -> WorkflowNodeDef {
    let id = editor_node_id(node);
    let original = loaded
        .nodes
        .iter()
        .find(|original| editor_node_id(original) == id);
    let source = find_workflow_node(&loaded.workflow.nodes, id);
    match (node, source) {
        (_, Some(source)) if original == Some(node) => source.clone(),
        (EditorNode::Loop(lp), Some(WorkflowNodeDef::Loop(source_loop))) => {
            let WorkflowNodeDef::Loop(mut merged) = editor_node_to_workflow_node(node) else {
                unreachable!("an editor loop converts to a loop");
            };
            merged.on_failure.clone_from(&source_loop.on_failure);
            merged.steps = lp
                .steps
                .iter()
                .map(|step| merge_editor_step(step, loaded))
                .collect();
            WorkflowNodeDef::Loop(merged)
        }
        (EditorNode::Branch(branch), Some(WorkflowNodeDef::Branch(source_branch))) => {
            let WorkflowNodeDef::Branch(mut merged) = editor_node_to_workflow_node(node) else {
                unreachable!("an editor branch converts to a branch");
            };
            merged.on_failure.clone_from(&source_branch.on_failure);
            let merge = |steps: &[EditorStep]| -> Vec<WorkflowNodeDef> {
                steps
                    .iter()
                    .map(|step| merge_editor_step(step, loaded))
                    .collect()
            };
            for (case, edited) in merged.cases.iter_mut().zip(&branch.cases) {
                case.steps = merge(&edited.steps);
            }
            merged.else_steps = branch.else_steps.as_deref().map(merge);
            WorkflowNodeDef::Branch(merged)
        }
        (EditorNode::Parallel(block), Some(WorkflowNodeDef::Parallel(source_block))) => {
            let WorkflowNodeDef::Parallel(mut merged) = editor_node_to_workflow_node(node) else {
                unreachable!("an editor parallel block converts to a parallel block");
            };
            merged.on_failure.clone_from(&source_block.on_failure);
            merged.pick.clone_from(&source_block.pick);
            merged
                .on_merge_conflict
                .clone_from(&source_block.on_merge_conflict);
            for (lane, edited) in merged.lanes.iter_mut().zip(&block.lanes) {
                lane.steps = edited
                    .steps
                    .iter()
                    .map(|step| merge_editor_step(step, loaded))
                    .collect();
            }
            WorkflowNodeDef::Parallel(merged)
        }
        (EditorNode::Step(step), _) => merge_editor_step(step, loaded),
        (EditorNode::Loop(_) | EditorNode::Branch(_) | EditorNode::Parallel(_), _) => {
            editor_node_to_workflow_node(node)
        }
    }
}

fn merge_editor_step(step: &EditorStep, loaded: &LoadedWorkflow) -> WorkflowNodeDef {
    let Some(source) = find_workflow_node(&loaded.workflow.nodes, &step.id) else {
        return editor_step_to_workflow_node(step);
    };
    let original = find_editor_step(&loaded.nodes, &step.id);
    if original.is_some_and(|original| saves_alike(original, step)) {
        return source.clone();
    }
    // The editor shows a loop or a branch inside a block as a single step; keep it, under its
    // new name.
    if (step.kind == StepTypeKind::Loop && matches!(source, WorkflowNodeDef::Loop(_)))
        || (step.kind == StepTypeKind::Branch && matches!(source, WorkflowNodeDef::Branch(_)))
        || (step.kind == StepTypeKind::Parallel && matches!(source, WorkflowNodeDef::Parallel(_)))
    {
        let mut kept = source.clone();
        rename_workflow_node(&mut kept, &step.name);
        return kept;
    }
    let kind_unchanged = original.is_some_and(|original| original.kind == step.kind);
    let mut converted = editor_step_to_workflow_node(step);
    *converted.on_failure_mut() = source.on_failure().cloned();
    match (&mut converted, source) {
        (WorkflowNodeDef::AgentTask(new), WorkflowNodeDef::AgentTask(old)) => {
            new.model = old.model.clone();
            new.inputs = old.inputs.clone();
            new.outputs = old.outputs.clone();
            if kind_unchanged {
                new.provider = old.provider.clone();
            }
        }
        (WorkflowNodeDef::Composite(new), WorkflowNodeDef::Composite(old))
            if new.uses == old.uses =>
        {
            new.with = old.with.clone();
        }
        (WorkflowNodeDef::ShellCommand(new), WorkflowNodeDef::ShellCommand(old)) => {
            new.env = old.env.clone();
        }
        (WorkflowNodeDef::SetIssueStatus(new), WorkflowNodeDef::SetIssueStatus(old)) => {
            new.remove_labels = old.remove_labels.clone();
            new.status = old.status.clone();
        }
        (WorkflowNodeDef::OpenPullRequest(new), WorkflowNodeDef::OpenPullRequest(old)) => {
            new.body = old.body.clone();
            new.draft = old.draft;
        }
        (WorkflowNodeDef::ApprovalGate(new), WorkflowNodeDef::ApprovalGate(old)) => {
            new.choices = old.choices.clone();
        }
        _ => {}
    }
    converted
}

fn editor_node_to_workflow_node(node: &EditorNode) -> WorkflowNodeDef {
    match node {
        EditorNode::Step(step) => editor_step_to_workflow_node(step),
        EditorNode::Loop(lp) => WorkflowNodeDef::Loop(LoopNodeDef {
            id: lp.id.clone(),
            name: lp.name.clone(),
            repeat: lp.repeat_mode,
            max_attempts: lp.max_attempts.max(1),
            wait_between: lp.wait_between,
            pass_previous_outputs: lp.pass_previous_outputs,
            discard_file_changes: lp.discard_file_changes,
            exit_conditions: lp.exit_conditions.iter().map(condition_def).collect(),
            stop_conditions: lp.stop_when(),
            steps: lp.steps.iter().map(editor_step_to_workflow_node).collect(),
            on_failure: None,
        }),
        EditorNode::Branch(branch) => {
            let steps = |steps: &[EditorStep]| -> Vec<WorkflowNodeDef> {
                steps.iter().map(editor_step_to_workflow_node).collect()
            };
            WorkflowNodeDef::Branch(BranchNodeDef {
                id: branch.id.clone(),
                name: branch.name.clone(),
                cases: branch
                    .cases
                    .iter()
                    .map(|case| {
                        let conditions = case.conditions.iter().map(condition_def).collect();
                        let id = case.id.trim();
                        BranchCaseDef {
                            id: (!id.is_empty()).then(|| id.to_owned()),
                            when: if case.any {
                                CaseWhen::Any(conditions)
                            } else {
                                CaseWhen::All(conditions)
                            },
                            steps: steps(&case.steps),
                        }
                    })
                    .collect(),
                else_steps: branch.else_steps.as_deref().map(steps),
                on_failure: None,
            })
        }
        EditorNode::Parallel(block) => WorkflowNodeDef::Parallel(ParallelNodeDef {
            id: block.id.clone(),
            name: block.name.clone(),
            join: block.join,
            on_lane_failure: block.on_lane_failure,
            lanes: block
                .lanes
                .iter()
                .map(|lane| LaneDef {
                    id: lane.id.trim().to_owned(),
                    steps: lane
                        .steps
                        .iter()
                        .map(editor_step_to_workflow_node)
                        .collect(),
                })
                .collect(),
            pick: Vec::new(),
            on_merge_conflict: Vec::new(),
            on_failure: None,
        }),
    }
}

fn editor_step_to_workflow_node(step: &EditorStep) -> WorkflowNodeDef {
    if let Some(comp_ref) = step.composite_ref.as_deref() {
        return WorkflowNodeDef::Composite(CompositeStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            uses: comp_ref.to_owned(),
            with: BTreeMap::new(),
            on_failure: None,
        });
    }
    match step.kind {
        StepTypeKind::ClaudeTask => WorkflowNodeDef::AgentTask(AgentTaskStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            agent: step.agent_ref.clone(),
            provider: Some(AgentProviderId::from_static("claude")),
            model: None,
            skills: step.skills.clone(),
            prompt: step.detail.clone(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: step.mcp.clone(),
            on_failure: None,
        }),
        StepTypeKind::CodexTask => WorkflowNodeDef::AgentTask(AgentTaskStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            agent: step.agent_ref.clone(),
            provider: Some(AgentProviderId::from_static("codex")),
            model: None,
            skills: step.skills.clone(),
            prompt: step.detail.clone(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: step.mcp.clone(),
            on_failure: None,
        }),
        StepTypeKind::AntigravityTask => WorkflowNodeDef::AgentTask(AgentTaskStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            agent: step.agent_ref.clone(),
            provider: Some(AgentProviderId::from_static("antigravity")),
            model: None,
            skills: step.skills.clone(),
            prompt: step.detail.clone(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: step.mcp.clone(),
            on_failure: None,
        }),
        StepTypeKind::ShellCommand => WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            command: step.detail.clone(),
            env: BTreeMap::new(),
            on_failure: None,
            writes: step.read_only.then_some(false),
        }),
        StepTypeKind::ApprovalGate => WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            prompt: step.detail.clone(),
            choices: GateChoices::default(),
            on_failure: None,
        }),
        StepTypeKind::CommentOnIssue => WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            body: step.detail.clone(),
            on_failure: None,
        }),
        StepTypeKind::ModuleStep => {
            let module = step.module_step.clone();
            WorkflowNodeDef::ModuleStep(ModuleStepDef {
                id: step.id.clone(),
                name: step.name.clone(),
                uses: module
                    .as_ref()
                    .map(|module| module.uses.clone())
                    .unwrap_or_default(),
                with: module.map(|module| module.with).unwrap_or_default(),
                on_failure: None,
            })
        }
        StepTypeKind::SetIssueStatus => WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            add_labels: step
                .detail
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            remove_labels: Vec::new(),
            status: None,
            on_failure: None,
        }),
        StepTypeKind::Fail => WorkflowNodeDef::Fail(FailStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            message: step.detail.clone(),
            on_failure: None,
        }),
        StepTypeKind::CompositeFixUntilTestsPass => WorkflowNodeDef::Composite(CompositeStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            uses: "fix-until-tests-pass".to_owned(),
            with: BTreeMap::new(),
            on_failure: None,
        }),
        StepTypeKind::CompositeReviewAndOpenPr => {
            if step.actor_badge == "GitHub PR" {
                WorkflowNodeDef::OpenPullRequest(OpenPullRequestStepDef {
                    id: step.id.clone(),
                    name: step.name.clone(),
                    title: step.detail.clone(),
                    body: String::new(),
                    draft: None,
                    on_failure: None,
                })
            } else {
                WorkflowNodeDef::Composite(CompositeStepDef {
                    id: step.id.clone(),
                    name: step.name.clone(),
                    uses: "review-and-open-pr".to_owned(),
                    with: BTreeMap::new(),
                    on_failure: None,
                })
            }
        }
        StepTypeKind::Loop => WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: step.id.clone(),
            name: step.name.clone(),
            command: step.detail.clone(),
            env: BTreeMap::new(),
            on_failure: None,
            writes: None,
        }),
        // A branch shown as a step keeps what it was when saved; one that wasn't is a branch with
        // one case and no steps, which does nothing.
        StepTypeKind::Branch => WorkflowNodeDef::Branch(BranchNodeDef {
            id: step.id.clone(),
            name: step.name.clone(),
            cases: vec![BranchCaseDef::default()],
            else_steps: None,
            on_failure: None,
        }),
        // So does a parallel block (BRUK-175): one that wasn't is a block with one lane and no
        // steps, which does nothing.
        StepTypeKind::Parallel => WorkflowNodeDef::Parallel(ParallelNodeDef {
            id: step.id.clone(),
            name: step.name.clone(),
            join: JoinMode::All,
            on_lane_failure: None,
            lanes: vec![LaneDef {
                id: "lane-1".to_owned(),
                steps: Vec::new(),
            }],
            pick: Vec::new(),
            on_merge_conflict: Vec::new(),
            on_failure: None,
        }),
    }
}

/// A new step of `kind` with `id`, as the palette adds it.
fn palette_step(id: String, kind: StepTypeKind) -> EditorStep {
    EditorStep {
        id,
        name: kind.title().to_owned(),
        kind,
        actor_badge: kind.default_actor_badge().to_owned(),
        subtitle: None,
        detail: kind.subtitle().to_owned(),
        agent_ref: None,
        composite_ref: None,
        skills: Vec::new(),
        mcp: Vec::new(),
        module_step: None,
        read_only: false,
    }
}

fn infer_step_kind(actor: &str, name: &str) -> StepTypeKind {
    let actor_lower = actor.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    if actor_lower.contains("codex") {
        StepTypeKind::CodexTask
    } else if actor_lower.contains("antigravity") {
        StepTypeKind::AntigravityTask
    } else if actor_lower.contains("claude") {
        StepTypeKind::ClaudeTask
    } else if actor_lower.contains("shell") {
        StepTypeKind::ShellCommand
    } else if actor_lower == "you"
        || name_lower.contains("review gate")
        || name_lower.contains("approval")
    {
        StepTypeKind::ApprovalGate
    } else if actor_lower.contains("issue") {
        if name_lower.contains("status") || name_lower.contains("label") {
            StepTypeKind::SetIssueStatus
        } else {
            StepTypeKind::CommentOnIssue
        }
    } else {
        StepTypeKind::ClaudeTask
    }
}

fn slugify_identifier(input: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_end_matches('_');
    if trimmed.is_empty() {
        "step".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn slugify_kebab(input: &str) -> String {
    slugify_identifier(input).replace('_', "-")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::definitions::InputParamDef;
    use crate::workflows_overview::ProjectWorkflowsOverview;

    #[test]
    fn opening_and_saving_a_builtin_workflow_changes_nothing() {
        let catalog = BrukCatalog::builtin_only();
        let workflows = catalog.effective_workflows();
        assert!(!workflows.is_empty());
        for workflow in workflows {
            let doc = WorkflowEditorDocument::from_workflow_def("app", workflow, &catalog);
            assert_eq!(&doc.to_workflow_def(), workflow, "{}", workflow.id);
        }
    }

    #[test]
    fn saving_an_edited_workflow_keeps_what_the_editor_does_not_edit() {
        let catalog = BrukCatalog::builtin_only();
        let original = catalog
            .resolve_workflow_by_id_or_name("fix-issue")
            .unwrap()
            .clone();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        for node in &mut doc.nodes {
            if let EditorNode::Step(step) = node {
                step.name = format!("{} (edited)", step.name);
                if step.id == "read_plan" {
                    step.detail = "Plan it.".to_owned();
                }
            }
        }

        let saved = doc.to_workflow_def();
        assert_eq!(saved.id, original.id);
        assert_eq!(saved.inputs, original.inputs);
        let composites: Vec<&CompositeStepDef> = saved
            .nodes
            .iter()
            .filter_map(|node| match node {
                WorkflowNodeDef::Composite(c) => Some(c),
                _ => None,
            })
            .collect();
        let fix_loop = composites.iter().find(|c| c.id == "fix_loop").unwrap();
        assert_eq!(fix_loop.name, "Fix until tests pass (edited)");
        assert_eq!(
            fix_loop.with.get("plan").map(String::as_str),
            Some("{{ steps.read_plan.output }}")
        );
        let Some(WorkflowNodeDef::AgentTask(plan)) =
            saved.nodes.iter().find(|node| node.id() == "read_plan")
        else {
            panic!("read_plan should stay an agent step");
        };
        let Some(WorkflowNodeDef::AgentTask(original_plan)) =
            original.nodes.iter().find(|node| node.id() == "read_plan")
        else {
            unreachable!();
        };
        assert_eq!(plan.prompt, "Plan it.");
        assert_eq!(plan.provider, original_plan.provider);
        assert_eq!(plan.model, original_plan.model);
    }

    fn shell_workflow(nodes: Vec<WorkflowNodeDef>) -> WorkflowDef {
        WorkflowDef {
            id: "shell".to_owned(),
            name: "Shell".to_owned(),
            description: String::new(),
            draft: false,
            // What a person typed: the shell steps take it only through env.
            inputs: BTreeMap::from([(
                "prompt".to_owned(),
                InputParamDef {
                    r#type: "string".to_owned(),
                    required: false,
                    default: None,
                    description: String::new(),
                },
            )]),
            nodes,
            max_concurrent_subagents: None,
            has_triggers: false,
            origin: DefinitionOrigin::BuiltIn,
            max_parallel_steps: None,
        }
    }

    #[test]
    fn editing_a_shell_command_keeps_its_env() {
        let catalog = BrukCatalog::builtin_only();
        let env = BTreeMap::from([("PROMPT".to_owned(), "{{ inputs.prompt }}".to_owned())]);
        let original = shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "run".to_owned(),
            name: "Run".to_owned(),
            command: "printf '%s' \"$PROMPT\"".to_owned(),
            env: env.clone(),
            on_failure: None,
            writes: None,
        })]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        doc.update_step_detail("run", "printf '%s\\n' \"$PROMPT\"");

        let WorkflowNodeDef::ShellCommand(step) = &doc.to_workflow_def().nodes[0] else {
            panic!("run should stay a shell step");
        };
        assert_eq!(step.command, "printf '%s\\n' \"$PROMPT\"");
        assert_eq!(step.env, env);
    }

    /// A shell step's card names a long or multi-line command by one short line of it, opened
    /// and as it's edited, while the step keeps the whole command.
    #[test]
    fn a_shell_steps_card_names_its_command_on_one_short_line() {
        let catalog = BrukCatalog::builtin_only();
        let script = "set -e\nnpm ci\nnpm test\n";
        let original = shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "run".to_owned(),
            name: "Run".to_owned(),
            command: script.to_owned(),
            env: BTreeMap::new(),
            on_failure: None,
            writes: None,
        })]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        let badge =
            |doc: &WorkflowEditorDocument| doc.find_step("run").unwrap().actor_badge.clone();
        assert_eq!(badge(&doc), "Shell · set -e…");

        let long = "pnpm exec playwright test --project=chromium --reporter=line --retries=2";
        doc.update_step_detail("run", long);
        assert_eq!(
            badge(&doc),
            "Shell · pnpm exec playwright test --project=chromi…"
        );
        doc.update_step_detail("run", "  ");
        assert_eq!(badge(&doc), "Shell");
        doc.update_step_detail("run", script);
        let WorkflowNodeDef::ShellCommand(step) = &doc.to_workflow_def().nodes[0] else {
            panic!("run should stay a shell step");
        };
        assert_eq!(step.command, script);
    }

    /// The editor doesn't show a gate's own choices (BRUK-171), so editing the gate keeps them.
    #[test]
    fn editing_an_approval_gate_keeps_its_choices() {
        let catalog = BrukCatalog::builtin_only();
        let choices = vec![
            factory_types::GateChoice {
                id: "agent".to_owned(),
                label: "Send to an agent".to_owned(),
                files: Vec::new(),
            },
            factory_types::GateChoice {
                id: "myself".to_owned(),
                label: "I'll resolve it".to_owned(),
                files: Vec::new(),
            },
        ];
        let original = shell_workflow(vec![WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
            id: "decide".to_owned(),
            name: "Decide".to_owned(),
            prompt: "What now?".to_owned(),
            choices: choices.clone().into(),
            on_failure: None,
        })]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        doc.update_step_detail("decide", "The lanes conflict. What now?");

        let WorkflowNodeDef::ApprovalGate(gate) = &doc.to_workflow_def().nodes[0] else {
            panic!("decide should stay a gate");
        };
        assert_eq!(gate.prompt, "The lanes conflict. What now?");
        assert_eq!(gate.choices.listed(), choices);
    }

    const BRANCHING: &str = "id: wf
name: Wf
steps:
  - { kind: module_step, id: check, name: Check, uses: acme.ci/check }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: green
        when:
          - { step: check, field: verdict, operator: equals, expected: pass }
        steps:
          - kind: shell_command
            id: ship
            name: Ship
            command: make ship
            env: { MODE: ci }
            on_failure:
              steps:
                - { kind: shell_command, id: tidy, name: Tidy, command: make clean }
      - when:
          any:
            - { step: check, field: status, operator: equals, expected: failed }
            - { step: check, field: exit_code, operator: equals, expected: '2' }
        steps:
          - { kind: agent_task, id: fix, name: Fix, prompt: Fix it., provider: codex }
    else:
      - { kind: approval_gate, id: ask, name: Ask, prompt: What now? }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report, body: It broke. }
      then: continue
  - { kind: shell_command, id: after, name: After, command: echo after }
";

    /// A branch opens in the editor with its cases, their conditions and steps, and its `else:`
    /// (BRUK-173), and saves back as it was, what the editor doesn't edit included.
    #[test]
    fn a_branch_opens_and_saves_back_unchanged() {
        let catalog = BrukCatalog::builtin_only();
        let original =
            WorkflowDef::parse_yaml("wf", BRANCHING, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        let block = doc
            .find_branch("route")
            .expect("the branch opens as a block");
        assert_eq!(block.cases.len(), 2);
        assert_eq!(block.case_label(0), "green");
        assert_eq!(block.case_label(1), "case-2");
        assert_eq!(block.case_when(0), "steps.check.verdict = pass");
        assert_eq!(
            block.case_when(1),
            "steps.check.status = failed || steps.check.exit_code = 2"
        );
        assert_eq!(
            block
                .steps()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            ["ship", "fix", "ask"]
        );
        assert_eq!(doc.step_number("ask"), Some(4));
        assert_eq!(doc.step_number("after"), Some(5));
        assert_eq!(
            doc.steps_before_branch("route")
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            ["check"]
        );
        assert_eq!(doc.to_workflow_def(), original);
        let drawn: Vec<String> = doc
            .spine()
            .iter()
            .map(|item| match item {
                SpineItem::Branch { block, cases, .. } => format!(
                    "{}: {}",
                    block.id,
                    cases
                        .iter()
                        .map(|steps| {
                            steps
                                .iter()
                                .map(|(step, _)| step.id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
                SpineItem::Step { step, .. } => step.id.clone(),
                SpineItem::Loop { block, .. } => block.id.clone(),
                SpineItem::Parallel { block, .. } => block.id.clone(),
            })
            .collect();
        assert_eq!(drawn, ["check", "route: ship | fix | ask", "after"]);
    }

    /// A loop's `stop_conditions:` (BRUK-226) load into the editor, all or any, and are saved
    /// again once the loop is edited; its card says when they stop it. They're added, edited and
    /// removed down to none, unlike its exit conditions.
    #[test]
    fn a_loops_stop_conditions_are_kept_and_edited() {
        let catalog = BrukCatalog::builtin_only();
        let original = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: '0' }
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expected: '127' }
        - { step: test, field: exit_code, operator: equals, expected: '126' }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
  - kind: loop
    id: poll
    name: Poll
    exit_conditions:
      - { step: check, field: exit_code, operator: equals, expected: '0' }
    stop_conditions:
      - { step: check, field: exit_code, operator: equals, expected: '127' }
      - { step: check, field: stderr, operator: contains, expected: fatal }
    steps:
      - { kind: shell_command, id: check, name: Check, command: curl }
",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        assert_eq!(doc.to_workflow_def(), original);
        let fix = doc.find_loop("fix").unwrap();
        assert!(fix.stop_any);
        assert_eq!(
            fix.stop_conditions
                .iter()
                .map(|cond| cond.id.as_str())
                .collect::<Vec<_>>(),
            ["stop-1", "stop-2"]
        );
        assert_eq!(
            fix.stop_expression().as_deref(),
            Some("steps.test.exit_code = 127 || steps.test.exit_code = 126")
        );
        let poll = doc.find_loop("poll").unwrap();
        assert!(!poll.stop_any);
        assert_eq!(
            poll.stop_expression().as_deref(),
            Some("steps.check.exit_code = 127 && steps.check.stderr ~ fatal")
        );

        // Editing the loops saves them through the editor's model, stop conditions and all.
        doc.set_loop_name("fix", "Fix it");
        doc.set_loop_max_attempts("poll", 4);
        let saved = doc.to_workflow_def();
        let (WorkflowNodeDef::Loop(fix), WorkflowNodeDef::Loop(was_fix)) =
            (&saved.nodes[0], &original.nodes[0])
        else {
            panic!("fix should stay a loop");
        };
        assert_eq!(fix.name, "Fix it");
        assert_eq!(fix.stop_conditions, was_fix.stop_conditions);
        let (WorkflowNodeDef::Loop(poll), WorkflowNodeDef::Loop(was_poll)) =
            (&saved.nodes[1], &original.nodes[1])
        else {
            panic!("poll should stay a loop");
        };
        assert_eq!(poll.max_attempts, 4);
        assert_eq!(poll.stop_conditions, was_poll.stop_conditions);

        // Editing them: all rather than any, a condition changed, one removed, one added.
        doc.set_loop_stop_any("fix", false);
        doc.update_loop_stop_condition(
            "fix",
            "stop-2",
            None,
            Some(ExitField::Stdout),
            Some(ExitOperator::Contains),
            Some("not found".to_owned()),
        );
        doc.remove_loop_stop_condition("poll", "stop-2");
        doc.remove_loop_stop_condition("poll", "stop-1");
        assert_eq!(doc.find_loop("poll").unwrap().stop_expression(), None);
        doc.add_loop_stop_condition("poll");
        let poll = doc.find_loop("poll").unwrap();
        assert_eq!(poll.stop_conditions.len(), 1);
        assert_eq!(
            poll.stop_expression().as_deref(),
            Some("steps.check.exit_code = 127")
        );
        let saved = doc.to_workflow_def();
        let WorkflowNodeDef::Loop(fix) = &saved.nodes[0] else {
            panic!("fix should stay a loop");
        };
        assert_eq!(
            fix.stop_conditions,
            CaseWhen::All(vec![
                ConditionDef {
                    step: "test".to_owned(),
                    field: ExitField::ExitCode,
                    operator: ExitOperator::Equals,
                    expected: "127".to_owned(),
                },
                ConditionDef {
                    step: "test".to_owned(),
                    field: ExitField::Stdout,
                    operator: ExitOperator::Contains,
                    expected: "not found".to_owned(),
                },
            ])
        );

        // A loop left with none saves without them.
        doc.remove_loop_stop_condition("fix", "stop-1");
        doc.remove_loop_stop_condition("fix", "stop-2");
        let yaml = doc.to_workflow_def().to_yaml().unwrap();
        assert_eq!(yaml.matches("stop_conditions:").count(), 1, "{yaml}");
    }

    /// A parallel block's `on_merge_conflict:` steps (BRUK-177) show under it on the editor's
    /// spine, as the workflow's diagram draws them. The editor doesn't edit them, so editing the
    /// block keeps them.
    #[test]
    fn a_parallel_blocks_on_merge_conflict_steps_show_under_it_and_are_kept() {
        let catalog = BrukCatalog::builtin_only();
        let original = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: one
        steps:
          - { kind: shell_command, id: one, name: One, command: one }
      - id: two
        steps:
          - { kind: shell_command, id: two, name: Two, command: two }
    on_merge_conflict:
      - { kind: approval_gate, id: resolve, name: Resolve, prompt: Resolve them }
",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        assert_eq!(doc.to_workflow_def(), original);
        let shown: Vec<Vec<String>> = doc
            .spine()
            .iter()
            .map(|item| match item {
                SpineItem::Parallel {
                    on_merge_conflict, ..
                } => on_merge_conflict
                    .iter()
                    .map(|item| item.path().to_string())
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(shown, [["checks/resolve"]]);

        doc.set_parallel_name("checks", "All checks");
        let saved = doc.to_workflow_def();
        let (WorkflowNodeDef::Parallel(block), WorkflowNodeDef::Parallel(was)) =
            (&saved.nodes[0], &original.nodes[0])
        else {
            panic!("checks should stay a parallel block");
        };
        assert_eq!(block.name, "All checks");
        assert_eq!(block.on_merge_conflict, was.on_merge_conflict);
    }

    /// A `join: pick` parallel block's `pick:` steps (BRUK-178) show under it on the editor's
    /// spine, as the workflow's diagram draws them, and its card says it joins on the lane it
    /// picks. The editor doesn't edit them, so editing the block keeps them, its `join` too.
    #[test]
    fn a_parallel_blocks_pick_steps_show_under_it_and_are_kept() {
        let catalog = BrukCatalog::builtin_only();
        let original = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: attempts
    name: Attempts
    join: pick
    lanes:
      - id: one
        steps:
          - { kind: agent_task, id: one, name: One }
      - id: two
        steps:
          - { kind: agent_task, id: two, name: Two }
    pick:
      - { kind: agent_task, id: judge, name: Judge, prompt: 'Which? {{ steps.attempts.lanes }}' }
      - { kind: approval_gate, id: choose, name: Choose, choices: lanes }
",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        assert_eq!(doc.to_workflow_def(), original);
        let shown: Vec<(String, Vec<String>)> = doc
            .spine()
            .iter()
            .map(|item| match item {
                SpineItem::Parallel { block, pick, .. } => (
                    block.joins_when().to_owned(),
                    pick.iter().map(|item| item.path().to_string()).collect(),
                ),
                _ => (String::new(), Vec::new()),
            })
            .collect();
        assert_eq!(
            shown,
            [(
                "the lane it picks".to_owned(),
                vec!["attempts/judge".to_owned(), "attempts/choose".to_owned()]
            )]
        );

        doc.set_parallel_name("attempts", "Two attempts");
        let saved = doc.to_workflow_def();
        let (WorkflowNodeDef::Parallel(block), WorkflowNodeDef::Parallel(was)) =
            (&saved.nodes[0], &original.nodes[0])
        else {
            panic!("attempts should stay a parallel block");
        };
        assert_eq!(block.name, "Two attempts");
        assert_eq!(block.join, JoinMode::Pick);
        assert_eq!(block.pick, was.pick);
    }

    /// A branch added from the palette starts on what the step before it gave; its cases, their
    /// conditions and steps, and its `else:` are edited in its inspector and saved (BRUK-173).
    #[test]
    fn a_branch_is_added_edited_and_saved() {
        let catalog = BrukCatalog::builtin_only();
        let original = shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "build".to_owned(),
            name: "Build".to_owned(),
            command: "make".to_owned(),
            env: BTreeMap::new(),
            on_failure: None,
            writes: None,
        })]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        doc.mark_saved();

        let branch = doc.add_from_palette(StepTypeKind::Branch);
        assert_eq!(doc.selected, EditorSelection::Branch(branch.clone()));
        assert!(doc.has_unsaved_changes);
        let block = doc.find_branch(&branch).unwrap();
        assert_eq!(block.name, "Branch on a result");
        assert_eq!(block.case_label(0), "passed");
        assert_eq!(block.case_when(0), "steps.build.status = ok");
        assert_eq!(block.else_steps.as_ref().map(Vec::len), Some(1));
        assert!(doc.validate().is_valid, "{:?}", doc.validate());

        doc.set_branch_name(&branch, "Route");
        doc.add_branch_case(&branch);
        doc.set_branch_case_id(&branch, 1, " flaky ");
        doc.set_branch_case_any(&branch, 1, true);
        doc.add_branch_condition(&branch, 1);
        let conditions: Vec<String> = doc.find_branch(&branch).unwrap().cases[1]
            .conditions
            .iter()
            .map(|cond| cond.id.clone())
            .collect();
        assert_eq!(conditions.len(), 2);
        doc.update_branch_condition(
            &branch,
            &conditions[0],
            None,
            Some(ExitField::Stdout),
            Some(ExitOperator::Contains),
            Some("flaky".to_owned()),
        );
        doc.update_branch_condition(
            &branch,
            &conditions[1],
            None,
            Some(ExitField::Named("verdict".to_owned())),
            None,
            Some("retry".to_owned()),
        );
        let retry = doc
            .add_branch_step(&branch, Some(1), StepTypeKind::ShellCommand)
            .unwrap();
        assert_eq!(doc.selected, EditorSelection::Step(retry.clone()));
        // A block isn't a step of a case in the editor.
        assert_eq!(
            doc.add_branch_step(&branch, Some(1), StepTypeKind::Loop),
            None
        );
        assert_eq!(
            doc.find_branch(&branch).unwrap().case_when(1),
            "steps.build.stdout ~ flaky || steps.build.verdict = retry"
        );

        let WorkflowNodeDef::Branch(saved) = &doc.to_workflow_def().nodes[1] else {
            panic!("the branch saves as a branch");
        };
        assert_eq!(saved.name, "Route");
        assert_eq!(saved.case_id(0), "passed");
        assert_eq!(saved.case_id(1), "flaky");
        assert_eq!(
            saved.cases[1].when,
            CaseWhen::Any(vec![
                ConditionDef {
                    step: "build".to_owned(),
                    field: ExitField::Stdout,
                    operator: ExitOperator::Contains,
                    expected: "flaky".to_owned(),
                },
                ConditionDef {
                    step: "build".to_owned(),
                    field: ExitField::Named("verdict".to_owned()),
                    operator: ExitOperator::Equals,
                    expected: "retry".to_owned(),
                },
            ])
        );
        assert_eq!(
            saved.cases[1]
                .steps
                .iter()
                .map(WorkflowNodeDef::id)
                .collect::<Vec<_>>(),
            [retry.as_str()]
        );
        assert!(saved.else_steps.is_some());

        // Taking away a condition, the `else:` and a case.
        doc.remove_branch_condition(&branch, &conditions[1]);
        doc.toggle_branch_else(&branch);
        doc.remove_branch_case(&branch, 0);
        let block = doc.find_branch(&branch).unwrap();
        assert_eq!(block.cases.len(), 1);
        assert_eq!(block.case_label(0), "flaky");
        assert_eq!(block.case_when(0), "steps.build.stdout ~ flaky");
        assert_eq!(block.else_steps, None);
        // A branch keeps one case.
        doc.remove_branch_case(&branch, 0);
        assert_eq!(doc.find_branch(&branch).unwrap().cases.len(), 1);
        let WorkflowNodeDef::Branch(saved) = &doc.to_workflow_def().nodes[1] else {
            panic!("the branch saves as a branch");
        };
        assert_eq!(saved.cases.len(), 1);
        assert_eq!(saved.else_steps, None);
    }

    #[test]
    fn validation_reports_shell_steps_that_take_untrusted_text() {
        let catalog = BrukCatalog::builtin_only();
        let original = shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "run".to_owned(),
            name: "Run".to_owned(),
            command: "cargo test".to_owned(),
            env: BTreeMap::new(),
            on_failure: None,
            writes: None,
        })]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        assert!(doc.validate().is_valid, "{:?}", doc.validate().issues);

        doc.update_step_detail("run", "git commit -m '{{ inputs.prompt }}'");

        let report = doc.validate();
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            [
                "Shell step 'run' puts untrusted text into its command with '{{ inputs.prompt }}': \
              pass it through the step's env: and use the quoted variable (\"$NAME\") in the \
              command instead."
            ]
        );
        assert_eq!(
            doc.validate_with_catalog(&catalog, &AgentModels::default())
                .issues,
            report.issues
        );
    }

    #[test]
    fn validation_reports_step_ids_that_are_not_identifiers() {
        let catalog = BrukCatalog::builtin_only();
        let original = shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "a/../../x".to_owned(),
            name: "Run".to_owned(),
            command: "cargo test".to_owned(),
            env: BTreeMap::new(),
            writes: None,
            on_failure: None,
        })]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate();
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            ["Step id 'a/../../x' can only use lowercase letters, digits, '-' and '_'."]
        );
        assert_eq!(
            doc.validate_with_catalog(&catalog, &AgentModels::default())
                .issues,
            report.issues
        );
    }

    #[test]
    fn validation_with_the_catalog_follows_what_composites_are_given() {
        let catalog = BrukCatalog::builtin_only();
        let original = shell_workflow(vec![WorkflowNodeDef::Composite(CompositeStepDef {
            id: "fix".to_owned(),
            name: "Fix".to_owned(),
            uses: "fix-until-tests-pass".to_owned(),
            with: BTreeMap::from([
                ("plan".to_owned(), "Fix it".to_owned()),
                ("test_command".to_owned(), "{{ inputs.prompt }}".to_owned()),
            ]),
            on_failure: None,
        })]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        assert!(doc.validate().is_valid, "{:?}", doc.validate().issues);
        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(!report.is_valid);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert!(
            report.issues[0].starts_with("Shell step 'fix → run_tests' puts untrusted text"),
            "{:?}",
            report.issues
        );
    }

    #[test]
    fn editor_steps_know_what_kind_of_step_they_save_as() {
        use factory_module_api::steps::StepKind;

        let doc = WorkflowEditorDocument::sample_fix_issue("api-gateway");
        let kind = |id: &str| doc.find_step(id).and_then(EditorStep::step_kind);
        assert_eq!(kind("step-read-plan"), Some(StepKind::AgentTask));
        assert_eq!(kind("step-run-tests"), Some(StepKind::ShellCommand));
        assert_eq!(kind("step-review-gate"), Some(StepKind::ApprovalGate));
        assert_eq!(kind("step-comment-issue"), Some(StepKind::CommentOnIssue));

        let mut step = doc.find_step("step-open-pr").unwrap().clone();
        step.kind = StepTypeKind::CompositeReviewAndOpenPr;
        step.actor_badge = "GitHub PR".to_owned();
        assert_eq!(step.step_kind(), Some(StepKind::OpenPullRequest));
        step.actor_badge = "Composite · review-and-open-pr".to_owned();
        assert_eq!(step.step_kind(), Some(StepKind::Composite));
        step.kind = StepTypeKind::Loop;
        assert_eq!(step.step_kind(), Some(StepKind::Loop));

        step.kind = StepTypeKind::ModuleStep;
        step.module_step = Some(EditorModuleStep {
            uses: "acme.chat/post".to_owned(),
            with: BTreeMap::new(),
        });
        assert_eq!(step.step_kind().unwrap().to_string(), "acme.chat/post");
        step.module_step = Some(EditorModuleStep {
            uses: "not a step type".to_owned(),
            with: BTreeMap::new(),
        });
        assert_eq!(step.step_kind(), None);
    }

    #[test]
    fn sample_fix_issue_matches_reference_screenshot_structure() {
        let doc = WorkflowEditorDocument::sample_fix_issue("api-gateway");
        assert_eq!(doc.project_name, "api-gateway");
        assert_eq!(doc.workflow_name, "Fix issue");
        assert!(doc.has_unsaved_changes);
        assert_eq!(doc.total_step_count(), 6);
        assert_eq!(doc.loop_count(), 1);
        assert_eq!(doc.loop_step_range("loop-fix-tests"), Some((2, 3)));
        assert_eq!(doc.step_number("step-read-plan"), Some(1));
        assert_eq!(doc.step_number("step-implement-fix"), Some(2));
        assert_eq!(doc.step_number("step-run-tests"), Some(3));
        assert_eq!(doc.step_number("step-review-gate"), Some(4));
        assert_eq!(doc.step_number("step-open-pr"), Some(5));
        assert_eq!(doc.step_number("step-comment-issue"), Some(6));

        let loop_block = doc.find_loop("loop-fix-tests").unwrap();
        assert_eq!(loop_block.header_badge_label(), "Repeat until · max 5");
        assert_eq!(
            loop_block.exit_expression(),
            "steps.run_tests.exit_code = 0"
        );
        assert!(loop_block.pass_previous_outputs);
        assert!(!loop_block.discard_file_changes);
        assert_eq!(doc.highlighted_palette_kind(), Some(StepTypeKind::Loop));
    }

    #[test]
    fn loop_mutations_update_badges_expressions_and_unsaved_state() {
        let mut doc = WorkflowEditorDocument::sample_fix_issue("api-gateway");
        doc.mark_saved();
        assert!(!doc.has_unsaved_changes);

        doc.set_loop_max_attempts("loop-fix-tests", 8);
        assert!(doc.has_unsaved_changes);
        assert_eq!(
            doc.find_loop("loop-fix-tests")
                .unwrap()
                .header_badge_label(),
            "Repeat until · max 8"
        );

        doc.add_loop_exit_condition("loop-fix-tests");
        let expr = doc.find_loop("loop-fix-tests").unwrap().exit_expression();
        assert!(expr.contains("steps.run_tests.exit_code = 0 && "));

        doc.toggle_loop_pass_previous("loop-fix-tests");
        assert!(
            doc.find_step("step-implement-fix")
                .unwrap()
                .subtitle
                .is_none()
        );

        doc.toggle_loop_discard_changes("loop-fix-tests");
        assert!(
            doc.find_loop("loop-fix-tests")
                .unwrap()
                .discard_file_changes
        );
    }

    #[test]
    fn add_palette_step_and_validate_document() {
        let mut doc = WorkflowEditorDocument::sample_fix_issue("api-gateway");
        let report = doc.validate();
        assert!(report.is_valid);
        assert!(report.summary.contains("6 steps"));

        let new_id = doc.add_from_palette(StepTypeKind::ApprovalGate);
        assert_eq!(doc.total_step_count(), 7);
        assert_eq!(doc.selected, EditorSelection::Step(new_id.clone()));
        assert_eq!(doc.step_number(&new_id), Some(7));

        let groups = doc.to_step_groups();
        assert_eq!(groups.len(), 6); // 5 top-level steps + 1 loop wrapping 2 steps
    }

    #[test]
    fn a_modules_agent_and_composite_join_the_workflow_with_its_badge() {
        use factory_module_api::{ModuleId, definitions::DefinitionBundle};

        use crate::definitions::ModuleDefinitions;

        let catalog = BrukCatalog::builtin_with_modules(&[ModuleDefinitions::new(
            ModuleId::from_static("acme.review-kit"),
            "Review Kit",
            DefinitionBundle::new()
                .with_agent(
                    "security-reviewer",
                    "---\nname: Security reviewer\ndescription: Look for injection.\nprovider: codex\n---\nReview.\n",
                )
                .with_composite(
                    "two-model-review",
                    "id: two-model-review\nname: Two-model review\nsteps:\n  - kind: approval_gate\n    id: gate\n    name: Gate\n    prompt: Look.\n",
                ),
        )]);
        let mut doc = WorkflowEditorDocument::empty("api-gateway", "Review");

        let agent = catalog.raw_agent("security-reviewer").unwrap().clone();
        let agent_step = doc.add_catalog_agent(&agent, &catalog);
        let step = doc.find_step(&agent_step).unwrap();
        assert_eq!(step.kind, StepTypeKind::CodexTask);
        assert_eq!(step.subtitle.as_deref(), Some("Module · Review Kit"));
        assert_eq!(step.agent_ref.as_deref(), Some("security-reviewer"));
        assert_eq!(step.detail, "Look for injection.");
        assert_eq!(doc.selected, EditorSelection::Step(agent_step));

        let composite = catalog
            .resolve_composite("two-model-review")
            .unwrap()
            .clone();
        let composite_step = doc.add_catalog_composite(&composite);
        assert_eq!(
            doc.find_step(&composite_step).unwrap().subtitle.as_deref(),
            Some("Module · Review Kit")
        );

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(report.is_valid, "{:?}", report.issues);
        let saved = doc.to_workflow_def();
        let WorkflowNodeDef::AgentTask(task) = &saved.nodes[0] else {
            panic!("{:?}", saved.nodes[0]);
        };
        assert_eq!(task.agent.as_deref(), Some("security-reviewer"));
        assert_eq!(task.provider, Some(AgentProviderId::from_static("codex")));
        let WorkflowNodeDef::Composite(uses) = &saved.nodes[1] else {
            panic!("{:?}", saved.nodes[1]);
        };
        assert_eq!(uses.uses, "two-model-review");

        // Without the module, the workflow names an agent and a composite that aren't there.
        let report =
            doc.validate_with_catalog(&BrukCatalog::builtin_only(), &AgentModels::default());
        assert_eq!(report.issues.len(), 2, "{:?}", report.issues);
    }

    #[test]
    fn palette_names_saved_before_the_modules_rename_still_load() {
        assert_eq!(
            serde_json::from_str::<PaletteCategory>(r#""from_extensions""#).unwrap(),
            PaletteCategory::FromModules
        );
        // The made-up "Post update" step reads as a module step.
        assert_eq!(
            serde_json::from_str::<StepTypeKind>(r#""extension_post_update""#).unwrap(),
            StepTypeKind::ModuleStep
        );
        assert_eq!(PaletteCategory::FromModules.label(), "From modules");
    }

    #[test]
    fn palette_search_filters_by_title_subtitle_and_category() {
        assert!(StepTypeKind::CodexTask.matches_query("codex"));
        assert!(StepTypeKind::ApprovalGate.matches_query("control"));
        assert!(!StepTypeKind::ClaudeTask.matches_query("chat notifier"));
        // Bruk offers no module steps of its own: the palette's From modules lists only what
        // modules that are on contribute.
        assert!(
            !StepTypeKind::ALL
                .iter()
                .any(|kind| kind.category() == PaletteCategory::FromModules)
        );
        let post = post_step_type();
        assert!(post.matches_query("chat notifier"));
        assert!(post.matches_query("post"));
        assert!(post.matches_query("from modules"));
        assert!(!post.matches_query("codex"));
        assert_eq!(
            post.palette_test_id(),
            "wfe-palette-module-step-acme-chat-post"
        );
        assert_eq!(
            post.palette_subtitle(),
            "Module · Chat Notifier · Posts a message to a channel"
        );
    }

    fn post_step_type() -> ModuleStepType {
        use factory_module_api::{
            StepTypeId,
            steps::{StepPort, StepValueType},
        };
        let descriptor =
            StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
                .with_subtitle("Posts a message to a channel")
                .with_input(StepPort::text("channel", "Channel").with_required(true))
                .with_input(StepPort::text("message", "Message"))
                .with_input(StepPort::new("retries", "Retries", StepValueType::Integer))
                .with_output(StepPort::text("message_id", "Message id"));
        ModuleStepType {
            uses: "acme.chat/post".to_owned(),
            module_name: "Chat Notifier".to_owned(),
            schema: descriptor.default_schema(),
            descriptor,
        }
    }

    #[test]
    fn a_module_step_is_added_from_the_palette_and_saved_with_its_inputs() {
        let mut doc = WorkflowEditorDocument::sample_fix_issue("api-gateway");
        let post = post_step_type();
        let id = doc.add_module_step(&post);
        assert_eq!(doc.selected, EditorSelection::Step(id.clone()));
        assert_eq!(
            doc.highlighted_module_step().as_deref(),
            Some("acme.chat/post")
        );
        let step = doc.find_step(&id).unwrap();
        assert_eq!(step.kind, StepTypeKind::ModuleStep);
        assert_eq!(step.name, "Post update");
        assert_eq!(step.actor_badge, "Module · acme.chat/post");

        // A required input left empty is a problem; a templated one is only known at run time.
        assert_eq!(
            doc.module_step_issues(std::slice::from_ref(&post)),
            ["Step 'Post update': channel is required."]
        );
        doc.mark_saved();
        doc.set_module_step_input(&id, "channel", Some(json!("#builds")));
        assert!(doc.has_unsaved_changes);
        doc.set_module_step_input(&id, "retries", Some(json!("{{ inputs.retries }}")));
        doc.set_module_step_input(&id, "message", Some(json!("x")));
        doc.set_module_step_input(&id, "message", None);
        assert!(
            doc.module_step_issues(std::slice::from_ref(&post))
                .is_empty()
        );
        doc.set_module_step_input(&id, "retries", Some(json!("many")));
        assert_eq!(
            doc.module_step_issues(std::slice::from_ref(&post)),
            ["Step 'Post update': retries has to be a whole number."]
        );
        doc.set_module_step_input(&id, "retries", Some(json!(2)));

        let workflow = doc.to_workflow_def();
        let WorkflowNodeDef::ModuleStep(saved) = workflow.nodes.last().unwrap() else {
            panic!("expected a module step");
        };
        assert_eq!(saved.uses, "acme.chat/post");
        assert_eq!(
            saved.with,
            [
                ("channel".to_owned(), json!("#builds")),
                ("retries".to_owned(), json!(2)),
            ]
            .into_iter()
            .collect()
        );
        assert!(doc.validate().is_valid);

        // Without the module, the step names a type nothing provides.
        assert_eq!(
            doc.module_step_issues(&[]),
            [
                "Step 'Post update' uses the step type 'acme.chat/post', which no module that is on provides."
            ]
        );
        let mut report = doc.validate();
        report.add_issues(doc.module_step_issues(&[]));
        assert!(!report.is_valid);
        assert_eq!(report.summary, "Found 1 validation issue.");
    }

    #[test]
    fn a_module_step_in_a_workflow_file_opens_and_saves_back_unchanged() {
        let raw = "id: notify\nname: Notify\nsteps:\n  - kind: module_step\n    id: post\n    name: Tell the channel\n    uses: acme.chat/post\n    with:\n      channel: \"#builds\"\n      message: \"Plan: {{ steps.plan.output }}\"\n      retries: 2\n";
        let workflow =
            WorkflowDef::parse_yaml("notify", raw, DefinitionOrigin::BuiltIn, "notify.yaml")
                .unwrap();
        let WorkflowNodeDef::ModuleStep(step) = &workflow.nodes[0] else {
            panic!("expected a module step");
        };
        assert_eq!(step.with["retries"], json!(2));
        assert_eq!(step.step_type().unwrap().1, "post");

        let mut doc = WorkflowEditorDocument::from_workflow_def(
            "api",
            &workflow,
            &BrukCatalog::builtin_only(),
        );
        let editor_step = doc.find_step("post").unwrap();
        assert_eq!(editor_step.kind, StepTypeKind::ModuleStep);
        assert_eq!(editor_step.module_step.as_ref().unwrap().with.len(), 3);
        assert_eq!(doc.to_workflow_def().nodes, workflow.nodes);
        assert!(doc.module_step_issues(&[post_step_type()]).is_empty());

        doc.update_step_name("post", "Post it");
        let WorkflowNodeDef::ModuleStep(renamed) = &doc.to_workflow_def().nodes[0] else {
            panic!("expected a module step");
        };
        assert_eq!(renamed.name, "Post it");
        assert_eq!(renamed.with, step.with);

        let yaml = doc.to_workflow_def().to_yaml().unwrap();
        let back =
            WorkflowDef::parse_yaml("notify", &yaml, DefinitionOrigin::BuiltIn, "notify.yaml")
                .unwrap();
        assert_eq!(back.nodes, doc.to_workflow_def().nodes);
    }

    #[test]
    fn a_module_step_must_name_a_modules_step_type() {
        for uses in ["post", "acme.chat/", "Acme/post", "acme.chat/post/now"] {
            let raw = format!(
                "id: notify\nname: Notify\nsteps:\n  - kind: module_step\n    id: post\n    name: Post\n    uses: {uses}\n"
            );
            let err =
                WorkflowDef::parse_yaml("notify", &raw, DefinitionOrigin::BuiltIn, "notify.yaml")
                    .unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "module step 'post' uses '{uses}', which isn't a module's step type: write it as '<module id>/<step type id>'"
                )
            );
        }
        let typo = "id: notify\nname: Notify\nsteps:\n  - kind: module_step\n    id: post\n    name: Post\n    uses: acme.chat/post\n    width: {}\n";
        assert!(
            WorkflowDef::parse_yaml("notify", typo, DefinitionOrigin::BuiltIn, "notify.yaml")
                .is_err()
        );
    }

    #[test]
    fn builds_editor_document_from_other_overview_workflows() {
        let overview = ProjectWorkflowsOverview::for_project("api-gateway");
        let entry = overview.workflow("release-prep").unwrap();
        let doc = WorkflowEditorDocument::from_overview_entry("api-gateway", entry);
        assert_eq!(doc.workflow_name, "Release prep");
        assert!(!doc.has_unsaved_changes);
        assert!(doc.total_step_count() >= 4);
    }

    fn agent_step(id: &str, name: &str, provider: Option<&'static str>) -> WorkflowNodeDef {
        WorkflowNodeDef::AgentTask(AgentTaskStepDef {
            id: id.to_owned(),
            name: name.to_owned(),
            agent: Some(id.split('_').next().unwrap().to_owned()),
            provider: provider.map(AgentProviderId::from_static),
            model: None,
            skills: Vec::new(),
            prompt: "Do it.".to_owned(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: Vec::new(),
            on_failure: None,
        })
    }

    fn offered(value: &str, name: &str) -> factory_types::ClaudeModelOption {
        factory_types::ClaudeModelOption {
            value: value.to_owned(),
            resolved_model: value.to_owned(),
            display_name: name.to_owned(),
            description: String::new(),
        }
    }

    #[test]
    fn validation_checks_the_subagents_of_each_steps_agent_on_the_agent_the_step_runs_on() {
        let temp = tempfile::TempDir::new().unwrap();
        let agents = temp
            .path()
            .join(crate::BRUK_CONFIG_DIR)
            .join(crate::BRUK_AGENTS_SUBDIR);
        std::fs::create_dir_all(&agents).unwrap();
        for (id, raw) in [
            (
                "lead",
                "---\nname: Lead\nsubagents: [reviewer, scout]\n---\nLead.\n",
            ),
            (
                "reviewer",
                "---\nname: Reviewer\nmodel: opus\nsubagents: [scout]\n---\nReview.\n",
            ),
            ("scout", "---\nname: Scout\nmodel: inherit\n---\nScout.\n"),
            ("solo", "---\nname: Solo\nsubagents: [ghost]\n---\nSolo.\n"),
        ] {
            std::fs::write(agents.join(format!("{id}.md")), raw).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(temp.path());
        let claude = AgentProviderId::from_static("claude");
        let codex = AgentProviderId::from_static("codex");
        // Claude, the project's default, offers opus; Codex doesn't.
        let models = AgentModels::new(Some(claude.clone()))
            .with_offered(claude, &[offered("opus", "Opus 5.5")])
            .with_offered(codex, &[offered("gpt-5.5", "GPT-5.5")]);
        let original = shell_workflow(vec![
            agent_step("lead_on_codex", "Lead on Codex", Some("codex")),
            agent_step("lead_by_default", "Lead by default", None),
            agent_step("solo", "Solo", Some("claude")),
        ]);
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let nested = |step: &str| {
            format!(
                "Step '{step}': subagent 'reviewer' declares subagents of its own (scout), which are ignored: a subagent can't hand work to subagents."
            )
        };
        let report = doc.validate_with_catalog(&catalog, &models);
        assert_eq!(
            report.issues,
            ["Step 'Solo' references unknown subagent 'ghost'."]
        );
        assert_eq!(
            report.warnings,
            [
                nested("Lead on Codex"),
                "Step 'Lead on Codex': Codex doesn't offer the model 'opus' that subagent 'reviewer' asks for, so it runs on its parent's model.".to_owned(),
                nested("Lead by default"),
            ]
        );
        assert!(!report.is_valid);
        assert_eq!(report.summary, "Found 1 validation issue and 3 warnings.");

        // Warnings alone leave the workflow valid.
        assert!(doc.remove_step("solo"));
        let report = doc.validate_with_catalog(&catalog, &models);
        assert!(report.is_valid, "{:?}", report.issues);
        assert_eq!(report.warnings.len(), 3);
        assert_eq!(
            report.summary,
            "Valid workflow — 2 steps, ready to run, with 3 warnings."
        );

        // Without the agents' models, only the subagents' own subagents are warned about.
        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert_eq!(
            report.warnings,
            [nested("Lead on Codex"), nested("Lead by default")]
        );
    }

    #[test]
    fn validation_reports_a_subagents_unknown_skill_as_an_issue_of_its_step() {
        let temp = tempfile::TempDir::new().unwrap();
        let agents = temp
            .path()
            .join(crate::BRUK_CONFIG_DIR)
            .join(crate::BRUK_AGENTS_SUBDIR);
        std::fs::create_dir_all(&agents).unwrap();
        for (id, raw) in [
            ("lead", "---\nname: Lead\nsubagents: [helper]\n---\nLead.\n"),
            (
                "helper",
                "---\nname: Helper\nskills: [minimal-diffs, ghost]\n---\nHelp.\n",
            ),
        ] {
            std::fs::write(agents.join(format!("{id}.md")), raw).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(temp.path());
        let original = shell_workflow(vec![agent_step("lead", "Lead", Some("claude"))]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            ["Step 'Lead': subagent 'helper' references unknown skill 'ghost'."]
        );
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }

    /// Validate says what's wrong with the agents, skills and composites a workflow's steps use,
    /// those inside its composites included, and names a file that would have been one of them
    /// but doesn't load (BRUK-142).
    #[test]
    fn validation_reports_what_the_steps_use_and_the_files_of_it_that_dont_load() {
        let temp = tempfile::TempDir::new().unwrap();
        let bruk = temp.path().join(crate::BRUK_CONFIG_DIR);
        let write = |path: &str, raw: &str| {
            let path = bruk.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, raw).unwrap();
        };
        // Changes what Bruk's planner sets, names a skill no definition has, and has a key Bruk
        // doesn't read.
        write(
            "agents/planner.md",
            "---\nextends: planner\nsandbox: full_access\nskills: [ghost]\ncolour: red\n---\nPlan more.\n",
        );
        // Would be used over Bruk's reviewer, but doesn't load.
        write(
            "agents/reviewer.md",
            "---\nsandbox: sometimes\n---\nReview.\n",
        );
        // Only the project has a scout, and it doesn't load.
        write("agents/scout.md", "---\nsandbox: sometimes\n---\nScout.\n");
        write(
            "composites/fixer.yaml",
            "id: fixer\nname: Fixer\nsteps: [\n",
        );
        write(
            "composites/checks.yaml",
            "id: checks\nname: Checks\nsteps:\n  - kind: agent_task\n    id: replan\n    name: Plan again\n    agent: planner\n    prompt: Plan\n    skills: [nowhere]\n",
        );
        let catalog = BrukCatalog::load_for_project(temp.path());
        let reason = |id: &str| {
            catalog
                .unloaded
                .iter()
                .find(|unloaded| unloaded.id == id)
                .map(|unloaded| unloaded.reason.clone())
                .unwrap()
        };
        let composite = |id: &str, name: &str, uses: &str| {
            WorkflowNodeDef::Composite(CompositeStepDef {
                id: id.to_owned(),
                name: name.to_owned(),
                uses: uses.to_owned(),
                with: BTreeMap::new(),
                on_failure: None,
            })
        };
        let original = shell_workflow(vec![
            agent_step("planner", "Plan", Some("claude")),
            agent_step("reviewer", "Review", Some("claude")),
            agent_step("scout", "Scout", Some("claude")),
            composite("fix", "Fix", "fixer"),
            composite("check", "Checks", "checks"),
        ]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        let extends = "agent 'project/planner' sets 'sandbox' under `extends`, which is \
                       additive-only; base value kept";
        let colour = "agent 'project/planner' has 'colour' in its frontmatter, which Bruk doesn't \
                      read, so it does nothing: check for a misspelling (a key meant for another \
                      tool can stay)";
        let inside = "Step 'Checks': composite 'project/checks', step 'Plan again'";
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            [
                "Step 'Scout': agent 'scout' was not found in catalog".to_owned(),
                "Step 'Fix' references unknown composite 'fixer'.".to_owned(),
                "Step 'Plan': agent 'project/planner' references unknown skill 'ghost'.".to_owned(),
                format!(
                    "Step 'Scout': agent 'scout' is in .agents/bruk/agents/scout.md, which doesn't \
                     load: {}.",
                    reason("scout")
                ),
                format!(
                    "Step 'Fix': composite 'fixer' is in .agents/bruk/composites/fixer.yaml, which \
                     doesn't load: {}.",
                    reason("fixer")
                ),
                format!("{inside}: references unknown skill 'nowhere'."),
                format!("{inside}: agent 'project/planner' references unknown skill 'ghost'."),
            ]
        );
        assert_eq!(
            report.warnings,
            [
                format!("Step 'Plan': {colour}."),
                format!("Step 'Plan': {extends}."),
                format!(
                    "Step 'Review': agent 'reviewer' means builtin/reviewer, since \
                     .agents/bruk/agents/reviewer.md doesn't load: {}.",
                    reason("reviewer")
                ),
                format!("{inside}: {colour}."),
                format!("{inside}: {extends}."),
            ]
        );
    }

    #[test]
    fn validation_warns_about_a_steps_agent_whose_deny_rules_cover_bruks_own_tools() {
        let temp = tempfile::TempDir::new().unwrap();
        let agents = temp
            .path()
            .join(crate::BRUK_CONFIG_DIR)
            .join(crate::BRUK_AGENTS_SUBDIR);
        std::fs::create_dir_all(&agents).unwrap();
        for (id, raw) in [
            (
                "lead",
                "---\nname: Lead\nsubagents: [helper]\ntools:\n  deny:\n    - mcp__bruk\n---\nLead.\n",
            ),
            ("helper", "---\nname: Helper\n---\nHelp.\n"),
        ] {
            std::fs::write(agents.join(format!("{id}.md")), raw).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(temp.path());
        let original = shell_workflow(vec![agent_step("lead", "Lead", Some("claude"))]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(report.is_valid, "{:?}", report.issues);
        assert_eq!(
            report.warnings,
            [
                "Step 'Lead': the agent's tool deny rule `mcp__bruk` covers `bruk`, Bruk's own MCP server, whose tools start the agent's subagents and wait for them, so Bruk doesn't apply it to those tools."
            ]
        );
    }

    #[test]
    fn validation_reports_a_workflow_with_no_room_for_subagents() {
        let catalog = BrukCatalog::builtin_only();
        let mut original =
            shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "run".to_owned(),
                name: "Run".to_owned(),
                command: "cargo test".to_owned(),
                env: BTreeMap::new(),
                on_failure: None,
                writes: None,
            })]);
        original.max_concurrent_subagents = Some(0);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate();

        assert_eq!(
            report.issues,
            [
                "The workflow's max_concurrent_subagents must be a whole number of at least 1, not 0."
            ]
        );
    }
    /// Validate in the editor reports a step that reads an input the workflow doesn't declare,
    /// and warns about a `triggers:` its file had, which saving leaves out.
    #[test]
    fn pull_request_inputs_round_trip_and_validate_their_fields() {
        let catalog = BrukCatalog::builtin_only();
        let parse = |yaml: &str| {
            WorkflowDef::parse_yaml("review", yaml, DefinitionOrigin::BuiltIn, "review.yaml")
                .unwrap()
        };
        let original = parse(
            r#"
id: review
name: Review
inputs:
  patch: {type: pull_request, required: true, description: Change to review}
  note: {default: hello}
steps:
  - kind: shell_command
    id: show
    name: Show
    command: echo "$HEAD"
    env:
      HEAD: "{{ inputs.patch.branch }}"
"#,
        );
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        assert!(
            doc.validate_with_catalog(&catalog, &AgentModels::default())
                .is_valid
        );
        assert_eq!(parse(&doc.to_workflow_def().to_yaml().unwrap()), original);
        doc.inputs[1].work_kind = Some(factory_types::WorkKind::Issue);
        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(report.issues[0].contains("inputs.patch.branch"));
        assert!(report.issues[0].contains("number, key, title, body."));
        doc.inputs[1].work_kind = Some(factory_types::WorkKind::PullRequest);
        doc.inputs[1].required = false;
        let saved = parse(&doc.to_workflow_def().to_yaml().unwrap());
        assert_eq!(saved.inputs["patch"].r#type, "pull_request");
        assert!(!saved.inputs["patch"].required);
        assert_eq!(saved.inputs["patch"].description, "Change to review");
        assert_eq!(saved.inputs["note"], original.inputs["note"]);
    }

    #[test]
    fn validate_reports_undeclared_inputs_and_warns_about_triggers() {
        let catalog = BrukCatalog::builtin_only();
        let mut original =
            shell_workflow(vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "run".to_owned(),
                name: "Run".to_owned(),
                command: "printf '%s' \"$PROMPT\"".to_owned(),
                env: BTreeMap::from([
                    ("PROMPT".to_owned(), "{{ inputs.prompt }}".to_owned()),
                    ("TARGET".to_owned(), "{{ inputs.target }}".to_owned()),
                ]),
                on_failure: None,
                writes: None,
            })]);
        original.has_triggers = true;
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            ["Step 'Run' reads '{{ inputs.target }}', an input the workflow doesn't declare."]
        );
        assert_eq!(report.warnings, [TRIGGERS_DO_NOTHING]);
        assert!(!doc.to_workflow_def().has_triggers);
        assert_eq!(inputs_summary(&doc.inputs), "inputs: prompt (text)");
    }

    /// Validate in the editor warns about a `{{ steps.<id>.<name> }}` that reads nothing and an
    /// agent step's `outputs` (BRUK-147), and, once the host says which step types are on, about
    /// an output a module step's type doesn't declare.
    #[test]
    fn validate_warns_about_step_outputs_that_read_nothing() {
        let catalog = BrukCatalog::builtin_only();
        let mut plan = agent_step("planner", "Plan", Some("claude"));
        if let WorkflowNodeDef::AgentTask(step) = &mut plan {
            step.outputs = vec!["verdict".to_owned()];
        }
        let original = shell_workflow(vec![
            plan,
            WorkflowNodeDef::ModuleStep(ModuleStepDef {
                id: "post".to_owned(),
                name: "Post".to_owned(),
                uses: "acme.chat/post".to_owned(),
                with: BTreeMap::from([
                    ("channel".to_owned(), json!("#builds")),
                    ("message".to_owned(), json!("{{ steps.planner.output }}")),
                ]),
                on_failure: None,
            }),
            WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                id: "note".to_owned(),
                name: "Note".to_owned(),
                body: "{{ steps.planner.output }} {{ steps.planner.verdict }} {{ steps.plan.output }} \
                       {{ steps.post.message_id }} {{ steps.post.mesage_id }}"
                    .to_owned(),
                    on_failure: None,
            }),
        ]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(report.is_valid, "{:?}", report.issues);
        assert_eq!(
            report.warnings,
            [
                "Step 'Plan' has `outputs`, which agent steps don't use: read its reply as '{{ steps.planner.output }}'.",
                "Step 'Note' reads '{{ steps.planner.verdict }}', which step 'Plan' doesn't give: it gives output, stdout, stderr and exit_code.",
                "Step 'Note' reads '{{ steps.plan.output }}', but no step has the id 'plan'.",
            ]
        );
        assert_eq!(
            report.summary,
            "Valid workflow — 3 steps, ready to run, with 3 warnings."
        );

        // Only the module that's on knows what its step type gives.
        assert_eq!(
            doc.module_step_warnings(&[post_step_type()]),
            [
                "Step 'Note' reads '{{ steps.post.mesage_id }}', which step 'Post' doesn't give: it gives output, stdout, stderr, exit_code and message_id."
            ]
        );
        assert!(doc.module_step_warnings(&[]).is_empty());
    }

    /// The editor's spine is laid out from the workflow's diagram, as the run view's is (BRUK-168):
    /// its steps and loops in order, each loop with its steps, each step and loop with its
    /// `on_failure:` handler under it (BRUK-170), and each the editor's own step or loop, the
    /// second of two with one id included.
    #[test]
    fn the_editors_spine_is_laid_out_from_the_workflows_diagram() {
        let catalog = BrukCatalog::builtin_only();
        let node = |value: Value| -> WorkflowNodeDef { serde_json::from_value(value).unwrap() };
        let original = shell_workflow(vec![
            node(json!({
                "kind": "comment_on_issue", "id": "plan", "name": "Plan", "body": "Hi",
                "on_failure": {
                    "steps": [{ "kind": "shell_command", "id": "tidy", "name": "Tidy", "command": "true" }],
                    "then": "continue"
                }
            })),
            node(json!({
                "kind": "loop", "id": "fix", "name": "Fix",
                "steps": [
                    { "kind": "shell_command", "id": "patch", "name": "Patch", "command": "true" },
                    {
                        "kind": "shell_command", "id": "test", "name": "Test", "command": "true",
                        "on_failure": {
                            "steps": [{ "kind": "comment_on_issue", "id": "note", "name": "Note", "body": "No" }],
                            "then": "fail"
                        }
                    }
                ],
                "on_failure": {
                    "steps": [{ "kind": "comment_on_issue", "id": "report", "name": "Report", "body": "No" }]
                }
            })),
            node(json!({
                "kind": "loop", "id": "ask", "name": "Ask",
                "steps": [{ "kind": "shell_command", "id": "poll", "name": "Poll", "command": "true" }]
            })),
            node(
                json!({ "kind": "composite", "id": "review", "name": "Review", "uses": "review-and-open-pr" }),
            ),
            node(json!({ "kind": "comment_on_issue", "id": "late", "name": "Late", "body": "1" })),
            node(
                json!({ "kind": "comment_on_issue", "id": "late", "name": "Late again", "body": "2" }),
            ),
        ]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let described = |handler: Option<&DiagramHandler>| {
            handler.map_or(String::new(), |handler| {
                let steps: Vec<&str> = handler
                    .steps
                    .iter()
                    .map(|step| match step {
                        DiagramItem::Step(step) => step.title.as_str(),
                        DiagramItem::Block(block) => block.title.as_str(),
                    })
                    .collect();
                format!(" on_failure [{}] then {:?}", steps.join(", "), handler.then)
            })
        };
        let drawn: Vec<String> = doc
            .spine()
            .iter()
            .map(|item| {
                let handler = described(item.on_failure());
                match item {
                    SpineItem::Step { step, .. } => format!("{}{handler}", step.name),
                    SpineItem::Loop { block, steps, .. } => format!(
                        "{} [{}]{handler}",
                        block.name,
                        steps
                            .iter()
                            .map(|(step, handler)| {
                                format!("{}{}", step.name, described(handler.as_ref()))
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                    SpineItem::Branch { block, cases, .. } => format!(
                        "{} [{}]{handler}",
                        block.name,
                        cases
                            .iter()
                            .map(|steps| {
                                steps
                                    .iter()
                                    .map(|(step, _)| step.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .collect::<Vec<_>>()
                            .join(" | "),
                    ),
                    SpineItem::Parallel { block, lanes, .. } => format!(
                        "{} [{}]{handler}",
                        block.name,
                        lanes
                            .iter()
                            .map(|steps| {
                                steps
                                    .iter()
                                    .map(|(step, _)| step.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .collect::<Vec<_>>()
                            .join(" || "),
                    ),
                }
            })
            .collect();
        assert_eq!(
            drawn,
            [
                "Plan on_failure [Tidy] then Continue",
                // Directly in the loop, the attempt goes on once its handler is done.
                "Fix [Patch, Test on_failure [Note] then Continue] on_failure [Report] then Fail",
                "Ask [Poll]",
                // The editor edits a composite step as one step, so it draws as one.
                "Review",
                "Late",
                "Late again",
            ]
        );
        let tops: Vec<String> = doc
            .diagram()
            .items
            .iter()
            .map(|item| item.path().to_string())
            .collect();
        assert_eq!(tops, ["plan", "fix", "ask", "review", "late", "late"]);
    }

    /// A step whose id isn't one yet, while it's being edited, stays on the editor's spine.
    #[test]
    fn the_editors_spine_keeps_steps_whose_ids_arent_valid_yet() {
        let mut doc = WorkflowEditorDocument::sample_fix_issue("app");
        let mut renamed = 0;
        for node in &mut doc.nodes {
            let steps = match node {
                EditorNode::Step(step) => std::slice::from_mut(step),
                EditorNode::Loop(block) => block.steps.as_mut_slice(),
                EditorNode::Branch(_) | EditorNode::Parallel(_) => &mut [],
            };
            for step in steps {
                step.id = ["", "has space", "a/b"][renamed % 3].to_owned();
                renamed += 1;
            }
        }
        assert!(renamed > 0);
        let shown = doc
            .spine()
            .iter()
            .map(|item| match item {
                SpineItem::Step { .. } => 1,
                SpineItem::Loop { steps, .. } => 1 + steps.len(),
                SpineItem::Branch { cases, .. } => 1 + cases.iter().map(Vec::len).sum::<usize>(),
                SpineItem::Parallel { lanes, .. } => 1 + lanes.iter().map(Vec::len).sum::<usize>(),
            })
            .sum::<usize>();
        let listed = doc
            .nodes
            .iter()
            .map(|node| match node {
                EditorNode::Step(_) => 1,
                EditorNode::Loop(_) | EditorNode::Branch(_) | EditorNode::Parallel(_) => {
                    1 + node.steps().len()
                }
            })
            .sum::<usize>();
        assert_eq!(shown, listed);
    }

    /// Validate in the editor reports what the workflow's graph finds wrong with its shape
    /// (BRUK-167): two steps with one id is an issue, and an output read before its step always
    /// runs a warning.
    #[test]
    fn validate_reports_what_the_workflows_graph_finds() {
        let catalog = BrukCatalog::builtin_only();
        let comment = |id: &str, name: &str, body: &str| {
            WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                id: id.to_owned(),
                name: name.to_owned(),
                body: body.to_owned(),
                on_failure: None,
            })
        };
        let original = shell_workflow(vec![
            comment("early", "Early", "{{ steps.late.output }}"),
            comment("late", "Late", "Done."),
            comment("late", "Late again", "Done again."),
        ]);
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);

        let report = doc.validate_with_catalog(&catalog, &AgentModels::default());
        assert!(!report.is_valid);
        assert_eq!(
            report.issues,
            ["More than one step has the id 'late': each step needs one of its own."]
        );
        assert_eq!(
            report.warnings,
            [
                "Step 'Early' reads '{{ steps.late.output }}' where it may be missing: step 'Late' doesn't always run before it."
            ]
        );
    }

    /// A workflow with steps in each list a step can be dragged to and from (BRUK-217), and what
    /// the editor doesn't edit on them: an agent step's model, inputs and `on_failure:`, a shell
    /// step's env, a gate's choices, a loop's `on_failure:`, and a parallel block's `pick:`,
    /// `on_merge_conflict:` and `on_failure:`.
    const DRAGGABLE: &str = "id: wf
name: Wf
steps:
  - kind: agent_task
    id: plan
    name: Plan
    prompt: Plan it.
    provider: claude
    model: opus
    inputs: { issue: '{{ inputs.issue }}' }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: plan_failed, name: Plan failed, body: No plan. }
      then: continue
  - kind: loop
    id: fix
    name: Fix
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: '0' }
    steps:
      - { kind: agent_task, id: implement, name: Implement, prompt: Fix it., provider: codex }
      - kind: shell_command
        id: test
        name: Test
        command: npm test
        env: { CI: '1' }
    on_failure:
      steps:
        - { kind: fail, id: gave_up, name: Gave up, message: Out of attempts. }
  - kind: parallel
    id: checks
    name: Checks
    join: pick
    lanes:
      - id: lint
        steps:
          - { kind: shell_command, id: lint, name: Lint, command: npm run lint, writes: false }
          - { kind: shell_command, id: types, name: Types, command: npm run types, writes: false }
      - id: audit
        steps:
          - { kind: shell_command, id: audit, name: Audit, command: npm audit, writes: false }
    pick:
      - { kind: approval_gate, id: choose, name: Choose, choices: lanes }
    on_merge_conflict:
      - { kind: approval_gate, id: resolve, name: Resolve, prompt: Resolve them. }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: checks_failed, name: Checks failed, body: They failed. }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: green
        when:
          - { step: test, field: status, operator: equals, expected: ok }
        steps:
          - kind: approval_gate
            id: review
            name: Review
            prompt: Ship it?
            choices: [{ id: ship, label: Ship }, { id: hold, label: Hold }]
          - { kind: open_pull_request, id: pr, name: Open PR, title: Fix }
    else:
      - { kind: comment_on_issue, id: report, name: Report, body: It broke. }
  - { kind: shell_command, id: done, name: Done, command: echo done, env: { MODE: ci } }
";

    fn draggable() -> (WorkflowDef, WorkflowEditorDocument) {
        let catalog = BrukCatalog::builtin_only();
        let original =
            WorkflowDef::parse_yaml("wf", DRAGGABLE, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        (original, doc)
    }

    fn slot(list: StepList, index: usize) -> DropSlot {
        DropSlot { list, index }
    }

    fn in_loop(loop_id: &str) -> StepList {
        StepList::Loop {
            loop_id: loop_id.to_owned(),
        }
    }

    fn in_case(branch_id: &str, case: Option<usize>) -> StepList {
        StepList::Branch {
            branch_id: branch_id.to_owned(),
            case,
        }
    }

    fn in_lane(block_id: &str, lane: usize) -> StepList {
        StepList::Lane {
            block_id: block_id.to_owned(),
            lane,
        }
    }

    /// The ids of what `workflow` runs, as it saves them: each of its own steps and blocks, a
    /// block's lists of steps in brackets.
    fn saved_order(workflow: &WorkflowDef) -> Vec<String> {
        workflow
            .nodes
            .iter()
            .map(|node| {
                let lists: Vec<String> = node
                    .inner_step_lists()
                    .iter()
                    .map(|list| {
                        list.iter()
                            .map(WorkflowNodeDef::id)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect();
                if lists.is_empty() {
                    node.id().to_owned()
                } else {
                    format!("{} [{}]", node.id(), lists.join(" | "))
                }
            })
            .collect()
    }

    /// The node with `id` of `workflow`, looking inside its blocks too.
    fn saved_node<'a>(workflow: &'a WorkflowDef, id: &str) -> &'a WorkflowNodeDef {
        find_workflow_node(&workflow.nodes, id).unwrap_or_else(|| panic!("{id} should be saved"))
    }

    /// Dragging a step or a block up and down the spine (BRUK-217) moves it there with its
    /// handlers, selects it, numbers the steps anew and marks the workflow changed; saving writes
    /// the new order and everything else as it was.
    #[test]
    fn dragging_on_the_spine_moves_a_step_or_block_with_its_handlers() {
        let (original, mut doc) = draggable();
        assert_eq!(doc.step_number("done"), Some(10));

        // The parallel block goes first, before the slot of the plan.
        assert_eq!(
            doc.move_item("checks", &slot(StepList::Spine, 0)),
            MoveOutcome::Moved
        );
        assert_eq!(doc.selected, EditorSelection::Parallel("checks".to_owned()));
        assert!(doc.has_unsaved_changes);
        // The plan goes last: the slot after the last of the spine.
        assert_eq!(
            doc.move_item("plan", &slot(StepList::Spine, 5)),
            MoveOutcome::Moved
        );
        assert_eq!(doc.selected, EditorSelection::Step("plan".to_owned()));
        // The loop goes down one: the slot after the branch, which comes after it.
        assert_eq!(
            doc.move_item("fix", &slot(StepList::Spine, 3)),
            MoveOutcome::Moved
        );
        assert_eq!(doc.selected, EditorSelection::Loop("fix".to_owned()));

        assert_eq!(doc.step_number("lint"), Some(1));
        assert_eq!(doc.step_number("review"), Some(4));
        assert_eq!(doc.step_number("implement"), Some(7));
        assert_eq!(doc.step_number("plan"), Some(10));
        assert_eq!(doc.loop_step_range("fix"), Some((7, 8)));
        let spine: Vec<(String, bool)> = doc
            .spine()
            .iter()
            .map(|item| {
                let id = match item {
                    SpineItem::Step { step, .. } => step.id.clone(),
                    SpineItem::Loop { block, .. } => block.id.clone(),
                    SpineItem::Branch { block, .. } => block.id.clone(),
                    SpineItem::Parallel { block, .. } => block.id.clone(),
                };
                (id, item.on_failure().is_some())
            })
            .collect();
        assert_eq!(
            spine,
            [
                ("checks".to_owned(), true),
                ("route".to_owned(), false),
                ("fix".to_owned(), true),
                ("done".to_owned(), false),
                ("plan".to_owned(), true),
            ]
        );

        let saved = doc.to_workflow_def();
        assert_eq!(
            saved_order(&saved),
            [
                "checks [lint types | audit]",
                "route [review pr | report]",
                "fix [implement test]",
                "done",
                "plan",
            ]
        );
        // Each node is the one it was, its handlers included.
        for id in ["plan", "fix", "checks", "route", "done"] {
            assert_eq!(saved_node(&saved, id), saved_node(&original, id), "{id}");
        }
        let WorkflowNodeDef::Parallel(checks) = &saved.nodes[0] else {
            panic!("checks should stay a parallel block");
        };
        assert_eq!(checks.pick.len(), 1);
        assert_eq!(checks.on_merge_conflict.len(), 1);
        assert!(checks.on_failure.is_some());
        // As the file it writes, read back.
        let yaml = saved.to_yaml().unwrap();
        let reopened =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reopened.nodes, saved.nodes, "{yaml}");
    }

    /// Steps are dragged into another order inside a loop, a branch case, a branch's `else:` and
    /// a parallel lane (BRUK-217), which saving writes.
    #[test]
    fn dragging_reorders_the_steps_inside_a_block() {
        let (original, mut doc) = draggable();
        let (from, test_before) = (doc.locate("test"), saved_node(&original, "test").clone());
        assert_eq!(from, Some((in_loop("fix"), 1)));

        assert_eq!(
            doc.move_item("test", &slot(in_loop("fix"), 0)),
            MoveOutcome::Moved
        );
        assert_eq!(
            doc.move_item("review", &slot(in_case("route", Some(0)), 2)),
            MoveOutcome::Moved
        );
        assert_eq!(
            doc.move_item("lint", &slot(in_lane("checks", 0), 2)),
            MoveOutcome::Moved
        );
        assert_eq!(doc.selected, EditorSelection::Step("lint".to_owned()));
        assert_eq!(doc.locate("lint"), Some((in_lane("checks", 0), 1)));
        assert_eq!(doc.step_number("test"), Some(2));
        assert_eq!(doc.step_number("implement"), Some(3));
        assert_eq!(doc.step_number("types"), Some(4));

        let saved = doc.to_workflow_def();
        assert_eq!(
            saved_order(&saved),
            [
                "plan",
                "fix [test implement]",
                "checks [types lint | audit]",
                "route [pr review | report]",
                "done",
            ]
        );
        // The loop still exits on the test, which keeps its env.
        let WorkflowNodeDef::Loop(fix) = saved_node(&saved, "fix") else {
            panic!("fix should stay a loop");
        };
        assert_eq!(fix.exit_conditions[0].step, "test");
        assert!(fix.on_failure.is_some());
        assert_eq!(saved_node(&saved, "test"), &test_before);
        assert_eq!(
            saved_node(&saved, "review"),
            saved_node(&original, "review")
        );
    }

    /// A step is dragged between the spine, a loop, a branch case, a branch's `else:` and a
    /// parallel lane, across a branch's cases and a block's lanes too (BRUK-217), and saved there
    /// as it was.
    #[test]
    fn a_step_is_dragged_between_the_spine_and_the_blocks() {
        let (original, mut doc) = draggable();
        let moves = [
            ("done", slot(in_loop("fix"), 1)),
            ("implement", slot(in_case("route", None), 0)),
            ("plan", slot(in_lane("checks", 1), 1)),
            ("pr", slot(StepList::Spine, 0)),
            ("report", slot(in_case("route", Some(0)), 0)),
            ("audit", slot(in_lane("checks", 0), 0)),
        ];
        for (id, to) in &moves {
            assert_eq!(doc.move_item(id, to), MoveOutcome::Moved, "{id}");
            assert_eq!(doc.selected, EditorSelection::Step((*id).to_owned()));
            assert_eq!(doc.locate(id).map(|(list, _)| list), Some(to.list.clone()));
        }
        assert_eq!(doc.total_step_count(), 10);

        let saved = doc.to_workflow_def();
        assert_eq!(
            saved_order(&saved),
            [
                "pr",
                "fix [done test]",
                "checks [audit lint types | plan]",
                "route [report review | implement]",
            ]
        );
        for (id, _) in &moves {
            assert_eq!(saved_node(&saved, id), saved_node(&original, id), "{id}");
        }
    }

    /// A loop keeps at least one step, and a loop, branch or parallel block of the workflow's own,
    /// or one inside a block that shows as a step, never goes among another block's steps
    /// (BRUK-217): those drops change nothing.
    #[test]
    fn a_loops_last_step_and_the_blocks_stay_where_they_can_be_edited() {
        let catalog = BrukCatalog::builtin_only();
        let original = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - kind: loop
    id: retry
    name: Retry
    exit_conditions:
      - { step: only, field: exit_code, operator: equals, expected: '0' }
    steps:
      - { kind: shell_command, id: only, name: Only, command: make }
  - kind: parallel
    id: lanes
    name: Lanes
    lanes:
      - id: one
        steps:
          - kind: loop
            id: inner
            name: Inner
            steps:
              - { kind: shell_command, id: deep, name: Deep, command: make, writes: false }
      - id: two
        steps: []
  - { kind: shell_command, id: after, name: After, command: make }
",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        let before = doc.clone();

        let refused = [
            ("only", slot(StepList::Spine, 3), MoveRefusal::LoopsLastStep),
            (
                "only",
                slot(in_lane("lanes", 1), 0),
                MoveRefusal::LoopsLastStep,
            ),
            (
                "retry",
                slot(in_lane("lanes", 1), 0),
                MoveRefusal::BlockInBlock,
            ),
            (
                "lanes",
                slot(in_loop("retry"), 0),
                MoveRefusal::BlockInBlock,
            ),
            (
                "inner",
                slot(in_lane("lanes", 1), 0),
                MoveRefusal::BlockInBlock,
            ),
            (
                "inner",
                slot(in_loop("retry"), 1),
                MoveRefusal::BlockInBlock,
            ),
            ("missing", slot(StepList::Spine, 0), MoveRefusal::Unknown),
            ("after", slot(in_loop("nowhere"), 0), MoveRefusal::Unknown),
            (
                "after",
                slot(in_case("lanes", Some(0)), 0),
                MoveRefusal::Unknown,
            ),
        ];
        for (id, to, why) in refused {
            assert_eq!(
                doc.check_move(id, &to),
                MoveOutcome::Refused(why),
                "{id} {to:?}"
            );
            assert_eq!(
                doc.move_item(id, &to),
                MoveOutcome::Refused(why),
                "{id} {to:?}"
            );
            assert_eq!(doc, before, "{id} {to:?}");
        }
        assert_eq!(
            MoveRefusal::LoopsLastStep.to_string(),
            "A loop keeps at least one step."
        );

        // The block inside a lane moves within it, and out onto the spine.
        let mut moved = doc.clone();
        assert_eq!(
            moved.move_item("after", &slot(in_lane("lanes", 0), 0)),
            MoveOutcome::Moved
        );
        assert_eq!(
            moved.move_item("inner", &slot(in_lane("lanes", 0), 0)),
            MoveOutcome::Moved
        );
        assert_eq!(
            moved.move_item("inner", &slot(StepList::Spine, 0)),
            MoveOutcome::Moved
        );
        let saved = moved.to_workflow_def();
        assert_eq!(
            saved_order(&saved),
            ["inner [deep]", "retry [only]", "lanes [after | ]"]
        );
        assert_eq!(saved_node(&saved, "inner"), saved_node(&original, "inner"));
    }

    /// Dropping a step or block back where it was, in the slot before it or the one after it,
    /// changes nothing, its selection and whether the workflow has changed included (BRUK-217).
    #[test]
    fn dropping_a_step_or_block_where_it_was_changes_nothing() {
        let (_, doc) = draggable();
        assert!(!doc.has_unsaved_changes);
        let unchanged = [
            ("fix", slot(StepList::Spine, 1)),
            ("fix", slot(StepList::Spine, 2)),
            ("done", slot(StepList::Spine, 5)),
            ("done", slot(StepList::Spine, 99)),
            ("implement", slot(in_loop("fix"), 0)),
            ("implement", slot(in_loop("fix"), 1)),
            ("test", slot(in_loop("fix"), 2)),
            ("report", slot(in_case("route", None), 0)),
            ("audit", slot(in_lane("checks", 1), 1)),
        ];
        for (id, to) in unchanged {
            let mut dropped = doc.clone();
            assert_eq!(
                dropped.check_move(id, &to),
                MoveOutcome::Unchanged,
                "{id} {to:?}"
            );
            assert_eq!(
                dropped.move_item(id, &to),
                MoveOutcome::Unchanged,
                "{id} {to:?}"
            );
            assert_eq!(dropped, doc, "{id} {to:?}");
        }
    }

    /// Whichever step comes first in a loop that passes the last attempt's outputs on says it
    /// reads them, and a step that leaves the first place, or the loop, no longer does; the loop's
    /// exit conditions on a step that leaves it read its last step instead (BRUK-217). Saving
    /// writes the moved steps as they were.
    #[test]
    fn a_loops_first_step_reads_the_previous_attempt_whatever_moves() {
        let (original, mut doc) = draggable();
        let subtitle = |doc: &WorkflowEditorDocument, id: &str| {
            doc.find_step(id).and_then(|step| step.subtitle.clone())
        };
        let previous = Some(LOOP_PREVIOUS_SUBTITLE.to_owned());
        assert_eq!(subtitle(&doc, "implement"), previous);
        assert_eq!(subtitle(&doc, "test"), None);

        doc.move_item("test", &slot(in_loop("fix"), 0));
        assert_eq!(subtitle(&doc, "test"), previous);
        assert_eq!(subtitle(&doc, "implement"), None);

        // In from the spine to the top of the loop, then out to a lane.
        doc.move_item("done", &slot(in_loop("fix"), 0));
        assert_eq!(subtitle(&doc, "done"), previous);
        assert_eq!(subtitle(&doc, "test"), None);
        doc.move_item("done", &slot(in_lane("checks", 1), 0));
        assert_eq!(subtitle(&doc, "done"), None);
        assert_eq!(subtitle(&doc, "test"), previous);

        // The test leaves the loop, whose exit condition reads its last step now.
        doc.move_item("test", &slot(StepList::Spine, 0));
        assert_eq!(subtitle(&doc, "test"), None);
        assert_eq!(subtitle(&doc, "implement"), previous);
        let fix = doc.find_loop("fix").unwrap();
        assert_eq!(fix.exit_conditions[0].step_id, "implement");
        assert_eq!(fix.exit_expression(), "steps.implement.exit_code = 0");

        // Without passing outputs on, no step says it.
        doc.toggle_loop_pass_previous("fix");
        doc.move_item("plan", &slot(in_loop("fix"), 0));
        assert_eq!(subtitle(&doc, "plan"), None);
        assert_eq!(subtitle(&doc, "implement"), None);

        let saved = doc.to_workflow_def();
        for id in ["test", "done", "plan", "implement"] {
            assert_eq!(saved_node(&saved, id), saved_node(&original, id), "{id}");
        }
    }

    /// Validate reports what a new order breaks (BRUK-217): a step that reads the outputs of one
    /// moved after it, and a branch whose conditions read a step moved after it.
    #[test]
    fn validate_reports_the_references_a_move_breaks() {
        let catalog = BrukCatalog::builtin_only();
        let original = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - { kind: shell_command, id: check, name: Check, command: make check }
  - { kind: comment_on_issue, id: report, name: Report, body: '{{ steps.check.stdout }}' }
  - kind: branch
    id: route
    name: Route
    cases:
      - when:
          - { step: check, field: exit_code, operator: equals, expected: '0' }
        steps:
          - { kind: comment_on_issue, id: green, name: Green, body: Green. }
",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let mut doc = WorkflowEditorDocument::from_workflow_def("app", &original, &catalog);
        let models = AgentModels::default();
        assert_eq!(
            doc.validate_with_catalog(&catalog, &models).warnings,
            Vec::<String>::new()
        );

        doc.move_item("check", &slot(StepList::Spine, 3));
        let report = doc.validate_with_catalog(&catalog, &models);
        assert_eq!(
            report.warnings,
            [
                "Step 'Report' reads '{{ steps.check.stdout }}' where it may be missing: step 'Check' doesn't always run before it.",
                "Branch 'Route' reads '{{ steps.check.exit_code }}' where it may be missing: step 'Check' doesn't always run before it.",
            ]
        );
    }
}
