//! Layered Bruk workflow/agent/skill definitions (YAML + embedded builtins),
//! the graph a workflow compiles into and its diagram, visual workflow editor, workflows overview,
//! the registry of projects, run view models and a run's path over its diagram, and per-step
//! context compilation.

pub mod catalog;
pub mod chart;
pub mod checkpoint;
pub mod definitions;
pub mod engine;
pub mod execution;
pub mod expressions;
pub mod frozen;
pub mod graph;
pub mod journal;
pub mod machine;
pub mod node_path;
pub mod projection;
pub mod registry;
pub mod repository_deny_rules;
pub mod repository_hooks;
pub mod run_diagram;
pub mod run_hold;
pub mod run_status;
pub mod session;
pub mod shell_safety;
pub mod step_context;
pub mod workflow_editor;
pub mod workflow_run;
pub mod workflows_overview;

pub use definitions::{
    AgentDef, AgentModels, AgentTaskStepDef, AgentToolsPolicy, ApprovalGateStepDef,
    BRUK_AGENTS_SUBDIR, BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE,
    BRUK_SKILLS_SUBDIR, BRUK_WORKFLOWS_SUBDIR, BUILTIN_NAMESPACE, BranchCaseDef, BranchNodeDef,
    BrukCatalog, BrukManifest, CaseWhen, CatalogDiagnostic, CatalogError, CommentOnIssueStepDef,
    CompositeDef, CompositeStepDef, ConditionDef, DefinitionOrigin, DefinitionRef,
    DiagnosticSeverity, ELSE_CASE, FailStepDef, FailureHandlerDef, GateChoices, ISSUE_INPUT_FIELDS,
    ISSUE_INPUT_TYPE, InputParamDef, JoinMode, LANES_CHOICES, LaneDef, LaneFailure,
    LoadedModuleInfo, LoopNodeDef, ModuleDecl, ModuleDefinitions, ModuleSource, ModuleStepDef,
    PROJECT_NAMESPACE, PULL_REQUEST_INPUT_FIELDS, ParallelNodeDef, RUN_TITLE_INPUT, ResolvedAgent,
    SetIssueStatusStepDef, ShellCommandStepDef, SkillDef, SubagentProblem, TRIGGERS_DO_NOTHING,
    UndeclaredInput, UnloadedDefinition, UnloadedKind, WorkflowDef, WorkflowInputSpec,
    WorkflowNodeDef, check_step_ids, intake_problem, invalid_branch_cases, invalid_gate_choices,
    invalid_module_steps, invalid_parallel_blocks, invalid_step_ids, issue_problem,
    sync_project_workflows_from_catalog, validate_identifier,
};
pub use engine::{FactoryError, FactoryState};
pub use graph::{
    BRANCH_CASE_OUTPUT, BlockKind, DiagramBlock, DiagramCase, DiagramHandler, DiagramItem,
    DiagramLane, DiagramStep, EdgeKind, EdgeTarget, GATE_CHOICE_OUTPUT, GraphEdge, GraphNode,
    GraphProblem, HandlerThen, Handles, LANE_FIELDS, LANES_OUTPUT, LaneWriter, NodeId, NodeKind,
    Region, RegionId, RegionKind, RunEnd, STATUS_OUTPUT, STEP_OUTPUTS, StepOutputProblem,
    WorkflowDiagram, WorkflowGraph, case_when_text, lane_writer, step_actor_badge,
};
pub use node_path::{InvalidNodePath, NodePath};
pub use repository_deny_rules::{ClaudeBrukDenials, claude_bruk_denial_warning};
pub use repository_hooks::{ClaudeRepositoryHooks, claude_hook_warning};
pub use run_diagram::{LoopAttempts, RunPath};
pub use run_hold::{
    AgentStepRef, ConflictFile, ConflictLane, GateAnswer, HandledFailure, HeldRunRecord, HeldStep,
    LaneCopy, LaneEnd, LanePick, LaneStatus, LoopAttempt, LoopStepCapture, MergeConflict,
    RetryableStep, RunPosition, RunResume, StepAgent, StepAgentDefaults, StepSettingsChange,
    agent_steps, case_agent_steps, definite_agent_steps, definite_agent_steps_from_start,
    visit_agent_steps,
};
pub use run_status::{RunHold, RunStatusEvent, RunStatusRefused};
pub use shell_safety::{
    ShellStepProblem, shell_step_problems, shell_step_problems_with_catalog,
    workflow_shell_step_problems,
};
pub use step_context::{
    StepContextBundle, StepContextError, SubagentContextSpec, TemplateContext, TemplateRef,
    compile_step_context, default_step_runtime_dir, step_provider_and_model,
};
pub use workflow_editor::{
    DropSlot, EditorBranchBlock, EditorBranchCase, EditorLane, EditorLoopBlock, EditorModuleStep,
    EditorNode, EditorParallelBlock, EditorRevision, EditorSelection, EditorStep, ExitField,
    ExitOperator, LoopExitCondition, LoopRepeatMode, LoopWaitBetween, ModuleStepType, MoveOutcome,
    MoveRefusal, PaletteCategory, SpineItem, StepList, StepTypeKind, ValidationReport,
    WorkflowEditorDocument, inputs_summary,
};
pub use workflow_run::{
    AttemptBanner, DiffFileChange, DiffLine, DiffLineKind, LaneDiff, RunDetailTab,
    RunExecutionState, RunStepDetail, RunStepStatus, RunUsage, StepAgentInfo, StepGitInfo,
    StepIoBinding, StepOutputChip, StepProgressInfo, StepTranscriptEntry, TerminalBadgeTone,
    TerminalLine, ToolStatusTone, WorkflowRunError, WorkflowRunViewData,
};
pub use workflows_overview::{
    ProjectWorkflowsOverview, RecentRunStatus, RunOutcomeDot, WorkflowCasePreview, WorkflowNowTone,
    WorkflowOverviewEntry, WorkflowRecentRun, WorkflowStepGroup, WorkflowStepPreview,
    WorkflowTemplateKind, WorkflowsFilter, WorkflowsOverviewError, WorkflowsSort,
    module_step_actor, new_workflow_prompt_input, shell_step_actor,
};
