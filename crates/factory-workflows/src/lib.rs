//! Bruk statecharts, layered definitions, source editing, validation and static planning.
//! The projection supplies diagrams and preflight. Only the interpreter
//! selects transitions. The host owns side effects and checkpoint storage.

pub mod agent_draft;
pub mod artifacts;
pub mod catalog;
pub mod changes;
pub mod chart;
pub mod definitions;
pub mod engine;
pub mod events;
pub mod expressions;
pub mod frozen;
pub mod included_files;
pub mod instructions;
pub mod machine;
pub mod node_path;
pub mod output;
pub mod projection;
pub mod registry;
pub mod repository_deny_rules;
pub mod repository_hooks;
pub mod route;
pub mod run_accounts;
pub mod run_description;
pub mod run_facts;
pub mod run_hold;
pub mod run_status;
pub mod shell_safety;
mod source;
pub mod step_context;
pub mod transcript;
pub mod workflow_run;
pub mod workflows_overview;

pub use definitions::{
    AgentDef, AgentModels, AgentTaskStepDef, AgentToolsPolicy, ApprovalGateStepDef,
    BRUK_AGENTS_SUBDIR, BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE,
    BRUK_SKILLS_SUBDIR, BRUK_WORKFLOWS_SUBDIR, BUILTIN_NAMESPACE, BrukCatalog, BrukManifest,
    CatalogDiagnostic, CatalogError, CommentOnIssueStepDef, CompositeDef, DefinitionOrigin,
    DefinitionRef, DiagnosticSeverity, GateChoices, ISSUE_INPUT_FIELDS, ISSUE_INPUT_TYPE,
    InputParamDef, LANES_CHOICES, LoadedModuleInfo, ModuleDecl, ModuleDefinitions, ModuleSource,
    ModuleStepDef, PROJECT_NAMESPACE, PULL_REQUEST_INPUT_FIELDS, RUN_TITLE_INPUT, ResolvedAgent,
    SetIssueStatusStepDef, ShellCommandStepDef, SkillDef, SubagentProblem, UnloadedDefinition,
    UnloadedKind, WorkflowDef, WorkflowInputSpec, intake_problem, issue_problem,
    sync_project_workflows_from_catalog, validate_identifier,
};
pub use engine::{FactoryError, FactoryState};
pub use node_path::{InvalidNodePath, NodePath};
pub use repository_deny_rules::{ClaudeBrukDenials, claude_bruk_denial_warning};
pub use repository_hooks::{ClaudeRepositoryHooks, claude_hook_warning};
pub use run_hold::{
    AgentStepRef, ConflictFile, ConflictLane, GateAnswer, HeldRunRecord, HeldStep, LaneCopy,
    MergeConflict, RetryableStep, RunResume, StepAgent, StepAgentDefaults, StepSettingsChange,
    agent_steps, case_agent_steps, definite_agent_steps_from_start, visit_agent_steps,
};
pub use run_status::{RunHold, RunStatusEvent, RunStatusRefused};
pub use step_context::{
    StepContextBundle, StepContextError, SubagentContextSpec, compile_step_context,
    step_provider_and_model,
};
pub use workflow_run::{
    AttemptBanner, DiffFileChange, DiffLine, DiffLineKind, LaneDiff, QuestionRound, RunDetailTab,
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
