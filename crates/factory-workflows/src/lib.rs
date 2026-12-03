//! Layered Bruk workflow/agent/skill definitions (YAML + embedded builtins),
//! visual workflow editor, workflows overview, dry-run engine, run view models,
//! and per-step context compilation.

pub mod definitions;
pub mod engine;
pub mod run_hold;
pub mod shell_safety;
pub mod step_context;
pub mod workflow_editor;
pub mod workflow_run;
pub mod workflows_overview;

pub use definitions::{
    AgentDef, AgentModels, AgentTaskStepDef, AgentToolsPolicy, ApprovalGateStepDef,
    BRUK_AGENTS_SUBDIR, BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE,
    BRUK_SKILLS_SUBDIR, BRUK_WORKFLOWS_SUBDIR, BUILTIN_NAMESPACE, BrukCatalog, BrukManifest,
    CatalogDiagnostic, CatalogError, CommentOnIssueStepDef, CompositeDef, CompositeStepDef,
    ConditionStepDef, DefinitionOrigin, DefinitionRef, DiagnosticSeverity, InputParamDef,
    LoadedModuleInfo, LoopExitConditionDef, LoopNodeDef, ModuleDecl, ModuleDefinitions,
    ModuleSource, ModuleStepDef, OpenPullRequestStepDef, PROJECT_NAMESPACE, ResolvedAgent,
    SetIssueStatusStepDef, ShellCommandStepDef, SkillDef, SubagentProblem, WorkflowDef,
    WorkflowNodeDef, WorkflowTriggersDef, check_step_ids, invalid_module_steps, invalid_step_ids,
    sync_project_workflows_from_catalog, validate_identifier,
};
pub use engine::{DryRunExecutor, FactoryError, FactoryState, StepExecutor, StepOutcome};
pub use run_hold::{
    AgentStepRef, HeldRunRecord, HeldStep, LoopStepCapture, ResumeFrame, RunResume, StepAgent,
    StepAgentDefaults, agent_steps, loop_fallback,
};
pub use shell_safety::{ShellStepProblem, shell_step_problems, shell_step_problems_with_catalog};
pub use step_context::{
    StepContextBundle, StepContextError, SubagentContextSpec, TemplateContext, TemplateRef,
    compile_step_context, default_step_runtime_dir, step_provider_and_model,
};
pub use workflow_editor::{
    EditorFallbackStep, EditorLoopBlock, EditorModuleStep, EditorNode, EditorRevision,
    EditorSelection, EditorStep, EditorTriggerConfig, ExitField, ExitOperator, LoopExhaustedAction,
    LoopExitCondition, LoopRepeatMode, LoopWaitBetween, ModuleStepType, PaletteCategory,
    StepTypeKind, ValidationReport, WorkflowEditorDocument,
};
pub use workflow_run::{
    AttemptBanner, BudgetGuardState, DiffFileChange, DiffLine, DiffLineKind, RunDetailTab,
    RunExecutionState, RunStepDetail, RunStepStatus, StepAgentInfo, StepGitInfo, StepIoBinding,
    StepOutputChip, StepProgressInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
    ToolStatusTone, WorkflowRunError, WorkflowRunViewData,
};
pub use workflows_overview::{
    ProjectWorkflowsOverview, RecentRunStatus, RunOutcomeDot, WorkflowNowTone,
    WorkflowOverviewEntry, WorkflowRecentRun, WorkflowStepGroup, WorkflowStepPreview,
    WorkflowTemplateKind, WorkflowTriggerKind, WorkflowTriggerLine, WorkflowsFilter,
    WorkflowsOverviewError, WorkflowsSort, module_step_actor,
};
