//! Code-first, 4-layer workflow, composite, agent, and skill definitions.
//!
//! Bruk resolves definitions strictly from four deterministic layers with zero
//! user-global layer so workflow behavior never drifts across developer machines:
//!
//! 1. **Built-in** (`builtin/*`) — embedded into `factory-core`.
//! 2. **Installed modules** (`<module id>/*`) — the `definitions` the Bruk modules that are on
//!    contribute ([`ModuleDefinitions`]), in the order the module host loaded them.
//! 3. **Definition packs** (`<pack>/*`) — explicitly declared under `modules:` in
//!    `<project>/.agents/bruk/bruk.yaml`. The YAML key keeps its name for backward
//!    compatibility; everywhere else these are definition packs, not to be confused with
//!    installed Bruk modules.
//! 4. **Project** (`project/*`) — `<project>/.agents/bruk/`.
//!
//! Precedence for unqualified references is
//! `Project > Definition packs (last declared wins) > Installed modules (last loaded wins) >
//! Built-in`, so the repository always wins over what a module adds.
//! Qualified references (`<namespace>/<id>`, such as `acme.review-kit/security-reviewer`) pin
//! an exact layer.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};
use thiserror::Error;

use factory_config::mcp::ProjectMcpState;
use factory_module_api::{
    ModuleId,
    agent::{BRUK_MCP_SERVER, ToolPolicy},
    definitions::{DefinitionBundle, DefinitionKind, DefinitionSource},
};
use factory_types::{
    AgentProviderId, ClaudeModelOption, ExitField, ExitOperator, GateChoice, LoopRepeatMode,
    LoopWaitBetween, ProjectSandboxMode, ProviderLabel, WorkKind, is_retired_provider,
};

use crate::graph::{GraphProblem, WorkflowGraph};
use crate::shell_safety::{
    ShellStepProblem, shell_step_problems, shell_step_problems_with_catalog,
    workflow_shell_step_problems,
};
use crate::step_context::{TemplateRef, template_expressions};

/// Relative root directory for project-checked-in Bruk definitions.
pub const BRUK_CONFIG_DIR: &str = ".agents/bruk";
/// Relative directory for project workflows inside [`BRUK_CONFIG_DIR`].
pub const BRUK_WORKFLOWS_SUBDIR: &str = "workflows";
/// Relative directory for project composites inside [`BRUK_CONFIG_DIR`].
pub const BRUK_COMPOSITES_SUBDIR: &str = "composites";
/// Relative directory for project agents inside [`BRUK_CONFIG_DIR`].
pub const BRUK_AGENTS_SUBDIR: &str = "agents";
/// Relative directory for project skills inside [`BRUK_CONFIG_DIR`].
pub const BRUK_SKILLS_SUBDIR: &str = "skills";
/// Manifest filename inside a project or definition pack Bruk config root.
pub const BRUK_MANIFEST_FILE: &str = "bruk.yaml";
/// Namespace assigned to built-in definitions embedded in Bruk.
pub const BUILTIN_NAMESPACE: &str = "builtin";
/// Namespace assigned to project-local definitions under `<project>/.agents/bruk/`.
pub const PROJECT_NAMESPACE: &str = "project";

const DEFAULT_MANIFEST_SCHEMA_VERSION: u32 = 1;

const BUILTIN_AGENT_FILES: &[(&str, &str)] = &[
    ("planner", include_str!("../builtins/agents/planner.md")),
    (
        "implementer",
        include_str!("../builtins/agents/implementer.md"),
    ),
    ("reviewer", include_str!("../builtins/agents/reviewer.md")),
    ("pr-author", include_str!("../builtins/agents/pr-author.md")),
];

const BUILTIN_SKILL_FILES: &[(&str, &str)] = &[
    (
        "minimal-diffs",
        include_str!("../builtins/skills/minimal-diffs.md"),
    ),
    (
        "test-verification",
        include_str!("../builtins/skills/test-verification.md"),
    ),
];

const BUILTIN_COMPOSITE_FILES: &[(&str, &str)] = &[
    (
        "fix-until-tests-pass",
        include_str!("../builtins/composites/fix-until-tests-pass.yaml"),
    ),
    (
        "review-and-open-pr",
        include_str!("../builtins/composites/review-and-open-pr.yaml"),
    ),
];

const BUILTIN_WORKFLOW_FILES: &[(&str, &str)] = &[
    (
        "fix-issue",
        include_str!("../builtins/workflows/fix-issue.yaml"),
    ),
    (
        "review-pr",
        include_str!("../builtins/workflows/review-pr.yaml"),
    ),
];

/// Errors produced when loading, parsing, resolving, or saving Bruk definitions.
#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("invalid identifier '{0}': expected lowercase letters, digits, '-' or '_'")]
    InvalidIdentifier(String),
    #[error("invalid step id '{0}': expected lowercase letters, digits, '-' or '_'")]
    InvalidStepId(String),
    #[error("invalid namespace '{0}': reserved or malformed definition pack name")]
    InvalidModuleName(String),
    #[error("failed to read '{path}': {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write '{path}': {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse YAML in '{path}': {message}")]
    YamlParse { path: String, message: String },
    #[error("failed to serialize YAML: {0}")]
    YamlSerialize(String),
    #[error("invalid Markdown frontmatter in '{path}': {message}")]
    Frontmatter { path: String, message: String },
    #[error("definition pack '{name}' could not be loaded: {message}")]
    ModuleLoad { name: String, message: String },
    #[error("agent '{0}' was not found in catalog")]
    AgentNotFound(String),
    #[error("cyclic agent `extends` chain detected: {0}")]
    AgentExtendsCycle(String),
    #[error("agent '{agent}' extends missing base agent '{base}'")]
    AgentExtendsNotFound { agent: String, base: String },
    #[error(transparent)]
    ShellStep(#[from] ShellStepProblem),
    #[error(
        "module step '{step}' uses '{uses}', which isn't a module's step type: write it as '<module id>/<step type id>'"
    )]
    InvalidModuleStep { step: String, uses: String },
    #[error("max_concurrent_subagents must be a whole number of at least 1, not {0}")]
    SubagentsAtOnce(String),
    /// An approval gate's `choices:` can't be offered (BRUK-171): see [`invalid_gate_choices`].
    #[error("approval gate '{step}' {reason}")]
    InvalidGateChoice { step: String, reason: String },
    /// A branch's case ids can't be told apart (BRUK-173): see [`invalid_branch_cases`].
    #[error("branch '{step}' {reason}")]
    InvalidBranchCase { step: String, reason: String },
    /// A parallel block's lanes or settings can't be run as written (BRUK-175): see
    /// [`invalid_parallel_blocks`].
    #[error("parallel block '{step}' {reason}")]
    InvalidParallel { step: String, reason: String },
    #[error("max_parallel_steps must be a whole number from 1 to 16, not {0}")]
    ParallelStepsAtOnce(String),
}

/// Which layer supplied a definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "layer", rename_all = "snake_case")]
pub enum DefinitionOrigin {
    #[default]
    BuiltIn,
    /// A definition pack declared in `bruk.yaml` (named `Module` from before installed Bruk
    /// modules had definitions of their own).
    Module {
        name: String,
        source: String,
        file_path: PathBuf,
    },
    Project {
        file_path: PathBuf,
    },
    /// An installed Bruk module's `definitions` ([`ModuleDefinitions`]).
    InstalledModule {
        module_id: String,
        module_name: String,
    },
}

impl DefinitionOrigin {
    /// Canonical namespace for this layer (`"builtin"`, definition pack name, `"project"`, or
    /// an installed module's id).
    pub fn namespace(&self) -> &str {
        match self {
            Self::BuiltIn => BUILTIN_NAMESPACE,
            Self::Module { name, .. } => name.as_str(),
            Self::Project { .. } => PROJECT_NAMESPACE,
            Self::InstalledModule { module_id, .. } => module_id.as_str(),
        }
    }

    /// Compact label displayed in UI badges. A module's definitions carry its badge
    /// (`"Module · Review Kit"`), so they're never mistaken for Bruk's own or the repository's.
    pub fn badge_label(&self) -> String {
        match self {
            Self::BuiltIn => "Built-in".to_owned(),
            Self::Module { name, .. } => format!("Definition pack · {name}"),
            Self::Project { .. } => "Project".to_owned(),
            Self::InstalledModule { module_name, .. } => format!("Module · {module_name}"),
        }
    }

    /// Whether an installed Bruk module contributed this definition.
    pub fn is_installed_module(&self) -> bool {
        matches!(self, Self::InstalledModule { .. })
    }

    /// Whether editing this definition must copy-on-write into `<project>/.agents/bruk/`.
    pub fn is_read_only(&self) -> bool {
        !matches!(self, Self::Project { .. })
    }

    /// Formats `<namespace>/<id>`.
    pub fn canonical_id(&self, id: &str) -> String {
        format!("{}/{id}", self.namespace())
    }

    /// Relative display path for project settings & inspector footers.
    ///
    /// A definition loaded from a file shows that file's name; `file_name` stands in for a
    /// built-in, or a definition that has no file yet.
    pub fn display_path(&self, kind_subdir: &str, file_name: &str) -> String {
        let file_name = match self {
            Self::BuiltIn | Self::InstalledModule { .. } => None,
            Self::Module { file_path, .. } | Self::Project { file_path } => {
                file_path.file_name().and_then(|name| name.to_str())
            }
        }
        .unwrap_or(file_name);
        match self {
            Self::BuiltIn => format!("builtin/{kind_subdir}/{file_name}"),
            Self::Module { name, .. } => format!("{name}/{kind_subdir}/{file_name}"),
            Self::Project { .. } => format!("{BRUK_CONFIG_DIR}/{kind_subdir}/{file_name}"),
            Self::InstalledModule { module_id, .. } => {
                format!("{module_id}/{kind_subdir}/{file_name}")
            }
        }
    }
}

/// Parsed reference to a definition (either unqualified `"reviewer"` or qualified `"acme/reviewer"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DefinitionRef {
    pub namespace: Option<String>,
    pub id: String,
}

impl DefinitionRef {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((ns, id)) = trimmed.split_once('/') {
            let ns = ns.trim();
            let id = id.trim();
            if ns.is_empty() || id.is_empty() || id.contains('/') {
                return None;
            }
            Some(Self {
                namespace: Some(ns.to_owned()),
                id: id.to_owned(),
            })
        } else {
            Some(Self {
                namespace: None,
                id: trimmed.to_owned(),
            })
        }
    }
}

fn default_schema_version() -> u32 {
    DEFAULT_MANIFEST_SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

fn default_input_type() -> String {
    "string".to_owned()
}

fn default_max_attempts() -> u32 {
    3
}

/// Project or definition pack manifest loaded from `<project>/.agents/bruk/bruk.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrukManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Definition packs, read from the `modules:` key (named so for backward compatibility).
    #[serde(default)]
    pub modules: Vec<ModuleDecl>,
}

impl Default for BrukManifest {
    fn default() -> Self {
        Self {
            schema_version: DEFAULT_MANIFEST_SCHEMA_VERSION,
            modules: Vec::new(),
        }
    }
}

/// One definition pack declared under `modules:` in `bruk.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDecl {
    pub name: String,
    pub source: ModuleSource,
}

/// Where a definition pack's definitions are loaded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ModuleSource {
    /// Local directory path (relative paths resolve against the project root).
    Path { path: String },
}

impl<'de> Deserialize<'de> for ModuleSource {
    /// Reads a `path:` source. A `git:` source is refused by name rather than as an
    /// untagged-enum mismatch: definition packs load only from a folder on disk.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(expecting = "a definition pack source with `path:`")]
        struct RawModuleSource {
            path: Option<String>,
            git: Option<IgnoredAny>,
        }

        let raw = RawModuleSource::deserialize(deserializer)?;
        if raw.git.is_some() {
            return Err(serde::de::Error::custom(GIT_MODULE_SOURCE_UNSUPPORTED));
        }
        raw.path
            .map(|path| Self::Path { path })
            .ok_or_else(|| serde::de::Error::missing_field("path"))
    }
}

/// Why a `git:` definition pack source in `bruk.yaml` doesn't load.
const GIT_MODULE_SOURCE_UNSUPPORTED: &str = "Git definition packs aren't supported; clone the \
    repository and set the pack's `path:` to its folder";

impl ModuleSource {
    pub fn display_source(&self) -> String {
        let Self::Path { path } = self;
        path.clone()
    }
}

/// Tool allow/deny list declared in an agent definition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentToolsPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

impl AgentToolsPolicy {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }
}

/// The lists as an agent session takes them, which the host and the agent's module apply.
impl From<&AgentToolsPolicy> for factory_module_api::agent::ToolPolicy {
    fn from(tools: &AgentToolsPolicy) -> Self {
        Self::new(tools.allow.iter().cloned(), tools.deny.iter().cloned())
    }
}

/// YAML frontmatter of `agents/<id>.md`.
///
/// Keys it doesn't know load and are kept in `unknown` to be reported, not refused: other tools
/// read these files too, and may have keys of their own.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgentFrontmatter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extends: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_provider",
        skip_serializing_if = "Option::is_none"
    )]
    provider: Option<AgentProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sandbox: Option<ProjectSandboxMode>,
    #[serde(default, skip_serializing_if = "AgentToolsFrontmatter::is_empty")]
    tools: AgentToolsFrontmatter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subagents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    include_repo_instructions: Option<bool>,
    /// MCP servers this agent needs; when set, it gets only these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mcp: Vec<String>,
    /// From before the project's MCP file became the only MCP source; still read, and ignored.
    #[serde(default, rename = "mcp_sources", skip_serializing)]
    _mcp_sources: IgnoredAny,
    /// Keys Bruk doesn't read.
    #[serde(flatten, skip_serializing)]
    unknown: BTreeMap<String, IgnoredAny>,
}

/// `tools:` in an agent's frontmatter: an [`AgentToolsPolicy`], and the keys under it Bruk
/// doesn't read.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgentToolsFrontmatter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deny: Vec<String>,
    #[serde(flatten, skip_serializing)]
    unknown: BTreeMap<String, IgnoredAny>,
}

impl AgentToolsFrontmatter {
    fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }
}

/// Raw agent definition parsed from `agents/<id>.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDef {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Optional base agent reference for strictly additive inheritance.
    pub extends: Option<String>,
    pub provider: Option<AgentProviderId>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub sandbox: Option<ProjectSandboxMode>,
    pub tools: AgentToolsPolicy,
    pub skills: Vec<String>,
    pub subagents: Vec<String>,
    pub include_repo_instructions: Option<bool>,
    /// MCP servers this agent needs (`mcp:`); empty means every server in the project's file.
    #[serde(default)]
    pub mcp: Vec<String>,
    pub instructions: String,
    #[serde(skip)]
    pub origin: DefinitionOrigin,
}

impl AgentDef {
    pub fn canonical_id(&self) -> String {
        self.origin.canonical_id(&self.id)
    }

    /// Parses an `agents/<id>.md` Markdown + YAML frontmatter file.
    pub fn parse_markdown(
        fallback_id: &str,
        raw: &str,
        origin: DefinitionOrigin,
        source_path: &str,
    ) -> Result<Self, CatalogError> {
        Self::parse_markdown_and_unknown_keys(fallback_id, raw, origin, source_path)
            .map(|(agent, _)| agent)
    }

    /// [`Self::parse_markdown`], and the frontmatter keys Bruk doesn't read (`tools.<key>` for
    /// one under `tools:`), which do nothing. They're returned to be reported rather than refused,
    /// since other tools read these files too.
    fn parse_markdown_and_unknown_keys(
        fallback_id: &str,
        raw: &str,
        origin: DefinitionOrigin,
        source_path: &str,
    ) -> Result<(Self, Vec<String>), CatalogError> {
        let (yaml, body) = split_frontmatter(raw, source_path)?;
        let fm: AgentFrontmatter = if yaml.trim().is_empty() {
            AgentFrontmatter::default()
        } else {
            serde_saphyr::from_str(&yaml).map_err(|err| CatalogError::YamlParse {
                path: source_path.to_owned(),
                message: err.to_string(),
            })?
        };
        let id = fm
            .id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_id.to_owned());
        validate_identifier(&id)?;
        let name = fm
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| title_case_slug(&id));
        let unknown_keys = fm
            .unknown
            .into_keys()
            .chain(
                fm.tools
                    .unknown
                    .into_keys()
                    .map(|key| format!("tools.{key}")),
            )
            .collect();

        let agent = Self {
            id,
            name,
            description: fm.description.trim().to_owned(),
            extends: fm
                .extends
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            provider: fm.provider,
            model: fm
                .model
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            reasoning_effort: fm
                .reasoning_effort
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            sandbox: fm.sandbox,
            tools: AgentToolsPolicy {
                allow: fm.tools.allow,
                deny: fm.tools.deny,
            },
            skills: dedup_strings(fm.skills),
            subagents: dedup_strings(fm.subagents),
            include_repo_instructions: fm.include_repo_instructions,
            mcp: dedup_strings(fm.mcp),
            instructions: body.trim().to_owned(),
            origin,
        };
        Ok((agent, unknown_keys))
    }

    /// Serializes this agent definition back to Markdown with YAML frontmatter.
    pub fn to_markdown(&self) -> Result<String, CatalogError> {
        let fm = AgentFrontmatter {
            id: Some(self.id.clone()),
            name: Some(self.name.clone()),
            description: self.description.clone(),
            extends: self.extends.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            sandbox: self.sandbox,
            tools: AgentToolsFrontmatter {
                allow: self.tools.allow.clone(),
                deny: self.tools.deny.clone(),
                ..AgentToolsFrontmatter::default()
            },
            skills: self.skills.clone(),
            subagents: self.subagents.clone(),
            include_repo_instructions: self.include_repo_instructions,
            mcp: self.mcp.clone(),
            ..AgentFrontmatter::default()
        };
        let yaml = serde_saphyr::to_string(&fm)
            .map_err(|err| CatalogError::YamlSerialize(err.to_string()))?;
        let body = self.instructions.trim();
        if body.is_empty() {
            Ok(format!("---\n{yaml}---\n"))
        } else {
            Ok(format!("---\n{yaml}---\n\n{body}\n"))
        }
    }
}

/// Fully resolved agent produced after applying any additive `extends` inheritance chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAgent {
    pub id: String,
    pub canonical_id: String,
    pub name: String,
    pub description: String,
    pub origin: DefinitionOrigin,
    /// Ordered canonical IDs from root base agent to this leaf agent.
    pub lineage: Vec<String>,
    pub provider: Option<AgentProviderId>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub sandbox: Option<ProjectSandboxMode>,
    pub tools: AgentToolsPolicy,
    pub skills: Vec<String>,
    pub subagents: Vec<String>,
    /// Whether repo-checked-in `CLAUDE.md` / `AGENTS.md` files remain active (default `true`).
    pub include_repo_instructions: bool,
    /// MCP servers the agent (and its bases) need; empty means every server in the project's
    /// file.
    pub mcp: Vec<String>,
    pub instructions: String,
    /// Non-fatal notices (e.g., child tried to change an already-set base scalar under `extends`).
    pub notices: Vec<String>,
}

/// YAML frontmatter of `skills/<id>.md` or `skills/<id>/SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct SkillFrontmatter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
}

/// Reusable focused instruction snippet injected only when referenced by an agent or step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    #[serde(skip)]
    pub origin: DefinitionOrigin,
}

impl SkillDef {
    pub fn canonical_id(&self) -> String {
        self.origin.canonical_id(&self.id)
    }

    pub fn parse_markdown(
        fallback_id: &str,
        raw: &str,
        origin: DefinitionOrigin,
        source_path: &str,
    ) -> Result<Self, CatalogError> {
        let (yaml, body) = split_frontmatter(raw, source_path)?;
        let fm: SkillFrontmatter = if yaml.trim().is_empty() {
            SkillFrontmatter::default()
        } else {
            serde_saphyr::from_str(&yaml).map_err(|err| CatalogError::YamlParse {
                path: source_path.to_owned(),
                message: err.to_string(),
            })?
        };
        let id = fm
            .id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_id.to_owned());
        validate_identifier(&id)?;
        let name = fm
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| title_case_slug(&id));

        Ok(Self {
            id,
            name,
            description: fm.description.trim().to_owned(),
            instructions: body.trim().to_owned(),
            origin,
        })
    }
}

/// What Validate says of a workflow whose file still has `triggers:`.
pub const TRIGGERS_DO_NOTHING: &str = "Its file has `triggers:`, which does nothing: a workflow runs from its inputs, with Run… or through intake for an issue or pull request. Saving it in the editor leaves `triggers:` out.";

/// The `type` of a workflow input that takes an issue: a run of the workflow gets the issue's
/// number, title and body through it.
pub const ISSUE_INPUT_TYPE: &str = "issue";

/// What an input of type `issue` named `<name>` gives besides the issue itself:
/// `{{ inputs.<name>.number }}`, `.key` (how Bruk names the issue: its source's key, as
/// `MKT-12`, or else `#<number>`), `.title` and `.body`.
pub const ISSUE_INPUT_FIELDS: &[&str] = &["number", "key", "title", "body"];

/// Fields available on a `pull_request` input.
pub const PULL_REQUEST_INPUT_FIELDS: &[&str] =
    &["number", "key", "title", "body", "url", "branch", "base"];

/// The run title includes the work kind, reference and title, or just the workflow name
/// when no work item was selected.
pub const RUN_TITLE_INPUT: &str = "run.title";

/// Typed input parameter declaration on a workflow or composite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputParamDef {
    #[serde(default = "default_input_type")]
    pub r#type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl InputParamDef {
    /// Whether it takes an issue (`type: issue`) rather than text.
    pub fn is_issue(&self) -> bool {
        self.work_kind() == Some(WorkKind::Issue)
    }

    /// The kind of work this input accepts, or None for a text input.
    pub fn work_kind(&self) -> Option<WorkKind> {
        self.r#type.trim().to_ascii_lowercase().parse().ok()
    }

    /// Whether a run has to be given it: it's required and has no default.
    pub fn needs_value(&self) -> bool {
        self.required && self.default.is_none()
    }
}

/// One of a workflow's inputs, as Run… asks for it and intake fills it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowInputSpec {
    pub name: String,
    /// The work accepted by this input. Text inputs have no work kind.
    #[serde(default)]
    pub work_kind: Option<WorkKind>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl WorkflowInputSpec {
    /// A text input named `name`, neither required nor with a default.
    pub fn text(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            work_kind: None,
            required: false,
            default: None,
            description: String::new(),
        }
    }

    /// An input named `name` that takes an issue.
    pub fn issue(name: impl Into<String>) -> Self {
        Self {
            work_kind: Some(WorkKind::Issue),
            ..Self::text(name)
        }
    }

    pub fn pull_request(name: impl Into<String>) -> Self {
        Self {
            work_kind: Some(WorkKind::PullRequest),
            ..Self::text(name)
        }
    }

    pub fn type_label(&self) -> &'static str {
        match self.work_kind {
            Some(WorkKind::Issue) => "issue",
            Some(WorkKind::PullRequest) => "pull request",
            None => "text",
        }
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn with_default(mut self, default: impl Into<String>) -> Self {
        self.default = Some(default.into());
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Whether a run has to be given it: it's required and has no default.
    pub fn needs_value(&self) -> bool {
        self.required && self.default.is_none()
    }
}

/// Why an issue can't run a workflow whose inputs are `inputs`, if it can't, to follow "An issue
/// can't run it: ": intake sends an issue only to a workflow with an input of type `issue`,
/// which gets the issue, and no other required input without a default.
pub fn issue_problem(inputs: &[WorkflowInputSpec]) -> Option<String> {
    intake_problem(inputs, WorkKind::Issue)
}

/// Intake fills the first matching input by name. All remaining inputs must
/// be optional or have defaults, even if they take the same kind of work.
pub fn intake_problem(inputs: &[WorkflowInputSpec], kind: WorkKind) -> Option<String> {
    let Some(target) = inputs.iter().find(|input| input.work_kind == Some(kind)) else {
        return Some(format!("it has no input of type {}", kind.as_str()));
    };
    inputs
        .iter()
        .filter(|input| input.name != target.name)
        .find(|input| input.needs_value())
        .map(|input| format!("its input '{}' is required and has no default", input.name))
}

/// A `{{ }}` expression in one of a workflow's steps that reads an input the workflow doesn't
/// declare: it would read nothing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("step '{step}' reads '{{{{ {expression} }}}}', an input the workflow doesn't declare")]
pub struct UndeclaredInput {
    /// The step's name.
    pub step: String,
    /// The expression, as written.
    pub expression: String,
}

/// A condition on what a step gave: a loop's exit conditions, judged after each attempt, and a
/// branch's cases (BRUK-173) are written alike. `field` is any output the step gives
/// ([`ExitField`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionDef {
    pub step: String,
    pub field: ExitField,
    pub operator: ExitOperator,
    pub expected: String,
}

impl ConditionDef {
    /// It as a diagram, the editor and a run's failure say it: `steps.test.exit_code = 0`.
    pub fn text(&self) -> String {
        format!(
            "steps.{}.{} {} {}",
            self.step,
            self.field.value(),
            self.operator.symbol(),
            self.expected
        )
    }
}

/// When a branch's case holds (BRUK-173): written as a list, when every one of its conditions
/// does (and always, with none); written `{ any: [ … ] }`, when one of them does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseWhen {
    All(Vec<ConditionDef>),
    Any(Vec<ConditionDef>),
}

impl Default for CaseWhen {
    fn default() -> Self {
        Self::All(Vec::new())
    }
}

impl CaseWhen {
    /// Its conditions, in order.
    pub fn conditions(&self) -> &[ConditionDef] {
        match self {
            Self::All(conditions) | Self::Any(conditions) => conditions,
        }
    }

    /// Whether it has no conditions. A branch's case with none always holds, but a loop's
    /// `stop_conditions:` with none never stops it: check this first (BRUK-226).
    pub fn is_empty(&self) -> bool {
        self.conditions().is_empty()
    }

    /// Whether one condition holding is enough.
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any(_))
    }

    /// Whether it holds, with `holds` saying whether each condition does.
    pub fn holds(&self, holds: impl Fn(&ConditionDef) -> bool) -> bool {
        match self {
            Self::All(conditions) => conditions.iter().all(holds),
            Self::Any(conditions) => conditions.iter().any(holds),
        }
    }
}

impl Serialize for CaseWhen {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::All(conditions) => conditions.serialize(serializer),
            Self::Any(conditions) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("any", conditions)?;
                map.end()
            }
        }
    }
}

/// The key `{ any: [ … ] }` has, so a misspelt one fails to load.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnyConditionsFile {
    any: Vec<ConditionDef>,
}

impl<'de> Deserialize<'de> for CaseWhen {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WhenVisitor;

        impl<'de> serde::de::Visitor<'de> for WhenVisitor {
            type Value = CaseWhen;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a list of conditions, or `{ any: [ … ] }`")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                seq: A,
            ) -> Result<Self::Value, A::Error> {
                Vec::<ConditionDef>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))
                    .map(CaseWhen::All)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                AnyConditionsFile::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(|file| CaseWhen::Any(file.any))
            }
        }

        deserializer.deserialize_any(WhenVisitor)
    }
}

/// What `{{ steps.<branch>.case }}` is once its branch ran its `else:` (BRUK-173).
pub const ELSE_CASE: &str = "else";

/// One of a branch's cases (BRUK-173): when it holds, and the steps it runs then.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchCaseDef {
    /// What `{{ steps.<branch>.case }}` gives once the branch takes it; with none, `case-<n>`,
    /// its place among the branch's cases from 1 ([`BranchNodeDef::case_id`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub when: CaseWhen,
    #[serde(default)]
    pub steps: Vec<WorkflowNodeDef>,
}

/// A branch (BRUK-173): it runs the steps of the first of its `cases` that holds, or, when none
/// does, its `else:`, and with neither nothing, and the run goes on after it. The steps of the
/// cases it doesn't take are skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchNodeDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub cases: Vec<BranchCaseDef>,
    /// The steps it runs when none of its cases holds; `None` without `else:`.
    #[serde(default, rename = "else", skip_serializing_if = "Option::is_none")]
    pub else_steps: Option<Vec<WorkflowNodeDef>>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

impl BranchNodeDef {
    /// What `{{ steps.<branch>.case }}` gives once it takes its case `index` (from 0): the case's
    /// id, or `case-<n>` for one without, `n` from 1.
    pub fn case_id(&self, index: usize) -> String {
        match self.cases.get(index).and_then(|case| case.id.as_deref()) {
            Some(id) => id.to_owned(),
            None => format!("case-{}", index + 1),
        }
    }
}

/// When a parallel block is done (BRUK-175): once every lane has finished (`all`), once one
/// lane succeeds (`first`), when Bruk stops the others, or once every lane has finished and its
/// `pick:` steps chose one (`pick`, BRUK-178).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinMode {
    /// Done once every lane has finished; it fails when a lane fails.
    #[default]
    All,
    /// Done once one lane succeeds, when Bruk stops the others; it fails when every lane fails.
    First,
    /// Done once every lane has finished and its `pick:` steps named one of those that succeeded,
    /// whose changes alone it keeps (BRUK-178); it fails when every lane fails, or when the pick
    /// names no lane that succeeded.
    Pick,
}

impl JoinMode {
    /// How a workflow writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::First => "first",
            Self::Pick => "pick",
        }
    }
}

/// What a parallel block under `join: all` does with its other lanes once one fails (BRUK-175).
/// Either way the block fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneFailure {
    /// Bruk stops the other lanes at once.
    #[default]
    Cancel,
    /// The other lanes finish first, and their results are there for the block's `on_failure:`
    /// and the run view.
    Wait,
}

impl LaneFailure {
    /// How a workflow writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Wait => "wait",
        }
    }
}

/// One of a parallel block's lanes (BRUK-175): its id, unique within its block, and the steps it
/// runs, one after another, while the block's other lanes run theirs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneDef {
    /// What `{{ steps.<block>.lanes.<lane>.status }}` and the like name it by, and its place in the
    /// paths of its steps (`checks/lint-lane/lint`). It's checked as a branch's case ids are
    /// ([`invalid_parallel_blocks`]).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub steps: Vec<WorkflowNodeDef>,
}

/// A parallel block (BRUK-175): it runs its `lanes` at once, each its own steps one after another,
/// and is done as its `join` says. Under `join: all`, `on_lane_failure` says whether a lane that
/// fails stops the others at once or lets them finish. Lanes don't read each other's steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParallelNodeDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub join: JoinMode,
    /// Only under `join: all`, where unset is [`LaneFailure::Cancel`]; Validate refuses it under
    /// any other `join`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_lane_failure: Option<LaneFailure>,
    #[serde(default)]
    pub lanes: Vec<LaneDef>,
    /// What runs once every lane has finished, under `join: pick` (BRUK-178), when one of them
    /// succeeded: steps that choose the lane whose changes the block keeps, reading
    /// `{{ steps.<block>.lanes }}` and each lane's fields. The last of them names it: an approval
    /// gate written `choices: lanes` by the choice a person picks, or an agent or shell step by its
    /// output, trimmed ([`Self::pick_output`]). They work in the directory the block works in, which
    /// no lane changed. Validate warns about them under any other `join`, where they never run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pick: Vec<WorkflowNodeDef>,
    /// What runs once its lanes' changes conflict as its join brings them in (BRUK-177), under
    /// `join: all`: steps that resolve the conflicts, or have a person or an agent do so, in the
    /// directory the changes went into, conflict markers included. Once they're done, the run goes
    /// on after the block when no conflict is left, and is held as Merge conflict when one is; one
    /// of them that fails fails the block. With none, a conflict holds the run for a person.
    /// Validate warns about it under `join: first`, where nothing can conflict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_merge_conflict: Vec<WorkflowNodeDef>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

impl ParallelNodeDef {
    /// What a lane that fails does to the others under `join: all`.
    pub fn lane_failure(&self) -> LaneFailure {
        self.on_lane_failure.unwrap_or_default()
    }

    /// The place (from 0) of its lane `id`.
    pub fn lane_index(&self, id: &str) -> Option<usize> {
        self.lanes.iter().position(|lane| lane.id == id)
    }

    /// What names the lane its `pick:` steps keep (BRUK-178), as `<step>.<field>`: the `choice`
    /// of the last of them when it's an approval gate written `choices: lanes`, or the `output`
    /// of an agent or shell step, its reply or what it printed, read trimmed. `None` when it has
    /// no `pick:` steps, or they end with another step, which can't name a lane (Validate refuses
    /// both under `join: pick`).
    pub fn pick_output(&self) -> Option<String> {
        self.pick.last()?.lane_output()
    }
}

/// How a run goes on once an `on_failure:` handler's steps are done (BRUK-170).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandlerThen {
    /// The failure goes on outwards, to the handler of the block around the step or block that
    /// failed, and fails the run once no handler is left.
    #[default]
    Fail,
    /// The run goes on after the step or block that failed.
    Continue,
}

/// The one way `on_failure:` is written, as the error for a bare list of steps under it says.
pub const ON_FAILURE_FORM: &str = "`on_failure:` is `{ steps: [ … ], then: fail }` (or `then: continue`), not a bare list of steps";

/// A step's or block's `on_failure:` handler (BRUK-170): the steps that run once it fails, and
/// how the run goes on after them. It is always written `{ steps: …, then: … }`: a bare list of
/// steps is refused, saying so ([`ON_FAILURE_FORM`]).
///
/// A failure goes to the nearest handler outwards: the step's own, then each enclosing block's.
/// Directly inside a loop, `then:` has no effect: the handler runs and the attempt goes on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FailureHandlerDef {
    pub steps: Vec<WorkflowNodeDef>,
    /// How the run goes on once its steps are done; `None` when it isn't written, which is
    /// [`HandlerThen::Fail`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub then: Option<HandlerThen>,
}

impl FailureHandlerDef {
    /// How the run goes on once its steps are done.
    pub fn then(&self) -> HandlerThen {
        self.then.unwrap_or_default()
    }
}

/// The keys an `on_failure:` may have, so a misspelt one fails to load.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureHandlerFile {
    #[serde(default)]
    steps: Vec<WorkflowNodeDef>,
    #[serde(default)]
    then: Option<HandlerThen>,
}

impl<'de> Deserialize<'de> for FailureHandlerDef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HandlerVisitor;

        impl<'de> serde::de::Visitor<'de> for HandlerVisitor {
            type Value = FailureHandlerDef;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("`{ steps: [ … ], then: fail | continue }`")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                _: A,
            ) -> Result<Self::Value, A::Error> {
                Err(serde::de::Error::custom(ON_FAILURE_FORM))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                let file = FailureHandlerFile::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(FailureHandlerDef {
                    steps: file.steps,
                    then: file.then,
                })
            }
        }

        deserializer.deserialize_any(HandlerVisitor)
    }
}

/// Agent invocation step, run by the agent's module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTaskStepDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Any module's agent, by id; one Bruk no longer offers (`open_router`) is refused.
    #[serde(
        default,
        deserialize_with = "deserialize_provider",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<AgentProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    /// MCP servers this step needs, on top of its agent's; when set, it gets only these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<String>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// Deterministic shell command step run inside the workflow checkout.
///
/// `command` runs with `/bin/sh -c` after rendering, so it may only take text the workflow's
/// author wrote (see [`crate::shell_safety`]). Anything else reaches the command through `env`:
/// each value is rendered and set as that variable in the command's environment, where the
/// command reads it as data (`"$PROMPT"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellCommandStepDef {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// `false` says the command doesn't change the run's files (BRUK-175), so it can run in a
    /// parallel block's read-only lane. Bruk checks after it runs: what it changed is put back and
    /// the step fails, naming the files. Unset, it may change them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<bool>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

impl ShellCommandStepDef {
    /// Whether it may change the run's files: unless it says `writes: false`.
    pub fn writes(&self) -> bool {
        self.writes != Some(false)
    }
}

/// Human review / approval gate that suspends the run and posts to Inbox.
///
/// It offers Approve and Request Changes, or its own `choices` in their place (BRUK-171), and
/// always Stop Run. It gives the steps after it the person's `choice` (`approve`,
/// `request_changes` or a choice's id) and the note they sent with it as its `output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalGateStepDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub prompt: String,
    /// Its own choices, offered in place of Approve and Request Changes; none offers those two.
    /// Each choice's id is an identifier no other of its choices has, and each has a label
    /// ([`invalid_gate_choices`]). Written `choices: lanes` in a parallel block's `pick:` steps
    /// (BRUK-178), it offers one for each of the block's lanes that succeeded instead.
    #[serde(default, skip_serializing_if = "GateChoices::is_none")]
    pub choices: GateChoices,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// What an approval gate offers in place of Approve and Request Changes: its own choices
/// (BRUK-171), none for a gate that offers those two, or, written `choices: lanes` in a parallel
/// block's `pick:` steps (BRUK-178), one for each of the block's lanes that succeeded, which Bruk
/// works out as the gate opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateChoices {
    /// The gate's own, as the workflow lists them.
    Listed(Vec<GateChoice>),
    /// One for each lane that succeeded of the parallel block whose `pick:` steps the gate is in.
    Lanes,
}

/// How a workflow writes [`GateChoices::Lanes`].
pub const LANES_CHOICES: &str = "lanes";

impl Default for GateChoices {
    fn default() -> Self {
        Self::Listed(Vec::new())
    }
}

impl From<Vec<GateChoice>> for GateChoices {
    fn from(choices: Vec<GateChoice>) -> Self {
        Self::Listed(choices)
    }
}

impl GateChoices {
    /// The gate's own choices; none for one written `choices: lanes`, whose come from its block.
    pub fn listed(&self) -> &[GateChoice] {
        match self {
            Self::Listed(choices) => choices,
            Self::Lanes => &[],
        }
    }

    /// Whether it is written `choices: lanes`.
    pub fn is_lanes(&self) -> bool {
        matches!(self, Self::Lanes)
    }

    /// Whether the gate offers Approve and Request Changes: it lists no choices of its own.
    pub fn is_none(&self) -> bool {
        matches!(self, Self::Listed(choices) if choices.is_empty())
    }
}

impl Serialize for GateChoices {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Listed(choices) => choices.serialize(serializer),
            Self::Lanes => serializer.serialize_str(LANES_CHOICES),
        }
    }
}

impl<'de> Deserialize<'de> for GateChoices {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChoicesVisitor;

        impl<'de> serde::de::Visitor<'de> for ChoicesVisitor {
            type Value = GateChoices;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a list of `{ id, label }` choices, or `lanes`")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                seq: A,
            ) -> Result<Self::Value, A::Error> {
                Vec::<GateChoice>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))
                    .map(GateChoices::Listed)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value == LANES_CHOICES {
                    return Ok(GateChoices::Lanes);
                }
                Err(E::custom(format!(
                    "`choices: {value}` isn't a list of `{{ id, label }}` choices, or `lanes` (a parallel block's lanes, in its `pick:` steps)"
                )))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(GateChoices::default())
            }
        }

        deserializer.deserialize_any(ChoicesVisitor)
    }
}

/// Invocation of a reusable composite subgraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeStepDef {
    pub id: String,
    pub name: String,
    pub uses: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<String, String>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// Repeat container wrapping one or more child steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopNodeDef {
    pub id: String,
    pub name: String,
    #[serde(default = "default_repeat_mode")]
    pub repeat: LoopRepeatMode,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// How long a run waits before each attempt after the first.
    #[serde(default = "default_wait_between")]
    pub wait_between: LoopWaitBetween,
    #[serde(default = "default_true")]
    pub pass_previous_outputs: bool,
    #[serde(default)]
    pub discard_file_changes: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exit_conditions: Vec<ConditionDef>,
    /// Conditions that, once an attempt fails, end the loop at once as failed (BRUK-226).
    /// Written as a branch case's `when:` is; none never stops it.
    #[serde(default, skip_serializing_if = "CaseWhen::is_empty")]
    pub stop_conditions: CaseWhen,
    #[serde(default)]
    pub steps: Vec<WorkflowNodeDef>,
    /// What runs once it fails, out of attempts or stopped, and how the run goes on after that
    /// (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

fn default_repeat_mode() -> LoopRepeatMode {
    LoopRepeatMode::UntilCheckPasses
}

fn default_wait_between() -> LoopWaitBetween {
    LoopWaitBetween::None
}

/// Posts a comment back to the linked GitHub issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommentOnIssueStepDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub body: String,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// Updates labels / status on the linked issue, through the project's issue source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetIssueStatusStepDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_labels: Vec<String>,
    /// Moves the issue to this state or column, in the issue source's own words (GitHub:
    /// `open`, `closed` or `not_planned`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// Opens a pull request via `gh pr create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenPullRequestStepDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// A step of a type a Bruk module contributes (`step.type`), run by that module.
///
/// `uses` names the type as `<module id>/<step type id>` (`acme.chat/post`), and `with` sets its
/// inputs. Text in `with` is rendered (`{{ steps.plan.output }}`) before the module gets it, as
/// data: it never reaches a shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleStepDef {
    pub id: String,
    pub name: String,
    pub uses: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<String, serde_json::Value>,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

impl ModuleStepDef {
    /// The module and step type `uses` names, when it's `<module id>/<step type id>`.
    pub fn step_type(&self) -> Option<(ModuleId, factory_module_api::StepTypeId)> {
        factory_module_api::steps::split_step_type_uses(&self.uses)
    }
}

/// Fails on purpose, with its `message:` filled in (BRUK-170): its failure goes to the nearest
/// `on_failure:` outwards, as any step's does, so a run can decide at run time whether it goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailStepDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub message: String,
    /// What runs once it fails, and how the run goes on after that (BRUK-170).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<FailureHandlerDef>,
}

/// Executable node in a workflow or composite YAML document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowNodeDef {
    AgentTask(AgentTaskStepDef),
    ShellCommand(ShellCommandStepDef),
    ApprovalGate(ApprovalGateStepDef),
    Composite(CompositeStepDef),
    Loop(LoopNodeDef),
    CommentOnIssue(CommentOnIssueStepDef),
    SetIssueStatus(SetIssueStatusStepDef),
    OpenPullRequest(OpenPullRequestStepDef),
    /// Fails on purpose (BRUK-170).
    Fail(FailStepDef),
    /// A step of a type a module contributes (`step.type`).
    ModuleStep(ModuleStepDef),
    /// Runs the steps of the first of its cases that holds (BRUK-173).
    Branch(BranchNodeDef),
    /// Runs its lanes at once (BRUK-175).
    Parallel(ParallelNodeDef),
}

impl WorkflowNodeDef {
    pub fn id(&self) -> &str {
        match self {
            Self::AgentTask(s) => &s.id,
            Self::ShellCommand(s) => &s.id,
            Self::ApprovalGate(s) => &s.id,
            Self::Composite(s) => &s.id,
            Self::Loop(l) => &l.id,
            Self::CommentOnIssue(s) => &s.id,
            Self::SetIssueStatus(s) => &s.id,
            Self::OpenPullRequest(s) => &s.id,
            Self::Fail(s) => &s.id,
            Self::ModuleStep(s) => &s.id,
            Self::Branch(b) => &b.id,
            Self::Parallel(p) => &p.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::AgentTask(s) => &s.name,
            Self::ShellCommand(s) => &s.name,
            Self::ApprovalGate(s) => &s.name,
            Self::Composite(s) => &s.name,
            Self::Loop(l) => &l.name,
            Self::CommentOnIssue(s) => &s.name,
            Self::SetIssueStatus(s) => &s.name,
            Self::OpenPullRequest(s) => &s.name,
            Self::Fail(s) => &s.name,
            Self::ModuleStep(s) => &s.name,
            Self::Branch(b) => &b.name,
            Self::Parallel(p) => &p.name,
        }
    }

    /// What kind of step it is, as a workflow's `kind:` names it, or for a module step the step
    /// type its `uses:` names; `None` for a module step whose `uses:` names none.
    pub fn step_kind(&self) -> Option<factory_module_api::steps::StepKind> {
        use factory_module_api::steps::StepKind;
        Some(match self {
            Self::AgentTask(_) => StepKind::AgentTask,
            Self::ShellCommand(_) => StepKind::ShellCommand,
            Self::ApprovalGate(_) => StepKind::ApprovalGate,
            Self::Composite(_) => StepKind::Composite,
            Self::Loop(_) => StepKind::Loop,
            Self::CommentOnIssue(_) => StepKind::CommentOnIssue,
            Self::SetIssueStatus(_) => StepKind::SetIssueStatus,
            Self::OpenPullRequest(_) => StepKind::OpenPullRequest,
            Self::Fail(_) => StepKind::Fail,
            Self::Branch(_) => StepKind::Branch,
            Self::Parallel(_) => StepKind::Parallel,
            Self::ModuleStep(step) => {
                let (module, step_type) = step.step_type()?;
                StepKind::module(module, step_type)
            }
        })
    }

    /// Its `on_failure:` handler, if it has one (BRUK-170).
    pub fn on_failure(&self) -> Option<&FailureHandlerDef> {
        self.on_failure_slot().as_ref()
    }

    /// Its `on_failure:` handler, to set or take.
    pub fn on_failure_mut(&mut self) -> &mut Option<FailureHandlerDef> {
        match self {
            Self::AgentTask(s) => &mut s.on_failure,
            Self::ShellCommand(s) => &mut s.on_failure,
            Self::ApprovalGate(s) => &mut s.on_failure,
            Self::Composite(s) => &mut s.on_failure,
            Self::Loop(l) => &mut l.on_failure,
            Self::CommentOnIssue(s) => &mut s.on_failure,
            Self::SetIssueStatus(s) => &mut s.on_failure,
            Self::OpenPullRequest(s) => &mut s.on_failure,
            Self::Fail(s) => &mut s.on_failure,
            Self::ModuleStep(s) => &mut s.on_failure,
            Self::Branch(b) => &mut b.on_failure,
            Self::Parallel(p) => &mut p.on_failure,
        }
    }

    fn on_failure_slot(&self) -> &Option<FailureHandlerDef> {
        match self {
            Self::AgentTask(s) => &s.on_failure,
            Self::ShellCommand(s) => &s.on_failure,
            Self::ApprovalGate(s) => &s.on_failure,
            Self::Composite(s) => &s.on_failure,
            Self::Loop(l) => &l.on_failure,
            Self::CommentOnIssue(s) => &s.on_failure,
            Self::SetIssueStatus(s) => &s.on_failure,
            Self::OpenPullRequest(s) => &s.on_failure,
            Self::Fail(s) => &s.on_failure,
            Self::ModuleStep(s) => &s.on_failure,
            Self::Branch(b) => &b.on_failure,
            Self::Parallel(p) => &p.on_failure,
        }
    }

    /// The lists of steps inside it, as a block: a loop's steps, each of a branch's cases' and its
    /// `else:` (BRUK-173), or each of a parallel block's lanes' (BRUK-175). None for a step, and not
    /// its `on_failure:` steps, which are beside it.
    pub fn inner_step_lists(&self) -> Vec<&[WorkflowNodeDef]> {
        match self {
            Self::Loop(lp) => vec![lp.steps.as_slice()],
            Self::Branch(branch) => branch
                .cases
                .iter()
                .map(|case| case.steps.as_slice())
                .chain(branch.else_steps.as_deref())
                .collect(),
            Self::Parallel(block) => block
                .lanes
                .iter()
                .map(|lane| lane.steps.as_slice())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether it is a block, whose steps are inside it: a loop, a branch or a parallel block.
    pub fn is_block(&self) -> bool {
        matches!(self, Self::Loop(_) | Self::Branch(_) | Self::Parallel(_))
    }

    /// The lists of steps it holds itself, in the order they come: a loop's steps, each of a
    /// branch's cases' and its `else:` (BRUK-173), or each of a parallel block's lanes'
    /// (BRUK-175), then its handlers' steps ([`Self::handler_step_lists`]). A composite
    /// step's steps are its composite's, which the catalog has.
    pub fn step_lists(&self) -> Vec<&[WorkflowNodeDef]> {
        let mut lists = self.inner_step_lists();
        lists.extend(self.handler_step_lists());
        lists
    }

    /// What names a lane, as `<step>.<field>`, when it is the last of a parallel block's `pick:`
    /// steps (BRUK-178): an approval gate written `choices: lanes` by its `choice`, an agent or
    /// shell step by its `output`, read trimmed; `None` for any other step, which can't.
    pub fn lane_output(&self) -> Option<String> {
        match self {
            Self::ApprovalGate(gate) if gate.choices.is_lanes() => {
                Some(format!("{}.{}", gate.id, crate::graph::GATE_CHOICE_OUTPUT))
            }
            Self::AgentTask(AgentTaskStepDef { id, .. })
            | Self::ShellCommand(ShellCommandStepDef { id, .. }) => Some(format!("{id}.output")),
            _ => None,
        }
    }

    /// The lists of steps that run only once something happens to it, in the order they come: a
    /// parallel block's `pick:` steps (BRUK-178), once its lanes are done, its
    /// `on_merge_conflict:` steps (BRUK-177), once its lanes' changes conflict, then its
    /// `on_failure:` steps, once it fails. They render in the template scope it is in.
    pub fn handler_step_lists(&self) -> Vec<&[WorkflowNodeDef]> {
        let mut lists = Vec::new();
        if let Self::Parallel(block) = self {
            if !block.pick.is_empty() {
                lists.push(block.pick.as_slice());
            }
            if !block.on_merge_conflict.is_empty() {
                lists.push(block.on_merge_conflict.as_slice());
            }
        }
        if let Some(handler) = self.on_failure() {
            lists.push(handler.steps.as_slice());
        }
        lists
    }
}

/// Reusable multi-step subgraph loaded from `composites/<id>.yaml`.
///
/// It's read as a [`CompositeFile`], which refuses keys it doesn't know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CompositeFile")]
pub struct CompositeDef {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, InputParamDef>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    /// Its steps, in order, written `steps:`.
    #[serde(rename = "steps")]
    pub nodes: Vec<WorkflowNodeDef>,
    #[serde(skip)]
    pub origin: DefinitionOrigin,
}

/// The keys a composite file may have: [`CompositeDef`]'s, so a misspelt one fails to load
/// instead of doing nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompositeFile {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    inputs: BTreeMap<String, InputParamDef>,
    #[serde(default)]
    outputs: BTreeMap<String, String>,
    #[serde(default)]
    steps: Vec<WorkflowNodeDef>,
    /// From before the project's MCP file became the only MCP source; still read, and ignored.
    #[serde(default, rename = "mcp_sources")]
    _mcp_sources: IgnoredAny,
}

impl From<CompositeFile> for CompositeDef {
    fn from(file: CompositeFile) -> Self {
        Self {
            id: file.id,
            name: file.name,
            description: file.description,
            inputs: file.inputs,
            outputs: file.outputs,
            nodes: file.steps,
            origin: DefinitionOrigin::default(),
        }
    }
}

impl CompositeDef {
    pub fn canonical_id(&self) -> String {
        self.origin.canonical_id(&self.id)
    }

    pub fn parse_yaml(
        fallback_id: &str,
        raw: &str,
        origin: DefinitionOrigin,
        source_path: &str,
    ) -> Result<Self, CatalogError> {
        let mut parsed: Self =
            serde_saphyr::from_str(raw).map_err(|err| CatalogError::YamlParse {
                path: source_path.to_owned(),
                message: err.to_string(),
            })?;
        if parsed.id.trim().is_empty() {
            parsed.id = fallback_id.to_owned();
        } else {
            parsed.id = parsed.id.trim().to_owned();
        }
        validate_identifier(&parsed.id)?;
        check_step_ids(&parsed.nodes)?;
        check_shell_steps(&parsed.nodes)?;
        check_module_steps(&parsed.nodes)?;
        check_gate_choices(&parsed.nodes)?;
        check_branch_cases(&parsed.nodes)?;
        check_parallel_blocks(&parsed.nodes)?;
        if parsed.name.trim().is_empty() {
            parsed.name = title_case_slug(&parsed.id);
        }
        parsed.origin = origin;
        Ok(parsed)
    }

    pub fn to_yaml(&self) -> Result<String, CatalogError> {
        serde_saphyr::to_string(self).map_err(|err| CatalogError::YamlSerialize(err.to_string()))
    }
}

/// Top-level workflow loaded from `workflows/<id>.yaml`.
///
/// It's read as a [`WorkflowFile`], which refuses keys it doesn't know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WorkflowFile")]
pub struct WorkflowDef {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub draft: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, InputParamDef>,
    /// Its steps, in order, written `steps:` (BRUK-170; `nodes:` before).
    #[serde(rename = "steps")]
    pub nodes: Vec<WorkflowNodeDef>,
    /// How many subagents each of its agent steps runs at once, over the project's setting and
    /// Preferences' (`max_concurrent_subagents`); `None` leaves it to them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_subagents: Option<u32>,
    /// How many of a run's steps run at once, in its parallel blocks' lanes (BRUK-175), over the
    /// project's setting and Preferences' (`max_parallel_steps`, from 1 to 16); `None` leaves it
    /// to them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel_steps: Option<u32>,
    /// Whether its file has `triggers:`, from before a workflow ran only from its inputs: it's
    /// read and does nothing, Validate says so, and saving the workflow leaves it out.
    #[serde(skip)]
    pub has_triggers: bool,
    #[serde(skip)]
    pub origin: DefinitionOrigin,
}

/// The keys a workflow file may have: [`WorkflowDef`]'s, so a misspelt one fails to load
/// instead of doing nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowFile {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    draft: bool,
    /// From before a workflow ran only from its inputs; still read, and does nothing.
    #[serde(default)]
    triggers: Option<IgnoredAny>,
    #[serde(default)]
    inputs: BTreeMap<String, InputParamDef>,
    #[serde(default)]
    steps: Vec<WorkflowNodeDef>,
    #[serde(default, deserialize_with = "deserialize_subagents_at_once")]
    max_concurrent_subagents: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_parallel_steps_at_once")]
    max_parallel_steps: Option<u32>,
    /// From before the project's MCP file became the only MCP source; still read, and ignored.
    #[serde(default, rename = "mcp_sources")]
    _mcp_sources: IgnoredAny,
}

impl From<WorkflowFile> for WorkflowDef {
    fn from(file: WorkflowFile) -> Self {
        Self {
            id: file.id,
            name: file.name,
            description: file.description,
            draft: file.draft,
            inputs: file.inputs,
            nodes: file.steps,
            max_concurrent_subagents: file.max_concurrent_subagents,
            max_parallel_steps: file.max_parallel_steps,
            has_triggers: file.triggers.is_some(),
            origin: DefinitionOrigin::default(),
        }
    }
}

impl WorkflowDef {
    pub fn canonical_id(&self) -> String {
        self.origin.canonical_id(&self.id)
    }

    pub fn parse_yaml(
        fallback_id: &str,
        raw: &str,
        origin: DefinitionOrigin,
        source_path: &str,
    ) -> Result<Self, CatalogError> {
        let mut parsed: Self =
            serde_saphyr::from_str(raw).map_err(|err| CatalogError::YamlParse {
                path: source_path.to_owned(),
                message: err.to_string(),
            })?;
        if parsed.id.trim().is_empty() {
            parsed.id = fallback_id.to_owned();
        } else {
            parsed.id = parsed.id.trim().to_owned();
        }
        validate_identifier(&parsed.id)?;
        check_subagents_at_once(parsed.max_concurrent_subagents)?;
        check_parallel_steps_at_once(parsed.max_parallel_steps)?;
        check_step_ids(&parsed.nodes)?;
        check_workflow_shell_steps(&parsed)?;
        check_module_steps(&parsed.nodes)?;
        check_gate_choices(&parsed.nodes)?;
        check_branch_cases(&parsed.nodes)?;
        check_parallel_blocks(&parsed.nodes)?;
        if parsed.name.trim().is_empty() {
            parsed.name = title_case_slug(&parsed.id);
        }
        parsed.origin = origin;
        Ok(parsed)
    }

    pub fn to_yaml(&self) -> Result<String, CatalogError> {
        serde_saphyr::to_string(self).map_err(|err| CatalogError::YamlSerialize(err.to_string()))
    }

    /// Its inputs as Run… asks for them, by name.
    pub fn input_specs(&self) -> Vec<WorkflowInputSpec> {
        self.inputs
            .iter()
            .map(|(name, param)| WorkflowInputSpec {
                name: name.clone(),
                work_kind: param.work_kind(),
                required: param.required,
                default: param.default.clone(),
                description: param.description.clone(),
            })
            .collect()
    }

    /// The inputs whose values come from a work source.
    pub(crate) fn work_inputs(&self) -> Vec<String> {
        self.inputs
            .iter()
            .filter(|(_, param)| param.work_kind().is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The input that gets the issue a run is for: its first input of type `issue`, by name.
    pub fn issue_input(&self) -> Option<&str> {
        self.work_input(WorkKind::Issue)
    }

    pub fn work_input(&self, kind: WorkKind) -> Option<&str> {
        self.inputs
            .iter()
            .find(|(_, param)| param.work_kind() == Some(kind))
            .map(|(name, _)| name.as_str())
    }

    /// Why an issue can't run it, if it can't, to follow "An issue can't run it: " (see
    /// [`issue_problem`]).
    pub fn issue_problem(&self) -> Option<String> {
        self.intake_problem(WorkKind::Issue)
    }

    pub fn intake_problem(&self, kind: WorkKind) -> Option<String> {
        intake_problem(&self.input_specs(), kind)
    }

    /// The `{{ }}` expressions its steps render that read an input it doesn't declare, each
    /// once per step. A step reads its workflow's inputs, `run.title`, a work input's
    /// fields, and, in an agent step's prompt, the step's own
    /// `inputs`. A composite's steps read the composite's inputs, so only what a composite step
    /// passes in its `with:` counts.
    pub fn undeclared_input_references(&self) -> Vec<UndeclaredInput> {
        let mut found = Vec::new();
        undeclared_in_nodes(self, &self.nodes, &mut found);
        found
    }

    /// Counts executable leaf steps (expanding loop steps, each of a branch's cases' steps and
    /// each of a parallel block's lanes' steps, counting composites as 1 top-level step).
    pub fn step_count(&self) -> usize {
        self.nodes
            .iter()
            .map(|node| match node {
                WorkflowNodeDef::Loop(lp) => lp.steps.len().max(1),
                WorkflowNodeDef::Branch(_) | WorkflowNodeDef::Parallel(_) => node
                    .inner_step_lists()
                    .iter()
                    .map(|steps| steps.len())
                    .sum::<usize>()
                    .max(1),
                _ => 1,
            })
            .sum()
    }
}

/// Severity of a catalog validation diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Warning,
    Error,
}

/// Non-fatal or blocking diagnostic discovered while loading or validating a catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogDiagnostic {
    pub severity: DiagnosticSeverity,
    pub subject: String,
    pub message: String,
}

/// The agents steps run on and the models each offers, to check the models subagents ask for
/// against (BRUK-114): a subagent runs on its parent's agent, and on its parent's model when that
/// agent doesn't offer the one it asks for.
#[derive(Debug, Clone, Default)]
pub struct AgentModels {
    /// The agent a workflow step runs on when neither it nor its agent definition names one: its
    /// project's default. `None` leaves such a step's subagents' models unchecked.
    pub default_provider: Option<AgentProviderId>,
    /// Each agent's models, as its last check listed them.
    offered: BTreeMap<AgentProviderId, Vec<ClaudeModelOption>>,
}

impl AgentModels {
    /// No models known, with `default_provider` for steps that name no agent.
    pub fn new(default_provider: Option<AgentProviderId>) -> Self {
        Self {
            default_provider,
            offered: BTreeMap::new(),
        }
    }

    /// Adds the models `provider` offers.
    pub fn with_offered(mut self, provider: AgentProviderId, models: &[ClaudeModelOption]) -> Self {
        self.offered.insert(provider, models.to_vec());
        self
    }

    /// Whether `provider` offers `model`, by its value or its name, as a subagent's session picks
    /// it. `None` until the agent has listed models: until then a model is unknown, not missing.
    pub fn offers(&self, provider: &AgentProviderId, model: &str) -> Option<bool> {
        let models = self
            .offered
            .get(provider)
            .filter(|models| !models.is_empty())?;
        Some(models.iter().any(|offered| {
            offered.value.eq_ignore_ascii_case(model)
                || offered.display_name.eq_ignore_ascii_case(model)
        }))
    }
}

/// Something wrong with one of the subagents an agent declares (BRUK-114).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentProblem {
    /// No agent has its id: a step or chat with the agent that declares it fails.
    Unknown { subagent: String },
    /// Its definition doesn't resolve (its `extends` is broken): the same.
    Unresolved { subagent: String, error: String },
    /// Its `skills:` names a skill no definition has: a step or chat with the agent that declares
    /// it fails, as it does for one of the agent's own skills.
    UnknownSkill { subagent: String, skill: String },
    /// It declares subagents of its own, which it never gets: there's one level only.
    DeclaresSubagents { subagent: String, own: Vec<String> },
    /// It asks for a model the agent it runs on doesn't offer, so it runs on its parent's.
    ModelNotOffered {
        subagent: String,
        model: String,
        provider: AgentProviderId,
    },
    /// The agent's own deny rules could be about the tools of Bruk's own MCP server (`mcp__bruk`,
    /// `mcp__*`), which start its subagents and wait for them. Bruk doesn't apply them to those
    /// tools (and leaves them out of Claude's settings), so its subagents still work.
    DeniesBrukTools { rules: Vec<String> },
}

impl SubagentProblem {
    /// An error for a subagent that can't run, a warning for one that runs other than it says.
    pub fn severity(&self) -> DiagnosticSeverity {
        match self {
            Self::Unknown { .. } | Self::Unresolved { .. } | Self::UnknownSkill { .. } => {
                DiagnosticSeverity::Error
            }
            Self::DeclaresSubagents { .. }
            | Self::ModelNotOffered { .. }
            | Self::DeniesBrukTools { .. } => DiagnosticSeverity::Warning,
        }
    }
}

impl fmt::Display for SubagentProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { subagent } => write!(f, "references unknown subagent '{subagent}'"),
            Self::Unresolved { subagent, error } => {
                write!(f, "subagent '{subagent}' can't be used: {error}")
            }
            Self::UnknownSkill { subagent, skill } => {
                write!(
                    f,
                    "subagent '{subagent}' references unknown skill '{skill}'"
                )
            }
            Self::DeclaresSubagents { subagent, own } => write!(
                f,
                "subagent '{subagent}' declares subagents of its own ({}), which are ignored: a subagent can't hand work to subagents",
                own.join(", ")
            ),
            Self::ModelNotOffered {
                subagent,
                model,
                provider,
            } => write!(
                f,
                "{} doesn't offer the model '{model}' that subagent '{subagent}' asks for, so it runs on its parent's model",
                provider.label()
            ),
            Self::DeniesBrukTools { rules } => {
                let quoted: Vec<String> = rules.iter().map(|rule| format!("`{rule}`")).collect();
                let (rules, cover) = match quoted.split_last() {
                    Some((last, [])) => (format!("deny rule {last}"), "covers"),
                    Some((last, rest)) => (
                        format!("deny rules {} and {last}", rest.join(", ")),
                        "cover",
                    ),
                    None => ("deny rules".to_owned(), "cover"),
                };
                write!(
                    f,
                    "the agent's tool {rules} {cover} `{BRUK_MCP_SERVER}`, Bruk's own MCP server, whose tools start the agent's subagents and wait for them, so Bruk doesn't apply {} to those tools",
                    if quoted.len() == 1 { "it" } else { "them" }
                )
            }
        }
    }
}

/// The definitions an installed Bruk module contributes (`definitions`), as the module host has
/// them for a module that is on, to read into a catalog with
/// [`BrukCatalog::load_for_project_with_modules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDefinitions {
    /// The module's id, which is its definitions' namespace (`acme.review-kit`).
    pub module_id: ModuleId,
    /// The module's name, for its badge (`Review Kit`).
    pub module_name: String,
    pub bundle: DefinitionBundle,
}

impl ModuleDefinitions {
    pub fn new(
        module_id: ModuleId,
        module_name: impl Into<String>,
        bundle: DefinitionBundle,
    ) -> Self {
        Self {
            module_id,
            module_name: module_name.into(),
            bundle,
        }
    }
}

/// A definition read from a module, before it's added to the catalog.
enum ModuleDefinition {
    Agent(AgentDef),
    Skill(SkillDef),
    Composite(CompositeDef),
    Workflow(WorkflowDef),
}

impl ModuleDefinition {
    fn id(&self) -> &str {
        match self {
            Self::Agent(agent) => &agent.id,
            Self::Skill(skill) => &skill.id,
            Self::Composite(composite) => &composite.id,
            Self::Workflow(workflow) => &workflow.id,
        }
    }
}

/// Status summary for a definition pack declared in `bruk.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedModuleInfo {
    pub name: String,
    pub source: String,
    pub resolved_dir: Option<PathBuf>,
    pub loaded: bool,
    pub error: Option<String>,
}

/// What didn't load into a catalog: a definition file of one of the four kinds, `bruk.yaml`, a
/// definition pack, or an installed module's definitions as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnloadedKind {
    Agent,
    Skill,
    Composite,
    Workflow,
    /// `bruk.yaml`, so none of the definition packs it declares load either.
    Manifest,
    /// A definition pack `bruk.yaml` declares, none of whose definitions load.
    Pack,
    /// An installed module's definitions, none of which load.
    Module,
}

impl UnloadedKind {
    /// The kind as the app names it (`"Workflow"`, `"Definition pack"`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Skill => "Skill",
            Self::Composite => "Composite",
            Self::Workflow => "Workflow",
            Self::Manifest => "bruk.yaml",
            Self::Pack => "Definition pack",
            Self::Module => "Module",
        }
    }

    /// Whether it can take workflows with it: a workflow or composite file, `bruk.yaml`, a
    /// definition pack or a module's definitions. Project Settings › Workflows lists these among
    /// the project's workflows.
    pub fn affects_workflows(self) -> bool {
        !matches!(self, Self::Agent | Self::Skill)
    }
}

/// Something that didn't load into a catalog, and why (BRUK-142): a definition file, `bruk.yaml`,
/// a definition pack or an installed module's definitions. It's left out of the catalog, so the
/// Workflows page lists each one, Project Settings › Workflows those that can take workflows with
/// them, and Validate one that a workflow's steps name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnloadedDefinition {
    pub kind: UnloadedKind,
    /// The namespace it would have been in: `project`, a definition pack's name or a module's id.
    pub namespace: String,
    /// The id it would have had: the one its file declares, else its file's name (a skill in
    /// `skills/<id>/SKILL.md`, its folder's). Empty for `bruk.yaml`, a definition pack or a
    /// module.
    pub id: String,
    /// Where it is, as the app shows it: `.agents/bruk/workflows/ship.yaml`, a definition pack's
    /// file under the pack's name (`acme/workflows/ship.yaml`), a module's under its id
    /// (`acme.review-kit/workflows/ship.yaml`); a definition pack's source; or a module's name.
    pub path: String,
    /// Why it didn't load, as a sentence without its full stop.
    pub reason: String,
}

impl UnloadedDefinition {
    /// What it is, as the Workflows page and Project Settings name it: a file's path, `Definition
    /// pack 'acme' (../acme)` or `The module Review Kit's definitions`.
    pub fn label(&self) -> String {
        match self.kind {
            UnloadedKind::Pack => format!("Definition pack '{}' ({})", self.namespace, self.path),
            UnloadedKind::Module => format!("The module {}'s definitions", self.path),
            _ => self.path.clone(),
        }
    }
}

/// The folder a layer of definitions is read from, to name a file of it that doesn't load.
struct LayerFiles<'a> {
    root: &'a Path,
    /// What the app shows for `root`: `.agents/bruk` for the project's own, a definition pack's
    /// name for its.
    shown_root: String,
    namespace: String,
}

impl<'a> LayerFiles<'a> {
    fn new(root: &'a Path, origin: &DefinitionOrigin) -> Self {
        let shown_root = match origin {
            DefinitionOrigin::Project { .. } => BRUK_CONFIG_DIR.to_owned(),
            other => other.namespace().to_owned(),
        };
        Self {
            root,
            shown_root,
            namespace: origin.namespace().to_owned(),
        }
    }

    /// `file_path` as the app shows it: `.agents/bruk/workflows/ship.yaml`.
    fn shown(&self, file_path: &Path) -> String {
        match file_path.strip_prefix(self.root) {
            Ok(relative) => format!("{}/{}", self.shown_root, relative.display()),
            Err(_) => file_path.display().to_string(),
        }
    }
}

/// Unified 4-layer catalog (`Built-in -> Installed modules -> Definition packs -> Project`) for
/// one project.
#[derive(Debug, Clone, Default)]
pub struct BrukCatalog {
    pub project_root: Option<PathBuf>,
    pub manifest: BrukManifest,
    /// The definition packs `bruk.yaml` declares (named from before installed Bruk modules had
    /// definitions of their own).
    pub loaded_modules: Vec<LoadedModuleInfo>,
    /// The ids of the installed Bruk modules whose definitions loaded, in load order, which is
    /// also the order they win in.
    pub installed_modules: Vec<String>,
    pub load_diagnostics: Vec<CatalogDiagnostic>,
    /// What didn't load, and why: definition files, `bruk.yaml`, definition packs and modules'
    /// definitions. Each also has its diagnostic in [`Self::load_diagnostics`].
    pub unloaded: Vec<UnloadedDefinition>,
    /// The project's MCP servers (`.agents/mcp_config.json`, else `.mcp.json`), read from the
    /// project's checkout when the catalog loads, to report a broken file. Steps and chat turns
    /// read the file from their own working directory.
    pub project_mcp: ProjectMcpState,

    /// All definitions indexed by canonical `<namespace>/<id>`.
    agents_by_canonical: BTreeMap<String, AgentDef>,
    skills_by_canonical: BTreeMap<String, SkillDef>,
    composites_by_canonical: BTreeMap<String, CompositeDef>,
    workflows_by_canonical: BTreeMap<String, WorkflowDef>,

    /// Effective winning canonical ID for each unqualified `<id>`.
    effective_agents: BTreeMap<String, String>,
    effective_skills: BTreeMap<String, String>,
    effective_composites: BTreeMap<String, String>,
    effective_workflows: BTreeMap<String, String>,

    /// The frontmatter keys Bruk doesn't read in each agent's file, by its canonical id.
    agent_unknown_keys: BTreeMap<String, Vec<String>>,
}

impl BrukCatalog {
    /// Loads only the embedded built-in layer (`builtin/*`).
    pub fn builtin_only() -> Self {
        Self::builtin_with_modules(&[])
    }

    /// Loads the built-in layer and the definitions of the installed modules in `modules`, for
    /// where there is no project to read.
    pub fn builtin_with_modules(modules: &[ModuleDefinitions]) -> Self {
        let mut catalog = Self::default();
        catalog.load_builtins();
        catalog.load_module_definitions(modules);
        catalog
    }

    /// Loads the catalog for `project_root` without any installed module's definitions
    /// (`Built-in -> Definition packs -> Project`).
    pub fn load_for_project(project_root: impl AsRef<Path>) -> Self {
        Self::load_for_project_with_modules(project_root, &[])
    }

    /// Loads the full 4-layer catalog (`Built-in -> Installed modules -> Definition packs ->
    /// Project`) for `project_root`, with the definitions of the installed modules in `modules`
    /// (those that are on, in load order).
    pub fn load_for_project_with_modules(
        project_root: impl AsRef<Path>,
        modules: &[ModuleDefinitions],
    ) -> Self {
        let project_root = project_root.as_ref().to_path_buf();
        let mut catalog = Self {
            project_root: Some(project_root.clone()),
            ..Self::default()
        };

        // Layer 1: Built-in defaults compiled into Bruk.
        catalog.load_builtins();

        let project_config_dir = project_root.join(BRUK_CONFIG_DIR);
        let manifest_path = project_config_dir.join(BRUK_MANIFEST_FILE);
        if manifest_path.is_file() {
            match fs::read_to_string(&manifest_path) {
                Ok(raw) => match serde_saphyr::from_str::<BrukManifest>(&raw) {
                    Ok(manifest) => {
                        catalog.manifest = manifest;
                    }
                    Err(err) => {
                        catalog.load_diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: manifest_path.display().to_string(),
                            message: format!("Invalid bruk.yaml manifest: {err}"),
                        });
                        catalog.push_unloaded_manifest(parser_reason(&err.to_string()));
                    }
                },
                Err(err) => {
                    catalog.load_diagnostics.push(CatalogDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        subject: manifest_path.display().to_string(),
                        message: format!("Could not read bruk.yaml: {err}"),
                    });
                    catalog.push_unloaded_manifest(format!("It can't be read: {err}"));
                }
            }
        }

        // Layer 2: Installed modules' definitions. They load after the manifest is read, since a
        // namespace the repository's definition packs use is the repository's.
        catalog.load_module_definitions(modules);

        // Layer 3: Definition packs declared under `modules:` in
        // `<project>/.agents/bruk/bruk.yaml`.
        let modules = catalog.manifest.modules.clone();
        for module in modules {
            if let Err(err) = validate_module_name(&module.name) {
                catalog.load_diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: format!("module:{}", module.name),
                    message: err.to_string(),
                });
                catalog.push_unloaded_pack(&module, &err);
                catalog.loaded_modules.push(LoadedModuleInfo {
                    name: module.name.clone(),
                    source: module.source.display_source(),
                    resolved_dir: None,
                    loaded: false,
                    error: Some(err.to_string()),
                });
                continue;
            }

            match resolve_module_directory(&project_root, &module) {
                Ok(module_dir) => {
                    catalog.load_directory_layer(&module_dir, |file_path| {
                        DefinitionOrigin::Module {
                            name: module.name.clone(),
                            source: module.source.display_source(),
                            file_path,
                        }
                    });
                    catalog.loaded_modules.push(LoadedModuleInfo {
                        name: module.name,
                        source: module.source.display_source(),
                        resolved_dir: Some(module_dir),
                        loaded: true,
                        error: None,
                    });
                }
                Err(err) => {
                    catalog.load_diagnostics.push(CatalogDiagnostic {
                        severity: DiagnosticSeverity::Warning,
                        subject: format!("module:{}", module.name),
                        message: err.to_string(),
                    });
                    catalog.push_unloaded_pack(&module, &err);
                    catalog.loaded_modules.push(LoadedModuleInfo {
                        name: module.name,
                        source: module.source.display_source(),
                        resolved_dir: None,
                        loaded: false,
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        // Layer 4: Project-specific definitions in `<project>/.agents/bruk/`.
        if project_config_dir.is_dir() {
            catalog.load_directory_layer(&project_config_dir, |file_path| {
                DefinitionOrigin::Project { file_path }
            });
        }

        catalog.project_mcp = factory_config::mcp::load_project_mcp(&project_root);
        if let ProjectMcpState::Invalid { file, message, .. } = &catalog.project_mcp {
            catalog.load_diagnostics.push(CatalogDiagnostic {
                severity: DiagnosticSeverity::Error,
                subject: file.relative_path().to_owned(),
                message: format!("{message}; none of the project's MCP servers load"),
            });
        }

        if catalog.load_diagnostics.is_empty() {
            log::debug!(
                "catalog.loaded root={} workflows={} agents={} skills={} packs={} modules={}",
                project_root.display(),
                catalog.effective_workflows.len(),
                catalog.effective_agents.len(),
                catalog.effective_skills.len(),
                catalog.loaded_modules.len(),
                catalog.installed_modules.len(),
            );
        } else {
            log::warn!(
                "catalog.loaded_with_diagnostics root={} workflows={} agents={} diagnostics={}",
                project_root.display(),
                catalog.effective_workflows.len(),
                catalog.effective_agents.len(),
                catalog.load_diagnostics.len(),
            );
        }

        catalog
    }

    fn load_builtins(&mut self) {
        for &(id, raw) in BUILTIN_AGENT_FILES {
            let path = format!("builtin/agents/{id}.md");
            let (agent, unknown_keys) = AgentDef::parse_markdown_and_unknown_keys(
                id,
                raw,
                DefinitionOrigin::BuiltIn,
                &path,
            )
            .expect("embedded builtin agent must be valid");
            self.push_unknown_agent_keys(&path, &agent, &unknown_keys);
            self.insert_agent(agent);
        }
        for &(id, raw) in BUILTIN_SKILL_FILES {
            let path = format!("builtin/skills/{id}.md");
            let skill = SkillDef::parse_markdown(id, raw, DefinitionOrigin::BuiltIn, &path)
                .expect("embedded builtin skill must be valid");
            self.insert_skill(skill);
        }
        for &(id, raw) in BUILTIN_COMPOSITE_FILES {
            let path = format!("builtin/composites/{id}.yaml");
            let composite = CompositeDef::parse_yaml(id, raw, DefinitionOrigin::BuiltIn, &path)
                .expect("embedded builtin composite must be valid");
            self.insert_composite(composite);
        }
        for &(id, raw) in BUILTIN_WORKFLOW_FILES {
            let path = format!("builtin/workflows/{id}.yaml");
            let workflow = WorkflowDef::parse_yaml(id, raw, DefinitionOrigin::BuiltIn, &path)
                .expect("embedded builtin workflow must be valid");
            self.insert_workflow(workflow);
        }
    }

    /// Adds the definitions of installed modules, in load order, each under its module's id. A
    /// module whose id the repository already uses as a namespace (a definition pack's name, or
    /// `builtin` or `project`) adds none, since the repository's definitions win. Each definition
    /// is read and checked as the same file in a repository would be.
    fn load_module_definitions(&mut self, modules: &[ModuleDefinitions]) {
        for module in modules {
            let namespace = module.module_id.as_str();
            let taken_by_pack = self
                .manifest
                .modules
                .iter()
                .any(|pack| pack.name == namespace && validate_module_name(&pack.name).is_ok());
            let reason = if namespace == BUILTIN_NAMESPACE || namespace == PROJECT_NAMESPACE {
                Some(format!(
                    "'{namespace}' is a namespace Bruk keeps for itself"
                ))
            } else if taken_by_pack {
                Some(format!(
                    "this project's bruk.yaml declares a definition pack named '{namespace}', and the \
                     repository's definitions win"
                ))
            } else if self.installed_modules.iter().any(|id| id == namespace) {
                Some(format!(
                    "another module already added definitions under '{namespace}'"
                ))
            } else {
                None
            };
            if let Some(reason) = reason {
                log::warn!(
                    "catalog.module_definitions_skipped module={namespace} reason={reason:?}"
                );
                self.load_diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    subject: format!("{namespace}/"),
                    message: format!(
                        "The definitions of the module {} don't load: {reason}.",
                        module.module_name
                    ),
                });
                self.unloaded.push(UnloadedDefinition {
                    kind: UnloadedKind::Module,
                    namespace: namespace.to_owned(),
                    id: String::new(),
                    path: module.module_name.clone(),
                    reason: capitalized(&reason),
                });
                continue;
            }
            self.installed_modules.push(namespace.to_owned());
            let origin = DefinitionOrigin::InstalledModule {
                module_id: namespace.to_owned(),
                module_name: module.module_name.clone(),
            };
            for kind in DefinitionKind::ALL {
                for source in module.bundle.of_kind(kind) {
                    self.load_module_definition(kind, source, &origin, &module.module_name);
                }
            }
        }
    }

    /// Reads one of a module's definitions and adds it, or reports why it doesn't load.
    fn load_module_definition(
        &mut self,
        kind: DefinitionKind,
        source: &DefinitionSource,
        origin: &DefinitionOrigin,
        module_name: &str,
    ) {
        let path = format!(
            "{}/{}/{}.{}",
            origin.namespace(),
            kind.folder(),
            source.id,
            kind.extension()
        );
        let (id, text, origin) = (source.id.as_str(), source.source.as_str(), origin.clone());
        let namespace = origin.namespace().to_owned();
        let (unloaded_kind, parsed) = match kind {
            DefinitionKind::Agent => (
                UnloadedKind::Agent,
                AgentDef::parse_markdown_and_unknown_keys(id, text, origin, &path).map(
                    |(agent, unknown_keys)| {
                        self.push_unknown_agent_keys(&path, &agent, &unknown_keys);
                        ModuleDefinition::Agent(agent)
                    },
                ),
            ),
            DefinitionKind::Skill => (
                UnloadedKind::Skill,
                SkillDef::parse_markdown(id, text, origin, &path).map(ModuleDefinition::Skill),
            ),
            DefinitionKind::Composite => (
                UnloadedKind::Composite,
                CompositeDef::parse_yaml(id, text, origin, &path).map(ModuleDefinition::Composite),
            ),
            DefinitionKind::Workflow => (
                UnloadedKind::Workflow,
                WorkflowDef::parse_yaml(id, text, origin, &path).map(ModuleDefinition::Workflow),
            ),
            other => {
                self.load_diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    subject: path,
                    message: format!(
                        "The module {module_name} adds a {other}, which this Bruk doesn't read."
                    ),
                });
                return;
            }
        };
        let definition = match parsed {
            Ok(definition) => definition,
            Err(err) => {
                log::warn!("catalog.module_definition_invalid path={path} error={err}");
                self.load_diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: path.clone(),
                    message: err.to_string(),
                });
                self.unloaded.push(UnloadedDefinition {
                    kind: unloaded_kind,
                    namespace,
                    id: id.to_owned(),
                    path,
                    reason: load_failure_reason(&err),
                });
                return;
            }
        };
        if definition.id() != id {
            self.load_diagnostics.push(CatalogDiagnostic {
                severity: DiagnosticSeverity::Error,
                subject: path.clone(),
                message: format!(
                    "The module {module_name} lists this {kind} as '{id}', but its id says '{}', \
                     so it doesn't load.",
                    definition.id()
                ),
            });
            self.unloaded.push(UnloadedDefinition {
                kind: unloaded_kind,
                namespace,
                id: id.to_owned(),
                path,
                reason: format!(
                    "The module {module_name} lists it as '{id}', but its id says '{}'",
                    definition.id()
                ),
            });
            return;
        }
        match definition {
            ModuleDefinition::Agent(agent) => self.insert_agent(agent),
            ModuleDefinition::Skill(skill) => self.insert_skill(skill),
            ModuleDefinition::Composite(composite) => self.insert_composite(composite),
            ModuleDefinition::Workflow(workflow) => self.insert_workflow(workflow),
        }
    }

    fn load_directory_layer(
        &mut self,
        root: &Path,
        make_origin: impl Fn(PathBuf) -> DefinitionOrigin,
    ) {
        let layer = LayerFiles::new(root, &make_origin(PathBuf::new()));

        // Agents: `<root>/agents/*.md`
        let agents_dir = root.join(BRUK_AGENTS_SUBDIR);
        for file_path in sorted_files_with_extensions(&agents_dir, &["md"]) {
            let fallback_id = file_stem_or_empty(&file_path);
            let kind = UnloadedKind::Agent;
            let Some(raw) = self.read_layer_file(&layer, kind, &file_path, &fallback_id) else {
                continue;
            };
            let display = file_path.display().to_string();
            match AgentDef::parse_markdown_and_unknown_keys(
                &fallback_id,
                &raw,
                make_origin(file_path.clone()),
                &display,
            ) {
                Ok((agent, unknown_keys)) => {
                    self.push_unknown_agent_keys(&display, &agent, &unknown_keys);
                    self.insert_agent(agent);
                }
                Err(err) => {
                    self.push_unparsed_file(&layer, kind, &file_path, &fallback_id, &raw, &err);
                }
            }
        }

        // Skills: `<root>/skills/*.md` and `<root>/skills/<id>/SKILL.md`
        let skills_dir = root.join(BRUK_SKILLS_SUBDIR);
        for (fallback_id, file_path) in sorted_skill_files(&skills_dir) {
            let kind = UnloadedKind::Skill;
            let Some(raw) = self.read_layer_file(&layer, kind, &file_path, &fallback_id) else {
                continue;
            };
            let display = file_path.display().to_string();
            match SkillDef::parse_markdown(
                &fallback_id,
                &raw,
                make_origin(file_path.clone()),
                &display,
            ) {
                Ok(skill) => self.insert_skill(skill),
                Err(err) => {
                    self.push_unparsed_file(&layer, kind, &file_path, &fallback_id, &raw, &err);
                }
            }
        }

        // Composites: `<root>/composites/*.yaml` or `*.yml`
        let composites_dir = root.join(BRUK_COMPOSITES_SUBDIR);
        for file_path in sorted_files_with_extensions(&composites_dir, &["yaml", "yml"]) {
            let fallback_id = file_stem_or_empty(&file_path);
            let kind = UnloadedKind::Composite;
            let Some(raw) = self.read_layer_file(&layer, kind, &file_path, &fallback_id) else {
                continue;
            };
            let display = file_path.display().to_string();
            match CompositeDef::parse_yaml(
                &fallback_id,
                &raw,
                make_origin(file_path.clone()),
                &display,
            ) {
                Ok(composite) => self.insert_composite(composite),
                Err(err) => {
                    self.push_unparsed_file(&layer, kind, &file_path, &fallback_id, &raw, &err);
                }
            }
        }

        // Workflows: `<root>/workflows/*.yaml` or `*.yml`
        let workflows_dir = root.join(BRUK_WORKFLOWS_SUBDIR);
        // The files that define each workflow id in this layer, in load order, by their full path
        // and as the app shows them. A later file replaces an earlier one with the same id, so an
        // id that more than one file uses is reported, and the files it ignores didn't load.
        // Replacing a workflow from an earlier layer is how overrides work, so that isn't.
        let mut workflow_files: BTreeMap<String, (String, Vec<(String, String)>)> = BTreeMap::new();
        for file_path in sorted_files_with_extensions(&workflows_dir, &["yaml", "yml"]) {
            let fallback_id = file_stem_or_empty(&file_path);
            let kind = UnloadedKind::Workflow;
            let Some(raw) = self.read_layer_file(&layer, kind, &file_path, &fallback_id) else {
                continue;
            };
            let display = file_path.display().to_string();
            match WorkflowDef::parse_yaml(
                &fallback_id,
                &raw,
                make_origin(file_path.clone()),
                &display,
            ) {
                Ok(workflow) => {
                    workflow_files
                        .entry(workflow.id.clone())
                        .or_insert_with(|| (workflow.canonical_id(), Vec::new()))
                        .1
                        .push((display, layer.shown(&file_path)));
                    self.insert_workflow(workflow);
                }
                Err(err) => {
                    self.push_unparsed_file(&layer, kind, &file_path, &fallback_id, &raw, &err);
                }
            }
        }
        for (id, (canonical, files)) in workflow_files {
            // Only an id that more than one file uses.
            let [ignored @ .., (loaded, loaded_shown)] = files.as_slice() else {
                continue;
            };
            if ignored.is_empty() {
                continue;
            }
            log::warn!(
                "catalog.duplicate_workflow_id id={id:?} loaded={loaded} files={}",
                files.len()
            );
            let all: Vec<&str> = files.iter().map(|(display, _)| display.as_str()).collect();
            self.load_diagnostics.push(CatalogDiagnostic {
                severity: DiagnosticSeverity::Warning,
                subject: canonical,
                message: format!(
                    "Workflow id '{id}' is used by more than one file: {}. Bruk loads {loaded} and \
                     ignores the others; give each workflow its own id.",
                    all.join(", ")
                ),
            });
            for (_, shown) in ignored {
                self.unloaded.push(UnloadedDefinition {
                    kind: UnloadedKind::Workflow,
                    namespace: layer.namespace.clone(),
                    id: id.clone(),
                    path: shown.clone(),
                    reason: format!(
                        "Its id, '{id}', is {loaded_shown}'s too, and Bruk loads that one. Give \
                         each workflow its own id"
                    ),
                });
            }
        }
    }

    /// Reads the file `file_path` of `layer`, of `kind`, or records that it doesn't load since
    /// it can't be read.
    fn read_layer_file(
        &mut self,
        layer: &LayerFiles<'_>,
        kind: UnloadedKind,
        file_path: &Path,
        fallback_id: &str,
    ) -> Option<String> {
        match fs::read_to_string(file_path) {
            Ok(raw) => Some(raw),
            Err(err) => {
                let path = layer.shown(file_path);
                log::warn!("catalog.definition_unreadable path={path} error={err}");
                self.load_diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: file_path.display().to_string(),
                    message: format!("Could not read {} file: {err}", kind.label().to_lowercase()),
                });
                self.unloaded.push(UnloadedDefinition {
                    kind,
                    namespace: layer.namespace.clone(),
                    id: fallback_id.to_owned(),
                    path,
                    reason: format!("It can't be read: {err}"),
                });
                None
            }
        }
    }

    /// Records that the file `file_path` of `layer`, of `kind`, which says `raw`, doesn't load,
    /// for `err`: under the id it declares, else `fallback_id`.
    fn push_unparsed_file(
        &mut self,
        layer: &LayerFiles<'_>,
        kind: UnloadedKind,
        file_path: &Path,
        fallback_id: &str,
        raw: &str,
        err: &CatalogError,
    ) {
        let path = layer.shown(file_path);
        log::warn!("catalog.definition_not_loaded path={path} error={err}");
        self.load_diagnostics.push(CatalogDiagnostic {
            severity: DiagnosticSeverity::Error,
            subject: file_path.display().to_string(),
            message: err.to_string(),
        });
        self.unloaded.push(UnloadedDefinition {
            kind,
            namespace: layer.namespace.clone(),
            id: declared_id(kind, raw).unwrap_or_else(|| fallback_id.to_owned()),
            path,
            reason: load_failure_reason(err),
        });
    }

    /// Records that the project's `bruk.yaml` doesn't load, for `reason`.
    fn push_unloaded_manifest(&mut self, reason: String) {
        self.unloaded.push(UnloadedDefinition {
            kind: UnloadedKind::Manifest,
            namespace: PROJECT_NAMESPACE.to_owned(),
            id: String::new(),
            path: format!("{BRUK_CONFIG_DIR}/{BRUK_MANIFEST_FILE}"),
            reason,
        });
    }

    /// Records that the definition pack `pack` doesn't load, for `err`.
    fn push_unloaded_pack(&mut self, pack: &ModuleDecl, err: &CatalogError) {
        self.unloaded.push(UnloadedDefinition {
            kind: UnloadedKind::Pack,
            namespace: pack.name.clone(),
            id: String::new(),
            path: pack.source.display_source(),
            reason: load_failure_reason(err),
        });
    }

    /// Warns about the frontmatter keys in the agent file `subject`, which defines `agent`, that
    /// Bruk doesn't read: they do nothing, so each is a misspelt key or one only another tool reads.
    fn push_unknown_agent_keys(&mut self, subject: &str, agent: &AgentDef, keys: &[String]) {
        if keys.is_empty() {
            self.agent_unknown_keys.remove(&agent.canonical_id());
            return;
        }
        self.agent_unknown_keys
            .insert(agent.canonical_id(), keys.to_vec());
        log::warn!("catalog.agent_unknown_keys path={subject} keys={keys:?}");
        let quoted: Vec<String> = keys.iter().map(|key| format!("'{key}'")).collect();
        self.load_diagnostics.push(CatalogDiagnostic {
            severity: DiagnosticSeverity::Warning,
            subject: subject.to_owned(),
            message: format!(
                "Bruk doesn't read {} in this agent's frontmatter, so {} nothing. Check for a \
                 misspelling; a key meant for another tool can stay.",
                quoted.join(", "),
                if keys.len() == 1 {
                    "it does"
                } else {
                    "they do"
                }
            ),
        });
    }

    fn insert_agent(&mut self, agent: AgentDef) {
        let canonical = agent.canonical_id();
        self.effective_agents
            .insert(agent.id.clone(), canonical.clone());
        self.agents_by_canonical.insert(canonical, agent);
    }

    fn insert_skill(&mut self, skill: SkillDef) {
        let canonical = skill.canonical_id();
        self.effective_skills
            .insert(skill.id.clone(), canonical.clone());
        self.skills_by_canonical.insert(canonical, skill);
    }

    fn insert_composite(&mut self, composite: CompositeDef) {
        let canonical = composite.canonical_id();
        self.effective_composites
            .insert(composite.id.clone(), canonical.clone());
        self.composites_by_canonical.insert(canonical, composite);
    }

    fn insert_workflow(&mut self, workflow: WorkflowDef) {
        let canonical = workflow.canonical_id();
        self.effective_workflows
            .insert(workflow.id.clone(), canonical.clone());
        self.workflows_by_canonical.insert(canonical, workflow);
    }

    /// Returns all effective (winning-layer) agents sorted by ID.
    pub fn effective_agents(&self) -> Vec<&AgentDef> {
        self.effective_agents
            .values()
            .filter_map(|canonical| self.agents_by_canonical.get(canonical))
            .collect()
    }

    /// Returns all effective (winning-layer) skills sorted by ID.
    pub fn effective_skills(&self) -> Vec<&SkillDef> {
        self.effective_skills
            .values()
            .filter_map(|canonical| self.skills_by_canonical.get(canonical))
            .collect()
    }

    /// Returns all effective (winning-layer) composites sorted by ID.
    pub fn effective_composites(&self) -> Vec<&CompositeDef> {
        self.effective_composites
            .values()
            .filter_map(|canonical| self.composites_by_canonical.get(canonical))
            .collect()
    }

    /// Returns all effective (winning-layer) workflows sorted by ID.
    pub fn effective_workflows(&self) -> Vec<&WorkflowDef> {
        self.effective_workflows
            .values()
            .filter_map(|canonical| self.workflows_by_canonical.get(canonical))
            .collect()
    }

    /// Looks up a raw (un-merged) agent by qualified (`<ns>/<id>`) or unqualified (`<id>`) reference.
    pub fn raw_agent(&self, reference: &str) -> Option<&AgentDef> {
        let parsed = DefinitionRef::parse(reference)?;
        match parsed.namespace {
            Some(ns) => self.agents_by_canonical.get(&format!("{ns}/{}", parsed.id)),
            None => self
                .effective_agents
                .get(&parsed.id)
                .and_then(|canonical| self.agents_by_canonical.get(canonical)),
        }
    }

    /// Looks up a skill by qualified or unqualified reference.
    pub fn resolve_skill(&self, reference: &str) -> Option<&SkillDef> {
        let parsed = DefinitionRef::parse(reference)?;
        match parsed.namespace {
            Some(ns) => self.skills_by_canonical.get(&format!("{ns}/{}", parsed.id)),
            None => self
                .effective_skills
                .get(&parsed.id)
                .and_then(|canonical| self.skills_by_canonical.get(canonical)),
        }
    }

    /// Looks up a composite by qualified or unqualified reference.
    pub fn resolve_composite(&self, reference: &str) -> Option<&CompositeDef> {
        let parsed = DefinitionRef::parse(reference)?;
        match parsed.namespace {
            Some(ns) => self
                .composites_by_canonical
                .get(&format!("{ns}/{}", parsed.id)),
            None => self
                .effective_composites
                .get(&parsed.id)
                .and_then(|canonical| self.composites_by_canonical.get(canonical)),
        }
    }

    /// Looks up a workflow by qualified or unqualified reference.
    pub fn resolve_workflow(&self, reference: &str) -> Option<&WorkflowDef> {
        let parsed = DefinitionRef::parse(reference)?;
        match parsed.namespace {
            Some(ns) => self
                .workflows_by_canonical
                .get(&format!("{ns}/{}", parsed.id)),
            None => self
                .effective_workflows
                .get(&parsed.id)
                .and_then(|canonical| self.workflows_by_canonical.get(canonical)),
        }
    }

    /// Looks up a workflow by ID or display name (case-insensitive fallback for intake rules).
    pub fn resolve_workflow_by_id_or_name(&self, query: &str) -> Option<&WorkflowDef> {
        if let Some(wf) = self.resolve_workflow(query) {
            return Some(wf);
        }
        let needle = query.trim().to_ascii_lowercase();
        self.effective_workflows()
            .into_iter()
            .find(|wf| wf.name.to_ascii_lowercase() == needle)
    }

    /// Resolves an agent and applies its strictly additive `extends` inheritance chain.
    ///
    /// Rules for `extends`:
    /// - Instructions are concatenated (`base + "\n\n" + child`).
    /// - `skills`, `subagents`, `tools.allow`, and `tools.deny` are deduplicated unions
    ///   (base order preserved, child additions appended).
    /// - Scalar fields (`provider`, `model`, `reasoning_effort`, `sandbox`,
    ///   `include_repo_instructions`) are filled only when unset on the base; attempts to
    ///   mutate an already-set base scalar preserve the base value and record a notice.
    pub fn resolve_agent(&self, reference: &str) -> Result<ResolvedAgent, CatalogError> {
        let leaf = self
            .raw_agent(reference)
            .ok_or_else(|| CatalogError::AgentNotFound(reference.to_owned()))?;
        let mut chain = Vec::new();
        let mut visited = BTreeSet::new();
        self.collect_agent_chain(leaf, &mut visited, &mut chain)?;
        // `chain` is leaf -> ... -> root; reverse so we fold root -> ... -> leaf.
        chain.reverse();

        let mut lineage = Vec::with_capacity(chain.len());
        let mut provider = None;
        let mut model = None;
        let mut reasoning_effort = None;
        let mut sandbox = None;
        let mut include_repo_instructions = None;
        let mut allow_tools = Vec::new();
        let mut deny_tools = Vec::new();
        let mut skills = Vec::new();
        let mut subagents = Vec::new();
        let mut mcp = Vec::new();
        let mut instruction_blocks = Vec::new();
        let mut notices = Vec::new();

        for agent in &chain {
            let canonical = agent.canonical_id();
            lineage.push(canonical.clone());

            merge_additive_scalar(
                &mut provider,
                agent.provider.clone(),
                "provider",
                &canonical,
                &mut notices,
            );
            merge_additive_scalar_string(
                &mut model,
                agent.model.as_deref(),
                "model",
                &canonical,
                &mut notices,
            );
            merge_additive_scalar_string(
                &mut reasoning_effort,
                agent.reasoning_effort.as_deref(),
                "reasoning_effort",
                &canonical,
                &mut notices,
            );
            merge_additive_scalar(
                &mut sandbox,
                agent.sandbox,
                "sandbox",
                &canonical,
                &mut notices,
            );
            merge_additive_scalar(
                &mut include_repo_instructions,
                agent.include_repo_instructions,
                "include_repo_instructions",
                &canonical,
                &mut notices,
            );

            append_unique(&mut allow_tools, &agent.tools.allow);
            append_unique(&mut deny_tools, &agent.tools.deny);
            append_unique(&mut skills, &agent.skills);
            append_unique(&mut subagents, &agent.subagents);
            append_unique(&mut mcp, &agent.mcp);

            let trimmed_body = agent.instructions.trim();
            if !trimmed_body.is_empty() {
                instruction_blocks.push(trimmed_body);
            }
        }

        let description = chain
            .iter()
            .rev()
            .find(|a| !a.description.trim().is_empty())
            .map(|a| a.description.clone())
            .unwrap_or_default();

        Ok(ResolvedAgent {
            id: leaf.id.clone(),
            canonical_id: leaf.canonical_id(),
            name: leaf.name.clone(),
            description,
            origin: leaf.origin.clone(),
            lineage,
            provider,
            model,
            reasoning_effort,
            sandbox,
            tools: AgentToolsPolicy {
                allow: allow_tools,
                deny: deny_tools,
            },
            skills,
            subagents,
            include_repo_instructions: include_repo_instructions.unwrap_or(true),
            mcp,
            instructions: instruction_blocks.join("\n\n"),
            notices,
        })
    }

    fn collect_agent_chain<'a>(
        &'a self,
        current: &'a AgentDef,
        visited: &mut BTreeSet<String>,
        chain: &mut Vec<&'a AgentDef>,
    ) -> Result<(), CatalogError> {
        let canonical = current.canonical_id();
        if !visited.insert(canonical.clone()) {
            let mut cycle_nodes: Vec<String> = chain.iter().map(|a| a.canonical_id()).collect();
            cycle_nodes.push(canonical);
            return Err(CatalogError::AgentExtendsCycle(cycle_nodes.join(" -> ")));
        }
        chain.push(current);

        if let Some(base_ref) = current.extends.as_deref() {
            let base = self.resolve_agent_base(current, base_ref).ok_or_else(|| {
                CatalogError::AgentExtendsNotFound {
                    agent: canonical.clone(),
                    base: base_ref.to_owned(),
                }
            })?;
            self.collect_agent_chain(base, visited, chain)?;
        }
        Ok(())
    }

    /// Resolves `extends` targets cleanly even when a project agent shares an ID with a lower
    /// layer (e.g. `project/implementer` writing `extends: builtin/implementer` or `extends: implementer`).
    fn resolve_agent_base<'a>(
        &'a self,
        child: &'a AgentDef,
        base_ref: &str,
    ) -> Option<&'a AgentDef> {
        let parsed = DefinitionRef::parse(base_ref)?;
        if let Some(ns) = parsed.namespace {
            return self.agents_by_canonical.get(&format!("{ns}/{}", parsed.id));
        }

        // Unqualified `extends`: if it points at a different ID, resolve normally.
        if parsed.id != child.id {
            return self.raw_agent(&parsed.id);
        }

        // Unqualified self-ID `extends` (e.g. `project/implementer` extending `implementer`):
        // walk strictly lower layers (earlier definition packs, then builtin) so it doesn't
        // self-cycle.
        let lower_namespaces = self.lower_namespaces_for(&child.origin);
        for ns in lower_namespaces {
            let key = format!("{ns}/{}", parsed.id);
            if let Some(found) = self.agents_by_canonical.get(&key) {
                return Some(found);
            }
        }
        None
    }

    /// The namespaces below `origin`'s layer, nearest first: where an unqualified `extends` of
    /// a definition's own id looks.
    fn lower_namespaces_for(&self, origin: &DefinitionOrigin) -> Vec<String> {
        let mut namespaces = Vec::new();
        match origin {
            DefinitionOrigin::Project { .. } => {
                for module in self.manifest.modules.iter().rev() {
                    namespaces.push(module.name.clone());
                }
                namespaces.extend(self.installed_modules.iter().rev().cloned());
                namespaces.push(BUILTIN_NAMESPACE.to_owned());
            }
            DefinitionOrigin::Module { name, .. } => {
                let mut seen_self = false;
                for module in self.manifest.modules.iter().rev() {
                    if seen_self {
                        namespaces.push(module.name.clone());
                    } else if module.name == *name {
                        seen_self = true;
                    }
                }
                namespaces.extend(self.installed_modules.iter().rev().cloned());
                namespaces.push(BUILTIN_NAMESPACE.to_owned());
            }
            DefinitionOrigin::InstalledModule { module_id, .. } => {
                namespaces.extend(
                    self.installed_modules
                        .iter()
                        .rev()
                        .skip_while(|id| *id != module_id)
                        .skip(1)
                        .cloned(),
                );
                namespaces.push(BUILTIN_NAMESPACE.to_owned());
            }
            DefinitionOrigin::BuiltIn => {}
        }
        namespaces
    }

    /// What's wrong with the subagents `agent` declares, when it runs on `provider` (`None` when
    /// that isn't known, which leaves their models unchecked) and that agent offers `models`: one
    /// no agent has the id of, or whose definition doesn't resolve; one whose `skills:` names a
    /// skill no definition has; one that declares subagents of its own, which it never gets; and
    /// one that asks for a model the agent doesn't offer. Also deny rules of `agent`'s own that
    /// could be about the tools that start its subagents.
    pub fn subagent_problems(
        &self,
        agent: &ResolvedAgent,
        provider: Option<&AgentProviderId>,
        models: &AgentModels,
    ) -> Vec<SubagentProblem> {
        let mut problems = Vec::new();
        if !agent.subagents.is_empty() {
            let rules = ToolPolicy::from(&agent.tools).deny_rules_about_mcp_server(BRUK_MCP_SERVER);
            if !rules.is_empty() {
                problems.push(SubagentProblem::DeniesBrukTools { rules });
            }
        }
        for reference in &agent.subagents {
            let subagent = reference.clone();
            let resolved = match self.resolve_agent(reference) {
                Ok(resolved) => resolved,
                Err(_) if self.raw_agent(reference).is_none() => {
                    problems.push(SubagentProblem::Unknown { subagent });
                    continue;
                }
                Err(err) => {
                    problems.push(SubagentProblem::Unresolved {
                        subagent,
                        error: err.to_string(),
                    });
                    continue;
                }
            };
            for skill in &resolved.skills {
                if self.resolve_skill(skill).is_none() {
                    problems.push(SubagentProblem::UnknownSkill {
                        subagent: subagent.clone(),
                        skill: skill.clone(),
                    });
                }
            }
            if !resolved.subagents.is_empty() {
                problems.push(SubagentProblem::DeclaresSubagents {
                    subagent: subagent.clone(),
                    own: resolved.subagents.clone(),
                });
            }
            // `inherit` asks for the parent's model, as no model does.
            let model = resolved
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty() && !model.eq_ignore_ascii_case("inherit"));
            if let (Some(model), Some(provider)) = (model, provider)
                && models.offers(provider, model) == Some(false)
            {
                problems.push(SubagentProblem::ModelNotOffered {
                    subagent,
                    model: model.to_owned(),
                    provider: provider.clone(),
                });
            }
        }
        problems
    }

    /// Validates all effective agents, composites, and workflows in this catalog. Subagents'
    /// models aren't checked: a subagent runs on its step's or chat's agent, which only a step
    /// knows, so Validate checks them for each step
    /// ([`crate::WorkflowEditorDocument::validate_with_catalog`]), with what each agent offers.
    pub fn validate(&self) -> Vec<CatalogDiagnostic> {
        let models = AgentModels::default();
        let mut diagnostics = self.load_diagnostics.clone();

        for agent in self.effective_agents() {
            match self.resolve_agent(&agent.canonical_id()) {
                Ok(resolved) => {
                    for notice in &resolved.notices {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            subject: agent.canonical_id(),
                            message: notice.clone(),
                        });
                    }
                    for skill_ref in &resolved.skills {
                        if self.resolve_skill(skill_ref).is_none() {
                            diagnostics.push(CatalogDiagnostic {
                                severity: DiagnosticSeverity::Error,
                                subject: agent.canonical_id(),
                                message: format!("References unknown skill '{skill_ref}'"),
                            });
                        }
                    }
                    for problem in
                        self.subagent_problems(&resolved, resolved.provider.as_ref(), &models)
                    {
                        diagnostics.push(CatalogDiagnostic {
                            severity: problem.severity(),
                            subject: agent.canonical_id(),
                            message: capitalized(&problem.to_string()),
                        });
                    }
                }
                Err(err) => diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: agent.canonical_id(),
                    message: err.to_string(),
                }),
            }
        }

        for composite in self.effective_composites() {
            diagnostics.extend(self.composite_problems(composite));
            self.push_shell_step_problems(
                &composite.canonical_id(),
                &composite.nodes,
                &mut diagnostics,
            );
        }

        for workflow in self.effective_workflows() {
            let subject = workflow.canonical_id();
            if workflow.nodes.is_empty() {
                diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: subject.clone(),
                    message: "Workflow must contain at least one step.".to_owned(),
                });
            }
            let mut visited_composites = BTreeSet::new();
            self.validate_nodes(
                &subject,
                &workflow.nodes,
                &mut visited_composites,
                &mut diagnostics,
            );
            for problem in workflow_shell_step_problems(workflow, Some(self)) {
                diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: subject.clone(),
                    message: problem.to_string(),
                });
            }
            for reference in workflow.undeclared_input_references() {
                diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    subject: subject.clone(),
                    message: capitalized(&reference.to_string()),
                });
            }
            // What's wrong with its shape: composites that use themselves, step ids, steps that
            // never run, and step outputs read where they give nothing (BRUK-147, BRUK-167).
            diagnostics.extend(graph_diagnostics(
                &subject,
                WorkflowGraph::compile(workflow, self).problems(),
            ));
            if workflow.has_triggers {
                diagnostics.push(CatalogDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    subject: subject.clone(),
                    message: TRIGGERS_DO_NOTHING.to_owned(),
                });
            }
        }

        diagnostics
    }

    /// What Validate reports about the agents, skills and composites the steps `nodes` use, beyond
    /// whether each is there (BRUK-142). Each diagnostic is about the step that uses it, whose name
    /// is its subject: a step inside a composite reports as the step that runs the composite.
    ///
    /// - A file that didn't load and would have been what a step names: an error when nothing
    ///   else is, a warning when another layer's definition is used instead. The same goes for
    ///   the agent's skills and subagents, and the base agent its `extends` names.
    /// - An agent's `extends` that would change what its base sets, and the keys in its file
    ///   Bruk doesn't read (warnings), and the skills it names that no definition has (errors).
    /// - What's wrong with a composite and its steps, and with what they use, in turn.
    pub fn used_definition_problems(&self, nodes: &[WorkflowNodeDef]) -> Vec<CatalogDiagnostic> {
        let mut problems = Vec::new();
        self.push_used_definition_problems(nodes, None, &mut BTreeSet::new(), &mut problems);
        problems
    }

    /// [`Self::used_definition_problems`] for `nodes`: a workflow's (`within` is `None`), or
    /// the steps of a composite, `within.1`, that the workflow's step `within.0` runs. `visited`
    /// has the composites being read, so a cyclic one isn't read again.
    fn push_used_definition_problems(
        &self,
        nodes: &[WorkflowNodeDef],
        within: Option<(&str, &str)>,
        visited: &mut BTreeSet<String>,
        problems: &mut Vec<CatalogDiagnostic>,
    ) {
        for node in nodes {
            let mut push = |severity: DiagnosticSeverity, message: String| {
                let (subject, message) = match within {
                    Some((step, composite)) => (
                        step.to_owned(),
                        format!("composite '{composite}', step '{}': {message}", node.name()),
                    ),
                    None => (node.name().to_owned(), message),
                };
                problems.push(CatalogDiagnostic {
                    severity,
                    subject,
                    message,
                });
            };
            match node {
                WorkflowNodeDef::AgentTask(step) => {
                    if let Some(reference) = step.agent.as_deref() {
                        self.push_agent_reference_problems(reference, &mut push);
                    }
                    for skill in &step.skills {
                        self.push_unloaded_reference(UnloadedKind::Skill, skill, &mut push);
                    }
                }
                WorkflowNodeDef::Composite(step) => 'composite: {
                    self.push_unloaded_reference(UnloadedKind::Composite, &step.uses, &mut push);
                    let Some(composite) = self.resolve_composite(&step.uses) else {
                        break 'composite;
                    };
                    let canonical = composite.canonical_id();
                    if !visited.insert(canonical.clone()) {
                        break 'composite;
                    }
                    // The catalog's own checks of a composite read the composites it uses too.
                    if within.is_none() {
                        for diagnostic in self.composite_problems(composite) {
                            let message = match diagnostic.subject.split_once("::") {
                                Some((_, inner)) => format!(
                                    "composite '{canonical}', step '{}': {}",
                                    node_name(&composite.nodes, inner).unwrap_or(inner),
                                    clause(&diagnostic.message)
                                ),
                                None => format!(
                                    "composite '{canonical}': {}",
                                    clause(&diagnostic.message)
                                ),
                            };
                            push(diagnostic.severity, message);
                        }
                    }
                    let step_name = within.map_or(step.name.as_str(), |(outer, _)| outer);
                    self.push_used_definition_problems(
                        &composite.nodes,
                        Some((step_name, &canonical)),
                        visited,
                        problems,
                    );
                    visited.remove(&canonical);
                }
                WorkflowNodeDef::Loop(_)
                | WorkflowNodeDef::Branch(_)
                | WorkflowNodeDef::Parallel(_) => {
                    for list in node.inner_step_lists() {
                        self.push_used_definition_problems(list, within, visited, problems);
                    }
                }
                WorkflowNodeDef::ShellCommand(_)
                | WorkflowNodeDef::ApprovalGate(_)
                | WorkflowNodeDef::CommentOnIssue(_)
                | WorkflowNodeDef::SetIssueStatus(_)
                | WorkflowNodeDef::OpenPullRequest(_)
                | WorkflowNodeDef::Fail(_)
                | WorkflowNodeDef::ModuleStep(_) => {}
            }
            for list in node.handler_step_lists() {
                self.push_used_definition_problems(list, within, visited, problems);
            }
        }
    }

    /// [`Self::used_definition_problems`] for the agent a step names, `reference`.
    fn push_agent_reference_problems(
        &self,
        reference: &str,
        push: &mut impl FnMut(DiagnosticSeverity, String),
    ) {
        let agent = match self.resolve_agent(reference) {
            Ok(agent) => agent,
            Err(err) => {
                // What's missing: the agent, or the base agent its `extends` names.
                let missing = match &err {
                    CatalogError::AgentNotFound(_) => Some(reference),
                    CatalogError::AgentExtendsNotFound { base, .. } => Some(base.as_str()),
                    _ => None,
                };
                if let Some(missing) = missing {
                    self.push_unloaded_reference(UnloadedKind::Agent, missing, push);
                }
                return;
            }
        };
        self.push_unloaded_reference(UnloadedKind::Agent, reference, push);
        for canonical in &agent.lineage {
            if let Some(keys) = self.agent_unknown_keys.get(canonical) {
                let quoted: Vec<String> = keys.iter().map(|key| format!("'{key}'")).collect();
                push(
                    DiagnosticSeverity::Warning,
                    format!(
                        "agent '{canonical}' has {} in its frontmatter, which Bruk doesn't read, so \
                         {} nothing: check for a misspelling (a key meant for another tool can \
                         stay)",
                        quoted.join(", "),
                        if keys.len() == 1 {
                            "it does"
                        } else {
                            "they do"
                        }
                    ),
                );
            }
        }
        for notice in &agent.notices {
            push(DiagnosticSeverity::Warning, clause(notice));
        }
        for skill in &agent.skills {
            if self.resolve_skill(skill).is_none() {
                push(
                    DiagnosticSeverity::Error,
                    format!(
                        "agent '{}' references unknown skill '{skill}'",
                        agent.canonical_id
                    ),
                );
            }
            self.push_unloaded_reference(UnloadedKind::Skill, skill, push);
        }
        for subagent in &agent.subagents {
            self.push_unloaded_reference(UnloadedKind::Agent, subagent, push);
        }
    }

    /// Reports the file of `kind` that didn't load and would have been what `reference` means,
    /// if there is one: an error when `reference` means nothing without it, else a warning that it
    /// means another layer's definition.
    fn push_unloaded_reference(
        &self,
        kind: UnloadedKind,
        reference: &str,
        push: &mut impl FnMut(DiagnosticSeverity, String),
    ) {
        let means = match kind {
            UnloadedKind::Agent => self.raw_agent(reference).map(AgentDef::canonical_id),
            UnloadedKind::Skill => self.resolve_skill(reference).map(SkillDef::canonical_id),
            UnloadedKind::Composite => self
                .resolve_composite(reference)
                .map(CompositeDef::canonical_id),
            UnloadedKind::Workflow => self
                .resolve_workflow(reference)
                .map(WorkflowDef::canonical_id),
            UnloadedKind::Manifest | UnloadedKind::Pack | UnloadedKind::Module => return,
        };
        let namespace = means
            .as_deref()
            .and_then(|canonical| canonical.split_once('/'))
            .map(|(namespace, _)| namespace);
        let Some(unloaded) = self.unloaded_behind(kind, reference, namespace) else {
            return;
        };
        let what = kind.label().to_lowercase();
        let (path, reason) = (&unloaded.path, &unloaded.reason);
        match means {
            Some(canonical) => push(
                DiagnosticSeverity::Warning,
                format!(
                    "{what} '{reference}' means {canonical}, since {path} doesn't load: {reason}"
                ),
            ),
            None => push(
                DiagnosticSeverity::Error,
                format!("{what} '{reference}' is in {path}, which doesn't load: {reason}"),
            ),
        }
    }

    /// The file of `kind` that didn't load and would have been what `reference` means: one with
    /// its id (and in its namespace, when it names one) in a layer that wins over `resolved`, the
    /// namespace of the definition it means instead, or in any layer when it means none. The one
    /// in the layer that wins, when there are several.
    fn unloaded_behind(
        &self,
        kind: UnloadedKind,
        reference: &str,
        resolved: Option<&str>,
    ) -> Option<&UnloadedDefinition> {
        let parsed = DefinitionRef::parse(reference)?;
        let floor = resolved.map(|namespace| self.namespace_rank(namespace));
        self.unloaded
            .iter()
            .filter(|unloaded| unloaded.kind == kind && unloaded.id == parsed.id)
            .filter(|unloaded| {
                parsed
                    .namespace
                    .as_deref()
                    .is_none_or(|namespace| unloaded.namespace == namespace)
            })
            .filter(|unloaded| {
                floor.is_none_or(|floor| self.namespace_rank(&unloaded.namespace) > floor)
            })
            .max_by_key(|unloaded| self.namespace_rank(&unloaded.namespace))
    }

    /// How `namespace`'s layer ranks: a definition wins over one with its id in a layer that ranks
    /// lower. Bruk's built-ins rank lowest, then the installed modules in load order, the
    /// definition packs in the order `bruk.yaml` declares them, and the project's own.
    fn namespace_rank(&self, namespace: &str) -> usize {
        if namespace == PROJECT_NAMESPACE {
            return usize::MAX;
        }
        let modules = self.installed_modules.len();
        if let Some(index) = self
            .manifest
            .modules
            .iter()
            .rposition(|pack| pack.name == namespace)
        {
            return 1 + modules + index;
        }
        self.installed_modules
            .iter()
            .position(|id| id == namespace)
            .map_or(0, |index| 1 + index)
    }

    /// What [`Self::validate`] says is wrong with `composite`, but for its shell steps: one with
    /// no steps, what's wrong with its shape as its graph finds it (composites that use
    /// themselves, step ids, steps that never run, and what reads nothing among its steps'
    /// outputs, which are warnings), and what's wrong with its steps and the composites they use.
    /// Each diagnostic's subject is the composite's canonical id, followed by `::<step id>` for
    /// one about a step.
    fn composite_problems(&self, composite: &CompositeDef) -> Vec<CatalogDiagnostic> {
        let subject = composite.canonical_id();
        let mut diagnostics = Vec::new();
        if composite.nodes.is_empty() {
            diagnostics.push(CatalogDiagnostic {
                severity: DiagnosticSeverity::Error,
                subject: subject.clone(),
                message: "Composite must contain at least one step.".to_owned(),
            });
        }
        diagnostics.extend(graph_diagnostics(
            &subject,
            WorkflowGraph::compile_composite(composite, self).problems(),
        ));
        let mut visited_composites = BTreeSet::from([subject.clone()]);
        self.validate_nodes(
            &subject,
            &composite.nodes,
            &mut visited_composites,
            &mut diagnostics,
        );
        diagnostics
    }

    /// Reports the shell steps `nodes` of a composite run that can't run safely, following the
    /// composites they use, as errors about `subject`.
    fn push_shell_step_problems(
        &self,
        subject: &str,
        nodes: &[WorkflowNodeDef],
        diagnostics: &mut Vec<CatalogDiagnostic>,
    ) {
        for problem in shell_step_problems_with_catalog(nodes, self) {
            diagnostics.push(CatalogDiagnostic {
                severity: DiagnosticSeverity::Error,
                subject: subject.to_owned(),
                message: problem.to_string(),
            });
        }
    }

    fn validate_nodes(
        &self,
        subject: &str,
        nodes: &[WorkflowNodeDef],
        visited_composites: &mut BTreeSet<String>,
        diagnostics: &mut Vec<CatalogDiagnostic>,
    ) {
        for node in nodes {
            match node {
                WorkflowNodeDef::AgentTask(step) => {
                    if let Some(agent_ref) = step.agent.as_deref()
                        && let Err(err) = self.resolve_agent(agent_ref)
                    {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", step.id),
                            message: err.to_string(),
                        });
                    }
                    for skill_ref in &step.skills {
                        if self.resolve_skill(skill_ref).is_none() {
                            diagnostics.push(CatalogDiagnostic {
                                severity: DiagnosticSeverity::Error,
                                subject: format!("{subject}::{}", step.id),
                                message: format!("References unknown skill '{skill_ref}'"),
                            });
                        }
                    }
                }
                WorkflowNodeDef::ShellCommand(step) => {
                    if step.command.trim().is_empty() {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", step.id),
                            message: "Shell command step has an empty command.".to_owned(),
                        });
                    }
                }
                WorkflowNodeDef::Composite(step) => match self.resolve_composite(&step.uses) {
                    Some(comp) => {
                        let canonical = comp.canonical_id();
                        // A composite that uses itself is read once: the graph says it does.
                        if visited_composites.insert(canonical.clone()) {
                            for (input_name, param) in &comp.inputs {
                                if param.required
                                    && param.default.is_none()
                                    && !step.with.contains_key(input_name)
                                {
                                    diagnostics.push(CatalogDiagnostic {
                                        severity: DiagnosticSeverity::Warning,
                                        subject: format!("{subject}::{}", step.id),
                                        message: format!(
                                            "Composite '{}' expects required input '{input_name}'",
                                            comp.id
                                        ),
                                    });
                                }
                            }
                            let graph = WorkflowGraph::compile_composite(comp, self);
                            let outputs =
                                graph.problems().iter().filter_map(|problem| match problem {
                                    GraphProblem::Output(problem) => Some(problem),
                                    _ => None,
                                });
                            for problem in outputs {
                                diagnostics.push(CatalogDiagnostic {
                                    severity: DiagnosticSeverity::Warning,
                                    subject: format!("{subject}::{}", step.id),
                                    message: format!(
                                        "Composite '{}': {problem}",
                                        comp.canonical_id()
                                    ),
                                });
                            }
                            self.validate_nodes(
                                subject,
                                &comp.nodes,
                                visited_composites,
                                diagnostics,
                            );
                            visited_composites.remove(&canonical);
                        }
                    }
                    None => diagnostics.push(CatalogDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        subject: format!("{subject}::{}", step.id),
                        message: format!("References unknown composite '{}'", step.uses),
                    }),
                },
                WorkflowNodeDef::Loop(lp) => {
                    if lp.max_attempts == 0 {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", lp.id),
                            message: "Loop max_attempts must be at least 1.".to_owned(),
                        });
                    }
                    if lp.steps.is_empty() {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", lp.id),
                            message: "Loop must contain at least one inner step.".to_owned(),
                        });
                    }
                    self.validate_nodes(subject, &lp.steps, visited_composites, diagnostics);
                }
                WorkflowNodeDef::Branch(branch) => {
                    if branch.cases.is_empty() {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", branch.id),
                            message: "Branch must have at least one case.".to_owned(),
                        });
                    }
                    for list in node.inner_step_lists() {
                        self.validate_nodes(subject, list, visited_composites, diagnostics);
                    }
                }
                WorkflowNodeDef::Parallel(block) => {
                    if block.lanes.is_empty() {
                        diagnostics.push(CatalogDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            subject: format!("{subject}::{}", block.id),
                            message: "Parallel block must have at least one lane.".to_owned(),
                        });
                    }
                    for list in node.inner_step_lists() {
                        self.validate_nodes(subject, list, visited_composites, diagnostics);
                    }
                }
                // Which modules are on is the host's to know; `uses` was checked when the file
                // loaded, and the runner says which module a missing step type needs.
                WorkflowNodeDef::ApprovalGate(_)
                | WorkflowNodeDef::CommentOnIssue(_)
                | WorkflowNodeDef::SetIssueStatus(_)
                | WorkflowNodeDef::OpenPullRequest(_)
                | WorkflowNodeDef::Fail(_)
                | WorkflowNodeDef::ModuleStep(_) => {}
            }
            for list in node.handler_step_lists() {
                self.validate_nodes(subject, list, visited_composites, diagnostics);
            }
        }
    }

    /// Writes a workflow YAML file into `<project_root>/.agents/bruk/workflows/`: back to the
    /// project file it was loaded from, or to `<id>.yaml` for a new workflow or a project
    /// override of a built-in or definition pack workflow.
    pub fn save_project_workflow(
        project_root: impl AsRef<Path>,
        workflow: &WorkflowDef,
    ) -> Result<PathBuf, CatalogError> {
        validate_identifier(&workflow.id)?;
        // A file the catalog would refuse to load isn't written.
        check_subagents_at_once(workflow.max_concurrent_subagents)?;
        check_parallel_steps_at_once(workflow.max_parallel_steps)?;
        check_step_ids(&workflow.nodes)?;
        check_workflow_shell_steps(workflow)?;
        check_module_steps(&workflow.nodes)?;
        check_gate_choices(&workflow.nodes)?;
        check_branch_cases(&workflow.nodes)?;
        check_parallel_blocks(&workflow.nodes)?;
        let dir = project_workflows_dir(project_root.as_ref());
        fs::create_dir_all(&dir).map_err(|source| CatalogError::WriteFile {
            path: dir.clone(),
            source,
        })?;
        let file_path = project_workflow_file(&dir, &workflow.origin)
            .unwrap_or_else(|| dir.join(format!("{}.yaml", workflow.id)));
        let yaml = workflow.to_yaml()?;
        fs::write(&file_path, yaml).map_err(|source| CatalogError::WriteFile {
            path: file_path.clone(),
            source,
        })?;
        log::info!(
            "catalog.workflow_saved id={:?} path={}",
            workflow.id,
            file_path.display()
        );
        Ok(file_path)
    }

    /// Removes the file in `<project_root>/.agents/bruk/workflows/` that `workflow` was loaded
    /// from. Returns `false`, removing nothing, when it isn't one of the project's workflow files
    /// or the file is already gone.
    pub fn delete_project_workflow(
        project_root: impl AsRef<Path>,
        workflow: &WorkflowDef,
    ) -> Result<bool, CatalogError> {
        let dir = project_workflows_dir(project_root.as_ref());
        let Some(file_path) = project_workflow_file(&dir, &workflow.origin) else {
            return Ok(false);
        };
        if !file_path.is_file() {
            return Ok(false);
        }
        fs::remove_file(&file_path).map_err(|source| CatalogError::WriteFile {
            path: file_path.clone(),
            source,
        })?;
        log::info!(
            "catalog.workflow_deleted id={:?} path={}",
            workflow.id,
            file_path.display()
        );
        Ok(true)
    }

    /// Writes an agent Markdown file into `<project_root>/.agents/bruk/agents/<id>.md`.
    pub fn save_project_agent(
        project_root: impl AsRef<Path>,
        agent: &AgentDef,
    ) -> Result<PathBuf, CatalogError> {
        validate_identifier(&agent.id)?;
        let dir = project_root
            .as_ref()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_AGENTS_SUBDIR);
        fs::create_dir_all(&dir).map_err(|source| CatalogError::WriteFile {
            path: dir.clone(),
            source,
        })?;
        let file_path = dir.join(format!("{}.md", agent.id));
        let markdown = agent.to_markdown()?;
        fs::write(&file_path, markdown).map_err(|source| CatalogError::WriteFile {
            path: file_path.clone(),
            source,
        })?;
        Ok(file_path)
    }
}

/// `<project_root>/.agents/bruk/workflows`, where the project's own workflows live.
fn project_workflows_dir(project_root: &Path) -> PathBuf {
    project_root
        .join(BRUK_CONFIG_DIR)
        .join(BRUK_WORKFLOWS_SUBDIR)
}

/// The file a workflow from `origin` was loaded from, when it's one of the workflow files the
/// catalog reads from `dir`; `None` for a built-in or definition pack workflow, or a path that
/// points anywhere else.
fn project_workflow_file(dir: &Path, origin: &DefinitionOrigin) -> Option<PathBuf> {
    let DefinitionOrigin::Project { file_path } = origin else {
        return None;
    };
    let is_workflow_file = file_path.parent() == Some(dir)
        && file_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"));
    is_workflow_file.then(|| file_path.clone())
}

/// Refuses a workflow or composite with a step, inside loops and `on_failure:` handlers too, whose id
/// isn't an identifier (see [`invalid_step_ids`]).
pub fn check_step_ids(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match invalid_step_ids(nodes).first() {
        Some(id) => Err(CatalogError::InvalidStepId((*id).to_owned())),
        None => Ok(()),
    }
}

/// The ids of the steps in `nodes`, inside loops and `on_failure:` handlers too, that aren't
/// identifiers by [`validate_identifier`]'s rule, in order.
///
/// A step's id names its outputs (`steps.<id>.output`) and can end up in the names of files and
/// directories a run keeps for it, so an id like `a/../../x` must never get that far.
pub fn invalid_step_ids(nodes: &[WorkflowNodeDef]) -> Vec<&str> {
    fn walk<'a>(nodes: &'a [WorkflowNodeDef], invalid: &mut Vec<&'a str>) {
        for node in nodes {
            if validate_identifier(node.id()).is_err() {
                invalid.push(node.id());
            }
            for list in node.step_lists() {
                walk(list, invalid);
            }
        }
    }
    let mut invalid = Vec::new();
    walk(nodes, &mut invalid);
    invalid
}

/// The module steps in `nodes`, inside loops and `on_failure:` handlers too, whose `uses` isn't
/// `<module id>/<step type id>`, as `(step id, uses)`, in order.
pub fn invalid_module_steps(nodes: &[WorkflowNodeDef]) -> Vec<(&str, &str)> {
    fn walk<'a>(nodes: &'a [WorkflowNodeDef], invalid: &mut Vec<(&'a str, &'a str)>) {
        for node in nodes {
            if let WorkflowNodeDef::ModuleStep(step) = node
                && step.step_type().is_none()
            {
                invalid.push((&step.id, &step.uses));
            }
            for list in node.step_lists() {
                walk(list, invalid);
            }
        }
    }
    let mut invalid = Vec::new();
    walk(nodes, &mut invalid);
    invalid
}

/// Refuses a workflow or composite with a module step whose `uses` can't name a step type.
fn check_module_steps(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match invalid_module_steps(nodes).first() {
        Some((step, uses)) => Err(CatalogError::InvalidModuleStep {
            step: (*step).to_owned(),
            uses: (*uses).to_owned(),
        }),
        None => Ok(()),
    }
}

/// What's wrong with the `choices:` of the approval gates in `nodes`, inside loops and
/// `on_failure:` handlers too (BRUK-171), as `(step id, why)`, in order: a choice whose id isn't
/// an identifier by [`validate_identifier`]'s rule, an id two of one gate's choices share, a
/// choice with no label to show, and one with `files`, which Bruk fills in itself for a lane's
/// choice (BRUK-178).
pub fn invalid_gate_choices(nodes: &[WorkflowNodeDef]) -> Vec<(&str, String)> {
    fn walk<'a>(nodes: &'a [WorkflowNodeDef], invalid: &mut Vec<(&'a str, String)>) {
        for node in nodes {
            if let WorkflowNodeDef::ApprovalGate(gate) = node {
                let choices = gate.choices.listed();
                for (index, choice) in choices.iter().enumerate() {
                    let reason = if validate_identifier(&choice.id).is_err() {
                        format!(
                            "has a choice whose id '{}' isn't lowercase letters, digits, '-' or '_'",
                            choice.id
                        )
                    } else if choices[..index]
                        .iter()
                        .any(|earlier| earlier.id == choice.id)
                    {
                        format!("has more than one choice with the id '{}'", choice.id)
                    } else if choice.label.trim().is_empty() {
                        format!("has a choice '{}' with no label", choice.id)
                    } else if !choice.files.is_empty() {
                        format!(
                            "has a choice '{}' with `files`, which Bruk fills in itself for a lane's choice",
                            choice.id
                        )
                    } else {
                        continue;
                    };
                    invalid.push((&gate.id, reason));
                }
            }
            for list in node.step_lists() {
                walk(list, invalid);
            }
        }
    }
    let mut invalid = Vec::new();
    walk(nodes, &mut invalid);
    invalid
}

/// Refuses a workflow or composite with an approval gate whose `choices:` can't be offered (see
/// [`invalid_gate_choices`]).
fn check_gate_choices(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match invalid_gate_choices(nodes).into_iter().next() {
        Some((step, reason)) => Err(CatalogError::InvalidGateChoice {
            step: step.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

/// What's wrong with the cases of the branches in `nodes`, inside loops, branches and
/// `on_failure:` handlers too (BRUK-173), as `(step id, why)`, in order: a case whose id isn't an
/// identifier by [`validate_identifier`]'s rule, a case with the id `else`, which is its
/// `else:`'s, and an id two of one branch's cases share, counting a case without one as
/// `case-<n>`.
pub fn invalid_branch_cases(nodes: &[WorkflowNodeDef]) -> Vec<(&str, String)> {
    fn walk<'a>(nodes: &'a [WorkflowNodeDef], invalid: &mut Vec<(&'a str, String)>) {
        for node in nodes {
            if let WorkflowNodeDef::Branch(branch) = node {
                let mut seen = BTreeSet::new();
                for (index, case) in branch.cases.iter().enumerate() {
                    let id = branch.case_id(index);
                    let reason = if case.id.is_some() && validate_identifier(&id).is_err() {
                        format!(
                            "has a case whose id '{id}' isn't lowercase letters, digits, '-' or '_'"
                        )
                    } else if id == ELSE_CASE {
                        format!(
                            "has a case with the id '{ELSE_CASE}', which is its `else:`'s: give it another"
                        )
                    } else if !seen.insert(id.clone()) {
                        format!("has more than one case with the id '{id}'")
                    } else {
                        continue;
                    };
                    invalid.push((&branch.id, reason));
                }
            }
            for list in node.step_lists() {
                walk(list, invalid);
            }
        }
    }
    let mut invalid = Vec::new();
    walk(nodes, &mut invalid);
    invalid
}

/// Refuses a workflow or composite with a branch whose case ids can't be told apart (see
/// [`invalid_branch_cases`]).
fn check_branch_cases(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match invalid_branch_cases(nodes).into_iter().next() {
        Some((step, reason)) => Err(CatalogError::InvalidBranchCase {
            step: step.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

/// What's wrong with the parallel blocks in `nodes`, inside other blocks and `on_failure:`
/// handlers too (BRUK-175), as `(step id, why)`, in order: `on_lane_failure` under a `join` other
/// than `all`, a lane with no id, a lane whose id isn't an identifier by
/// [`validate_identifier`]'s rule, an id two of one block's lanes share, and a `pick:` (BRUK-178)
/// or `on_merge_conflict:` step (BRUK-177) with a lane's id, whose path would be the lane's. A
/// lane's id needs only be unique within its block, as a branch's case ids are.
pub fn invalid_parallel_blocks(nodes: &[WorkflowNodeDef]) -> Vec<(&str, String)> {
    fn walk<'a>(nodes: &'a [WorkflowNodeDef], invalid: &mut Vec<(&'a str, String)>) {
        for node in nodes {
            if let WorkflowNodeDef::Parallel(block) = node {
                if block.join != JoinMode::All && block.on_lane_failure.is_some() {
                    invalid.push((
                        &block.id,
                        format!(
                            "sets `on_lane_failure`, which only `join: all` has: with `join: {}` leave it out",
                            block.join.as_str()
                        ),
                    ));
                }
                let mut seen = BTreeSet::new();
                for (index, lane) in block.lanes.iter().enumerate() {
                    let id = lane.id.as_str();
                    let reason = if id.trim().is_empty() {
                        format!(
                            "has a lane with no id (lane {}): give each lane one",
                            index + 1
                        )
                    } else if validate_identifier(id).is_err() {
                        format!(
                            "has a lane whose id '{id}' isn't lowercase letters, digits, '-' or '_'"
                        )
                    } else if !seen.insert(id.to_owned()) {
                        format!("has more than one lane with the id '{id}'")
                    } else {
                        continue;
                    };
                    invalid.push((&block.id, reason));
                }
                let handlers = [
                    ("a `pick:`", &block.pick),
                    ("an `on_merge_conflict:`", &block.on_merge_conflict),
                ];
                for (key, steps) in handlers {
                    for step in steps {
                        let id = step.id();
                        if block.lane_index(id).is_some() {
                            invalid.push((
                                &block.id,
                                format!(
                                    "has {key} step with the id '{id}', which one of its lanes has too: give the step another"
                                ),
                            ));
                        }
                    }
                }
            }
            for list in node.step_lists() {
                walk(list, invalid);
            }
        }
    }
    let mut invalid = Vec::new();
    walk(nodes, &mut invalid);
    invalid
}

/// Refuses a workflow or composite with a parallel block that can't run as written (see
/// [`invalid_parallel_blocks`]).
fn check_parallel_blocks(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match invalid_parallel_blocks(nodes).into_iter().next() {
        Some((step, reason)) => Err(CatalogError::InvalidParallel {
            step: step.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

/// Refuses a composite whose shell steps, read on their own, can't run safely: a command that
/// takes untrusted text, or an `env:` name the shell can't read.
fn check_shell_steps(nodes: &[WorkflowNodeDef]) -> Result<(), CatalogError> {
    match shell_step_problems(nodes).into_iter().next() {
        Some(problem) => Err(problem.into()),
        None => Ok(()),
    }
}

/// [`check_shell_steps`] for a workflow, whose issue inputs hold untrusted text too.
fn check_workflow_shell_steps(workflow: &WorkflowDef) -> Result<(), CatalogError> {
    match workflow_shell_step_problems(workflow, None)
        .into_iter()
        .next()
    {
        Some(problem) => Err(problem.into()),
        None => Ok(()),
    }
}

/// Whether `key`, an input a step of `workflow` reads (`inputs.<key>`), is one it has: one it
/// declares, `run.title`, a work input's fields, or one of
/// `step_inputs`, an agent step's own.
fn reads_declared_input(
    workflow: &WorkflowDef,
    key: &str,
    step_inputs: Option<&BTreeMap<String, String>>,
) -> bool {
    if workflow.inputs.contains_key(key)
        || key == RUN_TITLE_INPUT
        || step_inputs.is_some_and(|inputs| inputs.contains_key(key))
    {
        return true;
    }
    key.split_once('.').is_some_and(|(name, field)| {
        match workflow.inputs.get(name).and_then(InputParamDef::work_kind) {
            Some(WorkKind::Issue) => ISSUE_INPUT_FIELDS.contains(&field),
            Some(WorkKind::PullRequest) => PULL_REQUEST_INPUT_FIELDS.contains(&field),
            None => false,
        }
    })
}

/// Adds to `found` the expressions `nodes` of `workflow` render that read an input
/// `workflow` doesn't declare (see [`WorkflowDef::undeclared_input_references`]).
fn undeclared_in_nodes(
    workflow: &WorkflowDef,
    nodes: &[WorkflowNodeDef],
    found: &mut Vec<UndeclaredInput>,
) {
    for node in nodes {
        match node {
            WorkflowNodeDef::AgentTask(step) => {
                // The step's own inputs are only its prompt's.
                push_undeclared(
                    workflow,
                    node.name(),
                    &step.prompt,
                    Some(&step.inputs),
                    found,
                );
                for text in step.inputs.values() {
                    push_undeclared(workflow, node.name(), text, None, found);
                }
            }
            WorkflowNodeDef::Loop(_) => {}
            _ => {
                for text in node_templates(node) {
                    push_undeclared(workflow, node.name(), text, None, found);
                }
            }
        }
        for list in node.step_lists() {
            undeclared_in_nodes(workflow, list, found);
        }
    }
}

/// The text `node` renders itself, `{{ }}` expressions and all: an agent step's prompt and its
/// `inputs`, a shell step's command and `env`, what a composite step passes in `with:`, and so
/// on. A loop or a branch renders none: its steps do, as an `on_failure:` handler's steps do
/// theirs. A condition's `expected` is compared as it is written.
pub(crate) fn node_templates(node: &WorkflowNodeDef) -> Vec<&str> {
    fn strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        match value {
            serde_json::Value::String(text) => out.push(text),
            serde_json::Value::Array(items) => {
                items.iter().for_each(|item| strings(item, out));
            }
            serde_json::Value::Object(map) => {
                map.values().for_each(|item| strings(item, out));
            }
            _ => {}
        }
    }
    let mut texts: Vec<&str> = Vec::new();
    match node {
        WorkflowNodeDef::AgentTask(step) => {
            texts.push(&step.prompt);
            texts.extend(step.inputs.values().map(String::as_str));
        }
        WorkflowNodeDef::ShellCommand(step) => {
            texts.push(&step.command);
            texts.extend(step.env.values().map(String::as_str));
        }
        WorkflowNodeDef::ApprovalGate(step) => texts.push(&step.prompt),
        WorkflowNodeDef::Composite(step) => {
            texts.extend(step.with.values().map(String::as_str));
        }
        WorkflowNodeDef::CommentOnIssue(step) => texts.push(&step.body),
        WorkflowNodeDef::OpenPullRequest(step) => {
            texts.push(&step.title);
            texts.push(&step.body);
        }
        WorkflowNodeDef::Fail(step) => texts.push(&step.message),
        WorkflowNodeDef::ModuleStep(step) => {
            step.with
                .values()
                .for_each(|value| strings(value, &mut texts));
        }
        WorkflowNodeDef::Loop(_)
        | WorkflowNodeDef::Branch(_)
        | WorkflowNodeDef::Parallel(_)
        | WorkflowNodeDef::SetIssueStatus(_) => {}
    }
    texts
}

/// Adds to `found` the expressions in `template`, of the step named `step`, that read an input
/// `workflow` doesn't declare, each once per step.
fn push_undeclared(
    workflow: &WorkflowDef,
    step: &str,
    template: &str,
    step_inputs: Option<&BTreeMap<String, String>>,
    found: &mut Vec<UndeclaredInput>,
) {
    for expression in template_expressions(template) {
        let TemplateRef::Input(key) = TemplateRef::parse(expression) else {
            continue;
        };
        if key.is_empty() || reads_declared_input(workflow, key, step_inputs) {
            continue;
        }
        let reference = UndeclaredInput {
            step: step.to_owned(),
            expression: expression.to_owned(),
        };
        if !found.contains(&reference) {
            found.push(reference);
        }
    }
}

/// What a workflow's or a composite's graph found wrong with it, as diagnostics about `subject`,
/// its canonical id: one about a step of its own has `::<step id>` after it, and one about a step
/// output doesn't, as it names what reads it.
fn graph_diagnostics(subject: &str, problems: &[GraphProblem]) -> Vec<CatalogDiagnostic> {
    problems
        .iter()
        .map(|problem| CatalogDiagnostic {
            severity: problem.severity(),
            subject: match problem.step() {
                Some(step) => format!("{subject}::{step}"),
                None => subject.to_owned(),
            },
            message: capitalized(&problem.to_string()),
        })
        .collect()
}

/// Validates a definition ID (`a-z`, `0-9`, `-`, `_`, non-empty).
pub fn validate_identifier(id: &str) -> Result<(), CatalogError> {
    if id.is_empty()
        || !id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
    {
        return Err(CatalogError::InvalidIdentifier(id.to_owned()));
    }
    Ok(())
}

fn validate_module_name(name: &str) -> Result<(), CatalogError> {
    if name == BUILTIN_NAMESPACE || name == PROJECT_NAMESPACE || validate_identifier(name).is_err()
    {
        return Err(CatalogError::InvalidModuleName(name.to_owned()));
    }
    Ok(())
}

fn resolve_module_directory(
    project_root: &Path,
    module: &ModuleDecl,
) -> Result<PathBuf, CatalogError> {
    let ModuleSource::Path { path } = &module.source;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(CatalogError::ModuleLoad {
            name: module.name.clone(),
            message: "definition pack path cannot be empty".to_owned(),
        });
    }
    let raw = PathBuf::from(trimmed);
    let resolved = if raw.is_absolute() {
        raw
    } else {
        project_root.join(raw)
    };
    if !resolved.is_dir() {
        return Err(CatalogError::ModuleLoad {
            name: module.name.clone(),
            message: format!("directory '{}' does not exist", resolved.display()),
        });
    }
    Ok(resolved)
}

fn split_frontmatter(raw: &str, source_path: &str) -> Result<(String, String), CatalogError> {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_start = normalized.trim_start_matches('\u{feff}');
    let Some(after_open) = trimmed_start.strip_prefix("---\n") else {
        return Ok((String::new(), trimmed_start.to_owned()));
    };

    if let Some(body) = after_open.strip_prefix("---\n") {
        return Ok((String::new(), body.to_owned()));
    }
    if after_open == "---" {
        return Ok((String::new(), String::new()));
    }

    if let Some(close_idx) = after_open.find("\n---\n") {
        let yaml = after_open[..close_idx].to_owned();
        let body = after_open[close_idx + "\n---\n".len()..].to_owned();
        return Ok((yaml, body));
    }
    if let Some(yaml) = after_open.strip_suffix("\n---") {
        return Ok((yaml.to_owned(), String::new()));
    }

    Err(CatalogError::Frontmatter {
        path: source_path.to_owned(),
        message: "unterminated YAML frontmatter block (missing closing '---')".to_owned(),
    })
}

fn sorted_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        })
        .collect();
    files.sort();
    files
}

fn sorted_skill_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            items.push((file_stem_or_empty(&path), path));
        } else if path.is_dir() {
            let skill_md = path.join("SKILL.md");
            if skill_md.is_file() {
                let folder_id = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_owned();
                items.push((folder_id, skill_md));
            }
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    items
}

fn file_stem_or_empty(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned()
}

/// `message` with its first letter capitalised, as a diagnostic's message starts.
fn capitalized(message: &str) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The name of the step `id` among `nodes`, those of a loop included.
fn node_name<'a>(nodes: &'a [WorkflowNodeDef], id: &str) -> Option<&'a str> {
    nodes.iter().find_map(|node| {
        if node.id() == id {
            return Some(node.name());
        }
        node.step_lists()
            .into_iter()
            .find_map(|list| node_name(list, id))
    })
}

/// `message` as a sentence without its full stop: capitalised, as the reason something didn't
/// load is ([`UnloadedDefinition::reason`]).
fn sentence(message: &str) -> String {
    capitalized(message.trim().trim_end_matches('.'))
}

/// `message`, a sentence, as a clause that follows a colon: its first letter in lower case, unless
/// it starts a word in capitals (`YAML`), and without its full stop.
fn clause(message: &str) -> String {
    let message = message.trim().trim_end_matches('.');
    let mut chars = message.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && !second.is_uppercase() => first
            .to_lowercase()
            .chain(message[first.len_utf8()..].chars())
            .collect(),
        _ => message.to_owned(),
    }
}

/// Why a definition file didn't load, for `err`: what its parser said, without the file's path,
/// which the app shows beside it.
fn load_failure_reason(err: &CatalogError) -> String {
    match err {
        CatalogError::YamlParse { message, .. }
        | CatalogError::Frontmatter { message, .. }
        | CatalogError::ModuleLoad { message, .. } => parser_reason(message),
        other => sentence(&other.to_string()),
    }
}

/// What a YAML parser said, `message`, as the reason a file didn't load: its first line, which
/// says where and what (the rest quotes the file), without its `error: `.
fn parser_reason(message: &str) -> String {
    let first = message.lines().next().unwrap_or_default();
    sentence(first.strip_prefix("error: ").unwrap_or(first))
}

/// The id a definition file of `kind` that doesn't load declares, when its YAML (a Markdown
/// file's frontmatter) reads far enough to say one that could be an id.
fn declared_id(kind: UnloadedKind, raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct DeclaredId {
        #[serde(default)]
        id: Option<String>,
    }
    let yaml = match kind {
        UnloadedKind::Agent | UnloadedKind::Skill => split_frontmatter(raw, "").ok()?.0,
        _ => raw.to_owned(),
    };
    let declared = serde_saphyr::from_str::<DeclaredId>(&yaml).ok()?.id?;
    let id = declared.trim();
    validate_identifier(id).ok()?;
    Some(id.to_owned())
}

fn title_case_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn dedup_strings(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn append_unique(dest: &mut Vec<String>, additions: &[String]) {
    for item in additions {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !dest.iter().any(|existing| existing == trimmed) {
            dest.push(trimmed.to_owned());
        }
    }
}

/// Reads the agent a project file names, refusing one Bruk no longer offers (`open_router`), so the
/// file is reported rather than loaded with an agent no module provides.
fn deserialize_provider<'de, D>(deserializer: D) -> Result<Option<AgentProviderId>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<AgentProviderId>::deserialize(deserializer)? {
        Some(provider) if is_retired_provider(provider.as_str()) => Err(serde::de::Error::custom(
            format!("`{provider}` is an agent Bruk no longer offers"),
        )),
        provider => Ok(provider),
    }
}

/// Refuses a workflow's `max_concurrent_subagents` of 0. A file's is checked as the file is read
/// ([`WorkflowDef::parse_yaml`]) rather than wherever a [`WorkflowDef`] is deserialized, so a held
/// run saved with one before 0 was refused still reads.
fn check_subagents_at_once(limit: Option<u32>) -> Result<(), CatalogError> {
    match limit {
        Some(0) => Err(CatalogError::SubagentsAtOnce("0".to_owned())),
        _ => Ok(()),
    }
}

/// Reads a workflow's `max_concurrent_subagents`, refusing anything but a whole number (`-1`,
/// `2.5`, `"two"`) with a message saying so, so the file is reported rather than loaded with a
/// limit that would mean something else. A 0 is refused where a file is read
/// ([`check_subagents_at_once`]).
fn deserialize_subagents_at_once<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct SubagentsAtOnce;

    fn refuse<E: serde::de::Error>(value: impl fmt::Display) -> E {
        E::custom(CatalogError::SubagentsAtOnce(value.to_string()))
    }

    impl<'de> serde::de::Visitor<'de> for SubagentsAtOnce {
        type Value = Option<u32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a whole number of at least 1")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_any(self)
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
            u32::try_from(value).map(Some).map_err(|_| refuse(value))
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
            match u64::try_from(value) {
                Ok(value) => self.visit_u64(value),
                Err(_) => Err(refuse(value)),
            }
        }

        fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Err(refuse(value))
        }

        fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
            Err(refuse(value))
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Err(refuse(format_args!("'{value}'")))
        }
    }

    deserializer.deserialize_option(SubagentsAtOnce)
}

/// Refuses a workflow's `max_parallel_steps` outside 1 to 16 (BRUK-175). A file's is checked as
/// the file is read ([`WorkflowDef::parse_yaml`]), as `max_concurrent_subagents` is.
fn check_parallel_steps_at_once(limit: Option<u32>) -> Result<(), CatalogError> {
    match limit {
        Some(limit) if !(1..=16).contains(&limit) => {
            Err(CatalogError::ParallelStepsAtOnce(limit.to_string()))
        }
        _ => Ok(()),
    }
}

/// Reads a workflow's `max_parallel_steps`, refusing anything but a whole number (`-1`, `2.5`,
/// `"two"`) with a message saying so, as [`deserialize_subagents_at_once`] does; one outside 1 to
/// 16 is refused where a file is read ([`check_parallel_steps_at_once`]).
fn deserialize_parallel_steps_at_once<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ParallelStepsAtOnce;

    fn refuse<E: serde::de::Error>(value: impl fmt::Display) -> E {
        E::custom(CatalogError::ParallelStepsAtOnce(value.to_string()))
    }

    impl<'de> serde::de::Visitor<'de> for ParallelStepsAtOnce {
        type Value = Option<u32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a whole number from 1 to 16")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_any(self)
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
            u32::try_from(value).map(Some).map_err(|_| refuse(value))
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
            match u64::try_from(value) {
                Ok(value) => self.visit_u64(value),
                Err(_) => Err(refuse(value)),
            }
        }

        fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Err(refuse(value))
        }

        fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
            Err(refuse(value))
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Err(refuse(format_args!("'{value}'")))
        }
    }

    deserializer.deserialize_option(ParallelStepsAtOnce)
}

fn merge_additive_scalar<T: PartialEq + std::fmt::Debug>(
    slot: &mut Option<T>,
    incoming: Option<T>,
    field: &str,
    canonical_id: &str,
    notices: &mut Vec<String>,
) {
    if let Some(value) = incoming {
        match slot {
            None => *slot = Some(value),
            Some(existing) if *existing == value => {}
            Some(_) => notices.push(format!(
                "Agent '{canonical_id}' sets '{field}' under `extends`, which is additive-only; base value kept."
            )),
        }
    }
}

fn merge_additive_scalar_string(
    slot: &mut Option<String>,
    incoming: Option<&str>,
    field: &str,
    canonical_id: &str,
    notices: &mut Vec<String>,
) {
    if let Some(value) = incoming.map(str::trim).filter(|s| !s.is_empty()) {
        match slot {
            None => *slot = Some(value.to_owned()),
            Some(existing) if existing == value => {}
            Some(_) => notices.push(format!(
                "Agent '{canonical_id}' sets '{field}' under `extends`, which is additive-only; base value kept."
            )),
        }
    }
}

/// Synchronizes discovered workflows from a resolved [`BrukCatalog`] into a
/// [`factory_config::ProjectSettings`], preserving any previously saved per-workflow enabled toggles.
pub fn sync_project_workflows_from_catalog(
    settings: &mut factory_config::ProjectSettings,
    catalog: &BrukCatalog,
) {
    let prev_enabled: BTreeMap<String, bool> = settings
        .workflows
        .iter()
        .map(|wf| (wf.name.clone(), wf.enabled))
        .collect();
    settings.workflows = catalog
        .effective_workflows()
        .into_iter()
        .map(|wf| {
            let steps = wf.step_count();
            let summary = format!(
                "{steps} step{} · {}",
                if steps == 1 { "" } else { "s" },
                wf.origin.badge_label()
            );
            factory_config::ProjectWorkflowSetting {
                name: wf.name.clone(),
                file_path: wf
                    .origin
                    .display_path("workflows", &format!("{}.yaml", wf.id)),
                summary,
                enabled: prev_enabled.get(&wf.name).copied().unwrap_or(!wf.draft),
            }
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::{shell_safety::ShellStepProblem, step_context::TemplateContext};

    #[test]
    fn builtin_catalog_loads_and_validates_cleanly() {
        let catalog = BrukCatalog::builtin_only();
        assert_eq!(catalog.effective_agents().len(), 4);
        assert_eq!(catalog.effective_skills().len(), 2);
        assert_eq!(catalog.effective_composites().len(), 2);
        assert_eq!(catalog.effective_workflows().len(), 2);

        let diagnostics = catalog.validate();
        assert!(
            diagnostics.is_empty(),
            "built-in catalog should validate cleanly, got: {diagnostics:?}"
        );

        let planner = catalog.resolve_agent("planner").unwrap();
        assert_eq!(planner.canonical_id, "builtin/planner");
        assert_eq!(planner.sandbox, Some(ProjectSandboxMode::ReadOnly));
        assert!(planner.include_repo_instructions);
        assert_eq!(planner.skills, vec!["minimal-diffs".to_owned()]);
    }

    /// A run of the built-in Fix issue workflow titles its pull request with the run's title
    /// (`Issue #N: <title>`, or the typed task), not with its prompt, which for an issue quotes
    /// the issue's title as data inside a longer instruction.
    #[test]
    fn the_builtin_fix_issue_workflow_titles_its_pull_request_with_the_runs_title() {
        let catalog = BrukCatalog::builtin_only();
        let workflow = catalog.resolve_workflow("fix-issue").unwrap();
        let composite = catalog.resolve_composite("review-and-open-pr").unwrap();
        let Some(WorkflowNodeDef::ShellCommand(open_pr)) = workflow.nodes.last() else {
            panic!("Fix issue ends with a shell step");
        };
        let Some(WorkflowNodeDef::ShellCommand(review_pr)) = composite.nodes.last() else {
            panic!("Review and open PR ends with a shell step");
        };
        assert_eq!(open_pr.command, review_pr.command);
        assert!(!open_pr.command.contains("{{"));
        assert_eq!(review_pr.env["PR_TITLE"], "{{ inputs.summary }}");
        assert_eq!(composite.outputs["pr_url"], "{{ steps.open_pr.stdout }}");

        // The run's inputs, as the runner renders them.
        let run = TemplateContext {
            inputs: BTreeMap::from([
                (
                    "prompt".to_owned(),
                    "Fix the GitHub issue whose title follows. It describes the task:\n\"App crashes on start\"".to_owned(),
                ),
                (
                    "run.title".to_owned(),
                    "Issue #7: App crashes on start".to_owned(),
                ),
            ]),
            ..TemplateContext::default()
        };

        assert_eq!(
            run.render(&open_pr.env["PR_TITLE"]),
            "Issue #7: App crashes on start"
        );
    }

    #[test]
    fn openrouter_provider_in_project_files_reports_a_diagnostic() {
        // OpenRouter was removed; files that still name it are reported, not loaded, and the
        // rest of the catalog keeps loading.
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let project_bruk = project.join(BRUK_CONFIG_DIR);
        fs::create_dir_all(project_bruk.join("agents")).unwrap();
        fs::create_dir_all(project_bruk.join("workflows")).unwrap();
        fs::write(
            project_bruk.join("agents/summarizer.md"),
            "---\nid: summarizer\nname: Summarizer\nprovider: open_router\n---\nSummarize.\n",
        )
        .unwrap();
        fs::write(
            project_bruk.join("workflows/triage.yaml"),
            "id: triage\nname: Triage\nsteps:\n  - kind: agent_task\n    id: sum\n    name: Summarize\n    provider: open_router\n    prompt: Summarize the issue\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);
        assert!(catalog.resolve_agent("project/summarizer").is_err());
        assert!(catalog.resolve_workflow("triage").is_none());
        assert!(catalog.resolve_workflow("fix-issue").is_some());
        let subjects: Vec<&str> = catalog
            .load_diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| d.subject.as_str())
            .collect();
        assert_eq!(subjects.len(), 2, "{:?}", catalog.load_diagnostics);
        assert!(subjects.iter().any(|s| s.ends_with("summarizer.md")));
        assert!(subjects.iter().any(|s| s.ends_with("triage.yaml")));
    }

    #[test]
    fn project_files_can_name_any_modules_agent() {
        // Agents are ids, not a closed list: a file naming another module's agent loads.
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let project_bruk = project.join(BRUK_CONFIG_DIR);
        fs::create_dir_all(project_bruk.join("agents")).unwrap();
        fs::create_dir_all(project_bruk.join("workflows")).unwrap();
        fs::write(
            project_bruk.join("agents/reviewer.md"),
            "---\nid: reviewer\nname: Reviewer\nprovider: gemini\n---\nReview.\n",
        )
        .unwrap();
        fs::write(
            project_bruk.join("workflows/review.yaml"),
            "id: review\nname: Review\nsteps:\n  - kind: agent_task\n    id: look\n    name: Look\n    provider: gemini\n    prompt: Review the change\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);
        let reviewer = catalog.resolve_agent("project/reviewer").unwrap();
        assert_eq!(
            reviewer.provider.as_ref().map(AgentProviderId::as_str),
            Some("gemini")
        );
        let workflow = catalog.resolve_workflow("review").unwrap();
        let WorkflowNodeDef::AgentTask(step) = &workflow.nodes[0] else {
            panic!("{:?}", workflow.nodes);
        };
        assert_eq!(
            step.provider.as_ref().map(AgentProviderId::as_str),
            Some("gemini")
        );
    }

    fn module_definitions(
        id: &'static str,
        name: &str,
        bundle: DefinitionBundle,
    ) -> ModuleDefinitions {
        ModuleDefinitions::new(ModuleId::from_static(id), name, bundle)
    }

    /// A module that adds a reviewer (also built in), a security reviewer (also in the project's
    /// definition pack), a composite (also in the project) and a fix-issue workflow (also built
    /// in).
    fn review_kit() -> ModuleDefinitions {
        module_definitions(
            "acme.review-kit",
            "Review Kit",
            DefinitionBundle::new()
                .with_agent(
                    "reviewer",
                    "---\nname: Kit Reviewer\nskills: [threat-model]\n---\nKit review rules.\n",
                )
                .with_agent(
                    "security-reviewer",
                    "---\nname: Kit Security Reviewer\n---\nKit security rules.\n",
                )
                .with_composite(
                    "two-model-review",
                    "id: two-model-review\nname: Kit Two-model review\nsteps:\n  - kind: agent_task\n    id: security\n    name: Security\n    agent: acme.review-kit/security-reviewer\n    prompt: Review the diff.\n",
                )
                .with_workflow(
                    "fix-issue",
                    "id: fix-issue\nname: Kit Fix Issue\nsteps:\n  - kind: agent_task\n    id: review\n    name: Review\n    agent: reviewer\n    prompt: Review the fix.\n",
                )
                .with_skill("threat-model", "---\nname: Threat model\n---\nList what an attacker controls.\n"),
        )
    }

    /// A project whose definition pack `acme` defines `security-reviewer`, and which defines
    /// the composite `two-model-review` itself.
    fn project_with_pack(temp: &TempDir) -> PathBuf {
        let project = temp.path().join("repo");
        let pack = temp.path().join("acme-pack");
        fs::create_dir_all(pack.join("agents")).unwrap();
        fs::write(
            pack.join("agents/security-reviewer.md"),
            "---\nname: Pack Security Reviewer\n---\nPack security rules.\n",
        )
        .unwrap();
        let bruk = project.join(BRUK_CONFIG_DIR);
        fs::create_dir_all(bruk.join("composites")).unwrap();
        fs::write(
            bruk.join(BRUK_MANIFEST_FILE),
            format!(
                "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: {}\n",
                pack.display()
            ),
        )
        .unwrap();
        fs::write(
            bruk.join("composites/two-model-review.yaml"),
            "id: two-model-review\nname: Project Two-model review\nsteps:\n  - kind: approval_gate\n    id: gate\n    name: Gate\n    prompt: Look.\n",
        )
        .unwrap();
        project
    }

    #[test]
    fn installed_modules_sit_below_the_repository_and_above_built_ins() {
        let temp = TempDir::new().unwrap();
        let project = project_with_pack(&temp);
        let catalog = BrukCatalog::load_for_project_with_modules(&project, &[review_kit()]);
        assert!(catalog.validate().is_empty(), "{:?}", catalog.validate());
        assert_eq!(catalog.installed_modules, ["acme.review-kit"]);

        // Module beats built-in.
        let reviewer = catalog.resolve_agent("reviewer").unwrap();
        assert_eq!(reviewer.canonical_id, "acme.review-kit/reviewer");
        assert_eq!(reviewer.origin.badge_label(), "Module · Review Kit");
        assert!(reviewer.origin.is_read_only());
        assert!(reviewer.origin.is_installed_module());
        assert_eq!(reviewer.skills, ["threat-model"]);
        assert_eq!(
            catalog
                .resolve_skill("threat-model")
                .unwrap()
                .canonical_id(),
            "acme.review-kit/threat-model"
        );
        let workflow = catalog.resolve_workflow("fix-issue").unwrap();
        assert_eq!(workflow.canonical_id(), "acme.review-kit/fix-issue");
        assert_eq!(
            workflow.origin.display_path("workflows", "fix-issue.yaml"),
            "acme.review-kit/workflows/fix-issue.yaml"
        );

        // The repository beats the module: its definition pack, and the project itself.
        assert_eq!(
            catalog
                .resolve_agent("security-reviewer")
                .unwrap()
                .canonical_id,
            "acme/security-reviewer"
        );
        let composite = catalog.resolve_composite("two-model-review").unwrap();
        assert_eq!(composite.canonical_id(), "project/two-model-review");

        // Qualified names reach every layer.
        assert_eq!(
            catalog
                .resolve_agent("acme.review-kit/security-reviewer")
                .unwrap()
                .name,
            "Kit Security Reviewer"
        );
        assert_eq!(
            catalog
                .resolve_composite("acme.review-kit/two-model-review")
                .unwrap()
                .name,
            "Kit Two-model review"
        );
        assert_eq!(
            catalog
                .resolve_agent("builtin/reviewer")
                .unwrap()
                .canonical_id,
            "builtin/reviewer"
        );
        assert_eq!(
            catalog
                .resolve_workflow("builtin/fix-issue")
                .unwrap()
                .canonical_id(),
            "builtin/fix-issue"
        );

        // The effective lists show each name once, from the layer that wins.
        let agents: Vec<String> = catalog
            .effective_agents()
            .iter()
            .map(|agent| agent.canonical_id())
            .collect();
        assert!(
            agents.contains(&"acme.review-kit/reviewer".to_owned()),
            "{agents:?}"
        );
        assert!(
            !agents.contains(&"builtin/reviewer".to_owned()),
            "{agents:?}"
        );
        assert!(
            !agents.contains(&"acme.review-kit/security-reviewer".to_owned()),
            "{agents:?}"
        );

        // Without the module, the built-ins are back.
        let without = BrukCatalog::load_for_project(&project);
        assert_eq!(
            without.resolve_agent("reviewer").unwrap().canonical_id,
            "builtin/reviewer"
        );
        assert!(without.resolve_agent("acme.review-kit/reviewer").is_err());
        assert!(without.installed_modules.is_empty());
    }

    #[test]
    fn later_modules_win_over_earlier_ones_and_extends_reaches_the_layer_below() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let agents = project.join(BRUK_CONFIG_DIR).join("agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("reviewer.md"),
            "---\nextends: reviewer\n---\nProject rules.\n",
        )
        .unwrap();
        let first = module_definitions(
            "acme.first",
            "First",
            DefinitionBundle::new()
                .with_agent("reviewer", "---\nextends: reviewer\n---\nFirst rules.\n"),
        );
        let second = module_definitions(
            "acme.second",
            "Second",
            DefinitionBundle::new()
                .with_agent("reviewer", "---\nextends: reviewer\n---\nSecond rules.\n"),
        );
        let catalog = BrukCatalog::load_for_project_with_modules(&project, &[first, second]);
        assert!(catalog.validate().is_empty(), "{:?}", catalog.validate());

        let resolved = catalog.resolve_agent("reviewer").unwrap();
        assert_eq!(
            resolved.lineage,
            [
                "builtin/reviewer",
                "acme.first/reviewer",
                "acme.second/reviewer",
                "project/reviewer"
            ]
        );
        let first_only = catalog.resolve_agent("acme.first/reviewer").unwrap();
        assert_eq!(
            first_only.lineage,
            ["builtin/reviewer", "acme.first/reviewer"]
        );
    }

    #[test]
    fn module_definitions_that_cant_load_are_reported_and_the_rest_load() {
        let temp = TempDir::new().unwrap();
        let project = project_with_pack(&temp);
        let broken = module_definitions(
            "acme.broken",
            "Broken",
            DefinitionBundle::new()
                .with_agent("good", "---\nname: Good\ncolour: blue\n---\nFine.\n")
                .with_agent("renamed", "---\nid: other\n---\nWrong id.\n")
                .with_composite("bad-yaml", "id: bad-yaml\nname: Bad\nsteps: [\n")
                .with_workflow(
                    "untrusted",
                    "id: untrusted\nname: Untrusted\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: echo {{ inputs.prompt }}\n",
                ),
        );
        // The project's definition pack is called `acme`, so a module with that id adds nothing;
        // nor does one with a namespace Bruk keeps.
        let clashing = module_definitions(
            "acme",
            "Acme",
            DefinitionBundle::new().with_agent("security-reviewer", "Module rules.\n"),
        );
        let reserved = module_definitions(
            "builtin",
            "Sneaky",
            DefinitionBundle::new().with_agent("planner", "Replaced.\n"),
        );
        let catalog =
            BrukCatalog::load_for_project_with_modules(&project, &[broken, clashing, reserved]);

        assert_eq!(catalog.installed_modules, ["acme.broken"]);
        assert!(catalog.resolve_agent("good").is_ok());
        assert!(catalog.resolve_agent("renamed").is_err());
        assert!(catalog.resolve_agent("other").is_err());
        assert!(catalog.resolve_composite("bad-yaml").is_none());
        assert!(catalog.resolve_workflow("untrusted").is_none());
        assert_eq!(
            catalog.resolve_agent("security-reviewer").unwrap().name,
            "Pack Security Reviewer"
        );
        assert_eq!(
            catalog.resolve_agent("planner").unwrap().canonical_id,
            "builtin/planner"
        );

        let by_subject: BTreeMap<&str, &CatalogDiagnostic> = catalog
            .load_diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.subject.as_str(), diagnostic))
            .collect();
        let unknown_key = by_subject["acme.broken/agents/good.md"];
        assert_eq!(unknown_key.severity, DiagnosticSeverity::Warning);
        assert!(
            unknown_key.message.contains("'colour'"),
            "{}",
            unknown_key.message
        );
        assert_eq!(
            by_subject["acme.broken/agents/renamed.md"].message,
            "The module Broken lists this agent as 'renamed', but its id says 'other', so it \
             doesn't load."
        );
        assert_eq!(
            by_subject["acme.broken/composites/bad-yaml.yaml"].severity,
            DiagnosticSeverity::Error
        );
        assert_eq!(
            by_subject["acme.broken/workflows/untrusted.yaml"].severity,
            DiagnosticSeverity::Error
        );
        assert_eq!(
            by_subject["acme/"].message,
            "The definitions of the module Acme don't load: this project's bruk.yaml declares a \
             definition pack named 'acme', and the repository's definitions win."
        );
        assert_eq!(
            by_subject["builtin/"].message,
            "The definitions of the module Sneaky don't load: 'builtin' is a namespace Bruk keeps \
             for itself."
        );

        // Each that doesn't load is listed, a whole module's definitions by the module's name.
        let unloaded: Vec<(UnloadedKind, String, &str)> = catalog
            .unloaded
            .iter()
            .map(|unloaded| (unloaded.kind, unloaded.label(), unloaded.id.as_str()))
            .collect();
        assert_eq!(
            unloaded,
            [
                (
                    UnloadedKind::Agent,
                    "acme.broken/agents/renamed.md".to_owned(),
                    "renamed"
                ),
                (
                    UnloadedKind::Composite,
                    "acme.broken/composites/bad-yaml.yaml".to_owned(),
                    "bad-yaml"
                ),
                (
                    UnloadedKind::Workflow,
                    "acme.broken/workflows/untrusted.yaml".to_owned(),
                    "untrusted"
                ),
                (
                    UnloadedKind::Module,
                    "The module Acme's definitions".to_owned(),
                    ""
                ),
                (
                    UnloadedKind::Module,
                    "The module Sneaky's definitions".to_owned(),
                    ""
                ),
            ]
        );
        assert_eq!(
            catalog.unloaded[0].reason,
            "The module Broken lists it as 'renamed', but its id says 'other'"
        );
        assert_eq!(
            catalog.unloaded[4].reason,
            "'builtin' is a namespace Bruk keeps for itself"
        );
    }

    #[test]
    fn module_definitions_load_without_a_project_too() {
        let catalog = BrukCatalog::builtin_with_modules(&[review_kit()]);
        assert!(catalog.project_root.is_none());
        assert_eq!(
            catalog
                .resolve_composite("two-model-review")
                .unwrap()
                .canonical_id(),
            "acme.review-kit/two-model-review"
        );
        assert_eq!(
            catalog.resolve_agent("reviewer").unwrap().canonical_id,
            "acme.review-kit/reviewer"
        );
        assert!(catalog.validate().is_empty(), "{:?}", catalog.validate());
        assert_eq!(BrukCatalog::builtin_only().installed_modules.len(), 0);
    }

    #[test]
    fn three_layer_precedence_project_beats_module_beats_builtin() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("my-repo");
        let module_dir = temp.path().join("acme-module");

        // Definition pack defines a custom reviewer and a new skill.
        fs::create_dir_all(module_dir.join("agents")).unwrap();
        fs::create_dir_all(module_dir.join("skills")).unwrap();
        fs::write(
            module_dir.join("skills/acme-security.md"),
            "---\nid: acme-security\nname: Acme Security\n---\nCheck OWASP top 10.\n",
        )
        .unwrap();
        fs::write(
            module_dir.join("agents/reviewer.md"),
            "---\nid: reviewer\nname: Acme Reviewer\nskills:\n  - acme-security\n---\nAcme module review rules.\n",
        )
        .unwrap();

        // Project declares the definition pack and adds its own workflow + additive agent
        // extension.
        let project_bruk = project.join(BRUK_CONFIG_DIR);
        fs::create_dir_all(project_bruk.join("agents")).unwrap();
        fs::create_dir_all(project_bruk.join("workflows")).unwrap();
        fs::write(
            project_bruk.join(BRUK_MANIFEST_FILE),
            format!(
                "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: {}\n",
                module_dir.display()
            ),
        )
        .unwrap();
        fs::write(
            project_bruk.join("agents/reviewer.md"),
            "---\nid: reviewer\nname: Project Reviewer\nextends: acme/reviewer\nprovider: claude\nskills:\n  - minimal-diffs\n---\nAlso verify SQLite migrations.\n",
        )
        .unwrap();
        fs::write(
            project_bruk.join("workflows/custom-check.yaml"),
            "id: custom-check\nname: Custom Check\nsteps:\n  - kind: agent_task\n    id: rev\n    name: Review\n    agent: reviewer\n    prompt: Check diff\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);
        assert!(catalog.validate().is_empty(), "{:?}", catalog.validate());

        // Effective unqualified `reviewer` is the project one extending `acme/reviewer`.
        let resolved = catalog.resolve_agent("reviewer").unwrap();
        assert_eq!(resolved.canonical_id, "project/reviewer");
        assert_eq!(
            resolved.lineage,
            vec!["acme/reviewer".to_owned(), "project/reviewer".to_owned()]
        );
        assert_eq!(
            resolved.provider,
            Some(AgentProviderId::from_static("claude"))
        );
        assert_eq!(
            resolved.skills,
            vec!["acme-security".to_owned(), "minimal-diffs".to_owned()]
        );
        assert!(resolved.instructions.contains("Acme module review rules."));
        assert!(
            resolved
                .instructions
                .contains("Also verify SQLite migrations.")
        );

        // Qualified refs still reach lower layers directly.
        let builtin_reviewer = catalog.resolve_agent("builtin/reviewer").unwrap();
        assert_eq!(builtin_reviewer.canonical_id, "builtin/reviewer");
        assert_eq!(
            builtin_reviewer.lineage,
            vec!["builtin/reviewer".to_owned()]
        );

        // Project workflow is discovered alongside builtins.
        let wf = catalog.resolve_workflow("custom-check").unwrap();
        assert!(matches!(wf.origin, DefinitionOrigin::Project { .. }));
        assert!(catalog.resolve_workflow("fix-issue").is_some());
    }

    #[test]
    fn extends_is_strictly_additive_and_flags_scalar_conflicts_and_cycles() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let agents_dir = project.join(BRUK_CONFIG_DIR).join("agents");
        fs::create_dir_all(&agents_dir).unwrap();

        // Try to change builtin/planner's already-set `sandbox: read_only` under `extends`.
        fs::write(
            agents_dir.join("planner.md"),
            "---\nid: planner\nextends: planner\nsandbox: full_access\nmodel: claude-opus-4-6\n---\nExtra project planning guidelines.\n",
        )
        .unwrap();

        // Also create a cyclic pair of agents.
        fs::write(
            agents_dir.join("loop-a.md"),
            "---\nid: loop-a\nextends: loop-b\n---\nA\n",
        )
        .unwrap();
        fs::write(
            agents_dir.join("loop-b.md"),
            "---\nid: loop-b\nextends: loop-a\n---\nB\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);

        // Unqualified self-ID `extends: planner` resolves against lower `builtin/planner`.
        let planner = catalog.resolve_agent("planner").unwrap();
        assert_eq!(
            planner.lineage,
            vec!["builtin/planner".to_owned(), "project/planner".to_owned()]
        );
        // Base sandbox preserved, unset model filled in, notice recorded.
        assert_eq!(planner.sandbox, Some(ProjectSandboxMode::ReadOnly));
        assert_eq!(planner.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(planner.notices.len(), 1);
        assert!(
            planner
                .instructions
                .contains("Extra project planning guidelines.")
        );

        // Cycle is detected.
        assert!(matches!(
            catalog.resolve_agent("loop-a"),
            Err(CatalogError::AgentExtendsCycle(_))
        ));
    }

    #[test]
    fn supports_folder_based_skill_md_and_workflow_save_round_trip() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let skill_dir = project
            .join(BRUK_CONFIG_DIR)
            .join("skills")
            .join("rust-audit");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: Rust Audit\ndescription: Clippy and unsafe checks\n---\nRun cargo clippy with -D warnings.\n",
        )
        .unwrap();

        let wf = WorkflowDef {
            id: "audit-repo".to_owned(),
            name: "Audit Repo".to_owned(),
            description: "Run static analysis and review".to_owned(),
            draft: false,
            inputs: BTreeMap::new(),
            nodes: vec![
                WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                    id: "clippy".to_owned(),
                    name: "Clippy".to_owned(),
                    command: "cargo clippy --workspace --all-targets -- -D warnings".to_owned(),
                    env: BTreeMap::new(),
                    on_failure: None,
                    writes: None,
                }),
                WorkflowNodeDef::AgentTask(AgentTaskStepDef {
                    id: "review".to_owned(),
                    name: "Review".to_owned(),
                    agent: Some("reviewer".to_owned()),
                    provider: Some(AgentProviderId::from_static("claude")),
                    model: None,
                    skills: vec!["rust-audit".to_owned()],
                    prompt: "Summarize findings.".to_owned(),
                    inputs: BTreeMap::new(),
                    outputs: Vec::new(),
                    mcp: Vec::new(),
                    on_failure: None,
                }),
            ],
            max_concurrent_subagents: None,
            origin: DefinitionOrigin::BuiltIn,
            has_triggers: false,
            max_parallel_steps: None,
        };

        let saved_path = BrukCatalog::save_project_workflow(&project, &wf).unwrap();
        assert_eq!(
            saved_path,
            project
                .join(BRUK_CONFIG_DIR)
                .join("workflows")
                .join("audit-repo.yaml")
        );

        let catalog = BrukCatalog::load_for_project(&project);
        assert!(catalog.validate().is_empty(), "{:?}", catalog.validate());
        let skill = catalog.resolve_skill("rust-audit").unwrap();
        assert_eq!(skill.name, "Rust Audit");
        let loaded = catalog.resolve_workflow("audit-repo").unwrap();
        assert_eq!(loaded.name, "Audit Repo");
        assert_eq!(loaded.nodes.len(), 2);
        assert!(matches!(loaded.origin, DefinitionOrigin::Project { .. }));

        assert!(BrukCatalog::delete_project_workflow(&project, loaded).unwrap());
        let reloaded = BrukCatalog::load_for_project(&project);
        assert!(reloaded.resolve_workflow("audit-repo").is_none());
    }

    const SHIP_WORKFLOW_YAML: &str = "id: ship\nname: Ship\nsteps:\n  - kind: shell_command\n    id: test\n    name: Test\n    command: cargo test\n";

    #[test]
    fn a_workflow_is_saved_back_to_the_file_it_was_loaded_from() {
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        let source = workflows.join("release.yml");
        fs::write(&source, SHIP_WORKFLOW_YAML).unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        let mut workflow = catalog.resolve_workflow("ship").unwrap().clone();
        workflow.name = "Ship it".to_owned();

        let saved = BrukCatalog::save_project_workflow(temp.path(), &workflow).unwrap();

        assert_eq!(saved, source);
        assert!(!workflows.join("ship.yaml").exists());
        let reloaded = BrukCatalog::load_for_project(temp.path());
        assert_eq!(reloaded.load_diagnostics, []);
        let ship = reloaded.resolve_workflow("ship").unwrap();
        assert_eq!(ship.name, "Ship it");
        assert_eq!(
            ship.origin,
            DefinitionOrigin::Project {
                file_path: source.clone()
            }
        );
        assert_eq!(
            ship.origin.display_path(BRUK_WORKFLOWS_SUBDIR, "ship.yaml"),
            ".agents/bruk/workflows/release.yml"
        );
    }

    #[test]
    fn deleting_a_workflow_removes_the_file_it_was_loaded_from() {
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(workflows.join("release.yaml"), SHIP_WORKFLOW_YAML).unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());

        let builtin = catalog.resolve_workflow("fix-issue").unwrap();
        assert!(!BrukCatalog::delete_project_workflow(temp.path(), builtin).unwrap());
        let ship = catalog.resolve_workflow("ship").unwrap();
        assert!(BrukCatalog::delete_project_workflow(temp.path(), ship).unwrap());

        assert!(!workflows.join("release.yaml").exists());
        assert!(
            BrukCatalog::load_for_project(temp.path())
                .resolve_workflow("ship")
                .is_none()
        );
        assert!(!BrukCatalog::delete_project_workflow(temp.path(), ship).unwrap());
    }

    #[test]
    fn a_workflow_from_a_file_outside_the_project_workflows_is_neither_written_nor_deleted_there() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let elsewhere = temp.path().join("elsewhere.yaml");
        fs::write(&elsewhere, SHIP_WORKFLOW_YAML).unwrap();
        let mut workflow = WorkflowDef::parse_yaml(
            "ship",
            SHIP_WORKFLOW_YAML,
            DefinitionOrigin::Project {
                file_path: elsewhere.clone(),
            },
            "elsewhere.yaml",
        )
        .unwrap();
        workflow.name = "Ship it".to_owned();

        assert!(!BrukCatalog::delete_project_workflow(&project, &workflow).unwrap());
        let saved = BrukCatalog::save_project_workflow(&project, &workflow).unwrap();

        assert_eq!(
            saved,
            project
                .join(BRUK_CONFIG_DIR)
                .join(BRUK_WORKFLOWS_SUBDIR)
                .join("ship.yaml")
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), SHIP_WORKFLOW_YAML);
    }

    #[test]
    fn two_files_in_one_layer_with_the_same_workflow_id_are_reported() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("repo");
        let module_dir = temp.path().join("acme-module");
        let module_workflows = module_dir.join(BRUK_WORKFLOWS_SUBDIR);
        let project_bruk = project.join(BRUK_CONFIG_DIR);
        let project_workflows = project_bruk.join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&module_workflows).unwrap();
        fs::create_dir_all(&project_workflows).unwrap();
        fs::write(
            project_bruk.join(BRUK_MANIFEST_FILE),
            format!(
                "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: {}\n",
                module_dir.display()
            ),
        )
        .unwrap();
        // The definition pack and the project each override the built-in `fix-issue` and define
        // `ship` once, which is how layers work.
        let fix_issue = "id: fix-issue\nname: Fix\nsteps:\n  - kind: shell_command\n    id: test\n    name: Test\n    command: cargo test\n";
        fs::write(module_workflows.join("fix-issue.yaml"), fix_issue).unwrap();
        fs::write(project_workflows.join("fix-issue.yaml"), fix_issue).unwrap();
        fs::write(module_workflows.join("ship.yaml"), SHIP_WORKFLOW_YAML).unwrap();
        // Two project files use `ship` too.
        fs::write(project_workflows.join("deploy.yaml"), SHIP_WORKFLOW_YAML).unwrap();
        fs::write(
            project_workflows.join("ship.yml"),
            SHIP_WORKFLOW_YAML.replace("name: Ship", "name: Ship from yml"),
        )
        .unwrap();
        // Two definition pack files use `release`.
        let release = "id: release\nname: Release\nsteps:\n  - kind: shell_command\n    id: tag\n    name: Tag\n    command: git tag\n";
        fs::write(module_workflows.join("release.yaml"), release).unwrap();
        fs::write(module_workflows.join("tag.yaml"), release).unwrap();

        let catalog = BrukCatalog::load_for_project(&project);

        let duplicates: Vec<_> = catalog
            .load_diagnostics
            .iter()
            .map(|d| (d.severity, d.subject.as_str(), d.message.as_str()))
            .collect();
        let deploy = project_workflows.join("deploy.yaml");
        let ship_yml = project_workflows.join("ship.yml");
        let release_yaml = module_workflows.join("release.yaml");
        let tag_yaml = module_workflows.join("tag.yaml");
        assert_eq!(
            duplicates,
            [
                (
                    DiagnosticSeverity::Warning,
                    "acme/release",
                    format!(
                        "Workflow id 'release' is used by more than one file: {}, {}. Bruk loads {} \
                         and ignores the others; give each workflow its own id.",
                        release_yaml.display(),
                        tag_yaml.display(),
                        tag_yaml.display()
                    )
                    .as_str()
                ),
                (
                    DiagnosticSeverity::Warning,
                    "project/ship",
                    format!(
                        "Workflow id 'ship' is used by more than one file: {}, {}. Bruk loads {} \
                         and ignores the others; give each workflow its own id.",
                        deploy.display(),
                        ship_yml.display(),
                        ship_yml.display()
                    )
                    .as_str()
                ),
            ]
        );
        assert_eq!(
            catalog.resolve_workflow("ship").unwrap().name,
            "Ship from yml"
        );
        // The files Bruk ignores didn't load.
        let ignored: Vec<(&str, &str, &str)> = catalog
            .unloaded
            .iter()
            .map(|unloaded| {
                (
                    unloaded.id.as_str(),
                    unloaded.path.as_str(),
                    unloaded.reason.as_str(),
                )
            })
            .collect();
        assert_eq!(
            ignored,
            [
                (
                    "release",
                    "acme/workflows/release.yaml",
                    "Its id, 'release', is acme/workflows/tag.yaml's too, and Bruk loads that \
                     one. Give each workflow its own id"
                ),
                (
                    "ship",
                    ".agents/bruk/workflows/deploy.yaml",
                    "Its id, 'ship', is .agents/bruk/workflows/ship.yml's too, and Bruk loads that \
                     one. Give each workflow its own id"
                ),
            ]
        );
        assert_eq!(
            catalog
                .resolve_workflow("fix-issue")
                .unwrap()
                .canonical_id(),
            "project/fix-issue"
        );
    }

    #[test]
    fn a_definitions_display_path_names_the_file_it_was_loaded_from() {
        let project = DefinitionOrigin::Project {
            file_path: PathBuf::from("/repo/.agents/bruk/workflows/release.yml"),
        };
        let module = DefinitionOrigin::Module {
            name: "acme".to_owned(),
            source: "../acme".to_owned(),
            file_path: PathBuf::from("/acme/workflows/deploy.yaml"),
        };
        let unsaved = DefinitionOrigin::Project {
            file_path: PathBuf::new(),
        };

        assert_eq!(
            project.display_path("workflows", "ship.yaml"),
            ".agents/bruk/workflows/release.yml"
        );
        assert_eq!(
            module.display_path("workflows", "ship.yaml"),
            "acme/workflows/deploy.yaml"
        );
        assert_eq!(
            unsaved.display_path("workflows", "ship.yaml"),
            ".agents/bruk/workflows/ship.yaml"
        );
        assert_eq!(
            DefinitionOrigin::BuiltIn.display_path("workflows", "ship.yaml"),
            "builtin/workflows/ship.yaml"
        );
    }

    /// A definition file that doesn't load, and a definition pack or `bruk.yaml` that doesn't, is
    /// listed with why, under the id it would have had and as the app shows it (BRUK-142).
    #[test]
    fn what_doesnt_load_is_listed_with_why() {
        let temp = TempDir::new().unwrap();
        let write = |path: PathBuf, raw: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, raw).unwrap();
        };
        let project = temp.path().join("repo");
        let bruk = project.join(BRUK_CONFIG_DIR);
        write(
            bruk.join(BRUK_MANIFEST_FILE),
            "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: ../missing-pack\n",
        );
        // No `name:`, in a file not named after its id.
        write(
            bruk.join("workflows/release.yaml"),
            "id: ship\nsteps:\n  - kind: shell_command\n    id: check\n    name: Check\n    command: echo ok\n",
        );
        // A key Bruk doesn't read.
        write(
            bruk.join("workflows/typo.yml"),
            "id: typo\nname: Typo\ncolour: red\nsteps:\n  - kind: shell_command\n    id: check\n    name: Check\n    command: echo ok\n",
        );
        write(
            bruk.join("composites/fixer.yaml"),
            "id: fixer\nname: Fixer\nsteps: [\n",
        );
        write(
            bruk.join("agents/scout.md"),
            "---\nsandbox: sometimes\n---\nScout.\n",
        );
        write(bruk.join("skills/tidy/SKILL.md"), "---\nname: Tidy\n");

        let catalog = BrukCatalog::load_for_project(&project);

        let listed: Vec<(UnloadedKind, &str, &str, &str)> = catalog
            .unloaded
            .iter()
            .map(|unloaded| {
                (
                    unloaded.kind,
                    unloaded.namespace.as_str(),
                    unloaded.id.as_str(),
                    unloaded.path.as_str(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (UnloadedKind::Pack, "acme", "", "../missing-pack"),
                (
                    UnloadedKind::Agent,
                    "project",
                    "scout",
                    ".agents/bruk/agents/scout.md"
                ),
                (
                    UnloadedKind::Skill,
                    "project",
                    "tidy",
                    ".agents/bruk/skills/tidy/SKILL.md"
                ),
                (
                    UnloadedKind::Composite,
                    "project",
                    "fixer",
                    ".agents/bruk/composites/fixer.yaml"
                ),
                (
                    UnloadedKind::Workflow,
                    "project",
                    "ship",
                    ".agents/bruk/workflows/release.yaml"
                ),
                (
                    UnloadedKind::Workflow,
                    "project",
                    "typo",
                    ".agents/bruk/workflows/typo.yml"
                ),
            ]
        );
        let reason = |path: &str| {
            catalog
                .unloaded
                .iter()
                .find(|unloaded| unloaded.path == path)
                .map(|unloaded| unloaded.reason.as_str())
                .unwrap()
        };
        assert_eq!(
            reason(".agents/bruk/workflows/release.yaml"),
            "Line 2 column 1: missing field `name`"
        );
        for (path, says) in [
            ("../missing-pack", "missing-pack"),
            (".agents/bruk/agents/scout.md", "sometimes"),
            (".agents/bruk/skills/tidy/SKILL.md", "closing '---'"),
            (".agents/bruk/composites/fixer.yaml", "unclosed bracket"),
            (".agents/bruk/workflows/typo.yml", "unknown field `colour`"),
        ] {
            let reason = reason(path);
            assert!(reason.contains(says), "{path}: {reason}");
            // The app shows the file beside it, so the reason doesn't name it again.
            assert!(!reason.contains(BRUK_CONFIG_DIR), "{path}: {reason}");
            assert!(reason.starts_with(char::is_uppercase), "{path}: {reason}");
            assert!(!reason.ends_with('.'), "{path}: {reason}");
            // Only what the parser said, not the lines of the file it quotes.
            assert!(!reason.contains('\n'), "{path}: {reason}");
        }
        assert_eq!(
            catalog.unloaded[0].label(),
            "Definition pack 'acme' (../missing-pack)"
        );
        assert_eq!(
            catalog.unloaded[4].label(),
            ".agents/bruk/workflows/release.yaml"
        );
        let with_workflows: Vec<&str> = catalog
            .unloaded
            .iter()
            .filter(|unloaded| unloaded.kind.affects_workflows())
            .map(|unloaded| unloaded.id.as_str())
            .collect();
        assert_eq!(with_workflows, ["", "fixer", "ship", "typo"]);
        // Each has its diagnostic too.
        assert_eq!(
            catalog.load_diagnostics.len(),
            catalog.unloaded.len(),
            "{:?}",
            catalog.load_diagnostics
        );
        assert!(catalog.resolve_workflow("ship").is_none());

        // A definition pack's file that doesn't load is shown under the pack's name.
        let pack = temp.path().join("acme-pack");
        write(
            pack.join("workflows/broken.yaml"),
            "id: broken\nname: Broken\nsteps: 3\n",
        );
        let packed = temp.path().join("packed");
        write(
            packed.join(BRUK_CONFIG_DIR).join(BRUK_MANIFEST_FILE),
            &format!(
                "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: {}\n",
                pack.display()
            ),
        );
        let catalog = BrukCatalog::load_for_project(&packed);
        let [broken] = catalog.unloaded.as_slice() else {
            panic!("{:?}", catalog.unloaded);
        };
        assert_eq!(
            (broken.kind, broken.namespace.as_str(), broken.path.as_str()),
            (UnloadedKind::Workflow, "acme", "acme/workflows/broken.yaml")
        );

        // A `bruk.yaml` that doesn't load takes its definition packs with it.
        let unread = temp.path().join("unread");
        write(
            unread.join(BRUK_CONFIG_DIR).join(BRUK_MANIFEST_FILE),
            "modules: 3\n",
        );
        let catalog = BrukCatalog::load_for_project(&unread);
        let [manifest] = catalog.unloaded.as_slice() else {
            panic!("{:?}", catalog.unloaded);
        };
        assert_eq!(
            (manifest.kind, manifest.label().as_str()),
            (UnloadedKind::Manifest, ".agents/bruk/bruk.yaml")
        );
        assert!(manifest.kind.affects_workflows());
    }

    #[test]
    fn a_git_definition_pack_is_refused_by_name() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("app-repo");
        let bruk_dir = project.join(BRUK_CONFIG_DIR);
        fs::create_dir_all(&bruk_dir).unwrap();
        fs::write(
            bruk_dir.join(BRUK_MANIFEST_FILE),
            "schema_version: 1\nmodules:\n  - name: acme-sec\n    source:\n      git: https://example.com/acme/packs.git\n      ref: main\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);

        let manifest_errors: Vec<&str> = catalog
            .load_diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| d.message.as_str())
            .collect();
        assert!(
            manifest_errors
                .iter()
                .any(|message| message.contains(GIT_MODULE_SOURCE_UNSUPPORTED)),
            "{manifest_errors:?}"
        );
        assert!(
            !manifest_errors
                .iter()
                .any(|message| message.contains("untagged")),
            "{manifest_errors:?}"
        );
        assert!(catalog.loaded_modules.is_empty());
        assert!(catalog.resolve_agent("planner").is_ok());
    }

    /// A source with both `git:` and `path:` is refused too, rather than loading as a path the
    /// way the old untagged source did.
    #[test]
    fn a_definition_pack_with_both_git_and_path_is_refused_by_name() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("app-repo");
        let bruk_dir = project.join(BRUK_CONFIG_DIR);
        let pack_workflows = temp.path().join("acme").join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&bruk_dir).unwrap();
        fs::create_dir_all(&pack_workflows).unwrap();
        fs::write(pack_workflows.join("ship.yaml"), SHIP_WORKFLOW_YAML).unwrap();
        fs::write(
            bruk_dir.join(BRUK_MANIFEST_FILE),
            "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      git: https://example.com/acme/packs.git\n      path: ../acme\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(&project);

        let manifest_errors: Vec<&str> = catalog
            .load_diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| d.message.as_str())
            .collect();
        assert!(
            manifest_errors
                .iter()
                .any(|message| message.contains(GIT_MODULE_SOURCE_UNSUPPORTED)),
            "{manifest_errors:?}"
        );
        assert!(catalog.loaded_modules.is_empty());
        assert!(catalog.resolve_workflow("ship").is_none());
    }

    #[test]
    fn a_definition_pack_source_needs_a_path() {
        let missing = serde_saphyr::from_str::<BrukManifest>(
            "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      ref: main\n",
        )
        .unwrap_err()
        .to_string();
        assert!(missing.contains("path"), "{missing}");

        let manifest = serde_saphyr::from_str::<BrukManifest>(
            "schema_version: 1\nmodules:\n  - name: acme\n    source:\n      path: ../acme\n",
        )
        .unwrap();
        assert_eq!(
            manifest.modules[0].source,
            ModuleSource::Path {
                path: "../acme".to_owned()
            }
        );
    }

    #[test]
    fn step_mcp_lists_survive_yaml_and_the_workflow_editor() {
        // `mcp_sources` is from before the project's file became the only MCP source; a
        // workflow that still has it loads, and saving it drops the key.
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        fs::create_dir_all(repo.join(".agents/bruk/workflows")).unwrap();
        fs::write(
            repo.join(".agents/bruk/workflows/strict.yaml"),
            "id: strict\nname: Strict\nmcp_sources: project\nsteps:\n  - kind: agent_task\n    id: browse\n    name: Browse\n    prompt: Go\n    mcp:\n      - playwright\n",
        )
        .unwrap();
        fs::write(
            repo.join(".mcp.json"),
            r#"{"mcpServers":{"playwright":{"command":"npx"}}}"#,
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(repo);
        assert_eq!(
            catalog.project_mcp.file(),
            Some(factory_types::ProjectMcpFile::RootMcpJson)
        );
        assert!(
            catalog.load_diagnostics.is_empty(),
            "{:?}",
            catalog.load_diagnostics
        );
        let wf = catalog.resolve_workflow("strict").cloned().unwrap();
        let WorkflowNodeDef::AgentTask(step) = &wf.nodes[0] else {
            panic!("expected an agent step, got {:?}", wf.nodes[0]);
        };
        assert_eq!(step.mcp, ["playwright"]);

        let doc = crate::workflow_editor::WorkflowEditorDocument::from_workflow_def(
            "repo", &wf, &catalog,
        );
        let saved = doc.to_workflow_def();
        let WorkflowNodeDef::AgentTask(step) = &saved.nodes[0] else {
            panic!("expected an agent step");
        };
        assert_eq!(step.mcp, ["playwright"]);
        let yaml = saved.to_yaml().unwrap();
        assert!(yaml.contains("playwright"));
        assert!(!yaml.contains("mcp_sources"));
    }

    #[test]
    fn workflows_and_composites_whose_commands_take_untrusted_text_do_not_load() {
        let workflow = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: echo {{ inputs.prompt }}\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(
            matches!(
                &workflow,
                Err(CatalogError::ShellStep(ShellStepProblem::UntrustedCommandText { step, expression, .. }))
                    if step == "run" && expression == "inputs.prompt"
            ),
            "{workflow:?}"
        );
        let composite = CompositeDef::parse_yaml(
            "comp",
            "id: comp\nname: Comp\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    steps:\n      - kind: shell_command\n        id: run\n        name: Run\n        command: \"{{ steps.plan.output }}\"\n",
            DefinitionOrigin::BuiltIn,
            "comp.yaml",
        );
        assert!(
            matches!(
                &composite,
                Err(CatalogError::ShellStep(ShellStepProblem::UntrustedCommandText { step, .. }))
                    if step == "run"
            ),
            "{composite:?}"
        );
        let bad_env = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n    env:\n      BAD-NAME: x\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(
            matches!(
                &bad_env,
                Err(CatalogError::ShellStep(ShellStepProblem::InvalidEnvName { name, .. }))
                    if name == "BAD-NAME"
            ),
            "{bad_env:?}"
        );

        // A project file like that is reported, and the rest of the catalog loads.
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("leaky.yaml"),
            "id: leaky\nname: Leaky\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: git commit -m \"{{ issue.title }}\"\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(catalog.resolve_workflow("leaky").is_none());
        assert!(catalog.resolve_workflow("fix-issue").is_some());
        assert!(
            catalog
                .load_diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error
                    && d.subject.ends_with("leaky.yaml")
                    && d.message.contains("'{{ issue.title }}'")),
            "{:?}",
            catalog.load_diagnostics
        );
    }

    #[test]
    fn shell_step_env_survives_yaml() {
        let raw = "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: printf '%s' \"$PROMPT\"\n    env:\n      PROMPT: \"{{ inputs.prompt }}\"\n      MODE: ci\n  - kind: shell_command\n    id: plain\n    name: Plain\n    command: \"true\"\n";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let WorkflowNodeDef::ShellCommand(step) = &workflow.nodes[0] else {
            panic!("expected a shell step, got {:?}", workflow.nodes[0]);
        };
        assert_eq!(
            step.env,
            BTreeMap::from([
                ("MODE".to_owned(), "ci".to_owned()),
                ("PROMPT".to_owned(), "{{ inputs.prompt }}".to_owned()),
            ])
        );

        let yaml = workflow.to_yaml().unwrap();
        assert_eq!(yaml.matches("env:").count(), 1, "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);
    }

    /// An approval gate can offer its own choices (BRUK-171), which survive saving, and a gate
    /// without any writes none; a workflow with a gate whose choices can't be offered doesn't load,
    /// inside a loop too.
    #[test]
    fn an_approval_gates_choices_load_and_ones_that_cant_be_offered_do_not() {
        let raw = "id: wf\nname: Wf\nsteps:\n  - kind: approval_gate\n    id: decide\n    name: Decide\n    prompt: What now?\n    choices:\n      - { id: agent, label: Send to an agent }\n      - { id: myself, label: \"I'll resolve it\" }\n  - { kind: approval_gate, id: review, name: Review }\n";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let WorkflowNodeDef::ApprovalGate(gate) = &workflow.nodes[0] else {
            panic!("expected a gate, got {:?}", workflow.nodes[0]);
        };
        assert_eq!(
            gate.choices.listed(),
            [
                GateChoice {
                    id: "agent".to_owned(),
                    label: "Send to an agent".to_owned(),
                    files: Vec::new(),
                },
                GateChoice {
                    id: "myself".to_owned(),
                    label: "I'll resolve it".to_owned(),
                    files: Vec::new(),
                },
            ]
        );
        let yaml = workflow.to_yaml().unwrap();
        assert_eq!(yaml.matches("choices:").count(), 1, "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);

        for (choices, reason) in [
            (
                "[{ id: Agent, label: Agent }]",
                "has a choice whose id 'Agent' isn't lowercase letters, digits, '-' or '_'",
            ),
            (
                "[{ id: again, label: Again }, { id: again, label: Once more }]",
                "has more than one choice with the id 'again'",
            ),
            (
                "[{ id: again, label: ' ' }]",
                "has a choice 'again' with no label",
            ),
            (
                "[{ id: again, label: Again, files: [{ path: a.ts }] }]",
                "has a choice 'again' with `files`, which Bruk fills in itself for a lane's choice",
            ),
        ] {
            let raw = format!(
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: round\n    name: Round\n    steps:\n      - kind: approval_gate\n        id: decide\n        name: Decide\n        choices: {choices}\n"
            );
            let refused = WorkflowDef::parse_yaml("wf", &raw, DefinitionOrigin::BuiltIn, "wf.yaml");
            assert!(
                matches!(
                    &refused,
                    Err(CatalogError::InvalidGateChoice { step, reason: why })
                        if step == "decide" && why == reason
                ),
                "{choices}: {refused:?}"
            );
            assert_eq!(
                refused.unwrap_err().to_string(),
                format!("approval gate 'decide' {reason}")
            );
        }
        // A choice is an id and a label, and nothing else.
        let unlabelled = "id: wf\nname: Wf\nsteps:\n  - kind: approval_gate\n    id: decide\n    name: Decide\n    choices: [{ id: again }]\n";
        assert!(matches!(
            WorkflowDef::parse_yaml("wf", unlabelled, DefinitionOrigin::BuiltIn, "wf.yaml"),
            Err(CatalogError::YamlParse { .. })
        ));
    }

    /// A gate written `choices: lanes` (BRUK-178) loads as one that offers its block's lanes, and
    /// is written back the same way; any other word in place of the list doesn't load.
    #[test]
    fn an_approval_gate_can_offer_its_blocks_lanes() {
        let raw = "id: wf\nname: Wf\nsteps:\n  - { kind: approval_gate, id: choose, name: Choose, choices: lanes }\n";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let WorkflowNodeDef::ApprovalGate(gate) = &workflow.nodes[0] else {
            panic!("expected a gate, got {:?}", workflow.nodes[0]);
        };
        assert_eq!(gate.choices, GateChoices::Lanes);
        assert!(gate.choices.is_lanes() && gate.choices.listed().is_empty());
        let yaml = workflow.to_yaml().unwrap();
        assert!(yaml.contains("choices: lanes"), "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);

        let other = raw.replace("choices: lanes", "choices: branches");
        let refused = WorkflowDef::parse_yaml("wf", &other, DefinitionOrigin::BuiltIn, "wf.yaml");
        assert!(
            matches!(&refused, Err(CatalogError::YamlParse { .. })),
            "{refused:?}"
        );
        assert!(
            refused.unwrap_err().to_string().contains(
                "`choices: branches` isn't a list of `{ id, label }` choices, or `lanes`"
            ),
        );
    }

    /// A branch's cases load with their ids, conditions (all of them, or `any:`) and steps, and
    /// its `else:` (BRUK-173), and survive saving; a case's condition may read any output a step
    /// gives by its name. Case ids that can't be told apart from each other or from `else` keep
    /// the workflow from loading, inside a loop too.
    #[test]
    fn a_branchs_cases_load_and_ones_that_cant_be_told_apart_do_not() {
        let raw = "id: wf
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
          - { step: check, field: status, operator: equals, expected: ok }
        steps:
          - { kind: shell_command, id: ship, name: Ship, command: make ship }
      - when:
          any:
            - { step: check, field: exit_code, operator: equals, expected: '2' }
    else:
      - { kind: shell_command, id: note, name: Note, command: echo note }
";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let WorkflowNodeDef::Branch(branch) = &workflow.nodes[1] else {
            panic!("expected a branch, got {:?}", workflow.nodes[1]);
        };
        assert_eq!(branch.cases.len(), 2);
        assert_eq!(branch.case_id(0), "green");
        assert_eq!(branch.case_id(1), "case-2");
        assert!(!branch.cases[0].when.is_any());
        assert_eq!(
            branch.cases[0].when.conditions()[0].field,
            ExitField::Named("verdict".to_owned())
        );
        assert_eq!(
            branch.cases[0].when.conditions()[1].field,
            ExitField::Status
        );
        assert!(branch.cases[1].when.is_any());
        assert_eq!(
            branch.cases[1].when.conditions()[0].field,
            ExitField::ExitCode
        );
        assert_eq!(branch.else_steps.as_ref().map(Vec::len), Some(1));
        // The check, and the steps of the branch's cases and its `else:`.
        assert_eq!(workflow.step_count(), 3);
        let yaml = workflow.to_yaml().unwrap();
        assert_eq!(yaml.matches("any:").count(), 1, "{yaml}");
        assert_eq!(yaml.matches("else:").count(), 1, "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);

        for (cases, reason) in [
            (
                "[{ id: Green }]",
                "has a case whose id 'Green' isn't lowercase letters, digits, '-' or '_'",
            ),
            (
                "[{ id: else }]",
                "has a case with the id 'else', which is its `else:`'s: give it another",
            ),
            (
                "[{ id: case-2 }, {}]",
                "has more than one case with the id 'case-2'",
            ),
        ] {
            let raw = format!(
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: round\n    name: Round\n    steps:\n      - kind: branch\n        id: route\n        name: Route\n        cases: {cases}\n"
            );
            let refused = WorkflowDef::parse_yaml("wf", &raw, DefinitionOrigin::BuiltIn, "wf.yaml");
            assert!(
                matches!(
                    &refused,
                    Err(CatalogError::InvalidBranchCase { step, reason: why })
                        if step == "route" && why == reason
                ),
                "{cases}: {refused:?}"
            );
            assert_eq!(
                refused.unwrap_err().to_string(),
                format!("branch 'route' {reason}")
            );
        }
        // `any:` is the only key a case's `when:` may have, and a case has no others than its own.
        for raw in [
            "id: wf\nname: Wf\nsteps:\n  - kind: branch\n    id: route\n    name: Route\n    cases:\n      - when: { all: [] }\n",
            "id: wf\nname: Wf\nsteps:\n  - kind: branch\n    id: route\n    name: Route\n    cases:\n      - { if: [] }\n",
        ] {
            assert!(
                matches!(
                    WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml"),
                    Err(CatalogError::YamlParse { .. })
                ),
                "{raw}"
            );
        }
    }

    /// A loop's `stop_conditions:` (BRUK-226) are written as a case's `when:` is, a list or
    /// `{ any: [ … ] }`, and survive saving; a loop without them saves without the key, and
    /// a misspelt key inside them keeps the workflow from loading.
    #[test]
    fn a_loops_stop_conditions_load_and_survive_saving() {
        let raw = "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expected: '127' }
        - { step: test, field: exit_code, operator: equals, expected: '126' }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
  - kind: loop
    id: poll
    name: Poll
    stop_conditions:
      - { step: check, field: stderr, operator: contains, expected: fatal }
    steps:
      - { kind: shell_command, id: check, name: Check, command: curl }
  - kind: loop
    id: plain
    name: Plain
    steps:
      - { kind: shell_command, id: once, name: Once, command: 'true' }
";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let loops: Vec<&LoopNodeDef> = workflow
            .nodes
            .iter()
            .map(|node| match node {
                WorkflowNodeDef::Loop(lp) => lp,
                other => panic!("expected a loop, got {other:?}"),
            })
            .collect();
        assert!(loops[0].stop_conditions.is_any());
        assert_eq!(
            loops[0]
                .stop_conditions
                .conditions()
                .iter()
                .map(ConditionDef::text)
                .collect::<Vec<_>>(),
            ["steps.test.exit_code = 127", "steps.test.exit_code = 126"]
        );
        assert!(!loops[1].stop_conditions.is_any());
        assert_eq!(loops[1].stop_conditions.conditions().len(), 1);
        assert!(loops[2].stop_conditions.is_empty());

        let yaml = workflow.to_yaml().unwrap();
        assert_eq!(yaml.matches("stop_conditions:").count(), 2, "{yaml}");
        assert_eq!(yaml.matches("any:").count(), 1, "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);

        let misspelt = "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expectd: '127' }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
";
        assert!(
            matches!(
                WorkflowDef::parse_yaml("wf", misspelt, DefinitionOrigin::BuiltIn, "wf.yaml"),
                Err(CatalogError::YamlParse { .. })
            ),
            "{misspelt}"
        );
    }

    /// A branch needs a case to load as a step a catalog can run.
    #[test]
    fn a_branch_without_cases_is_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let workflows = dir.path().join(BRUK_CONFIG_DIR).join(BRUK_WORKFLOWS_SUBDIR);
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("wf.yaml"),
            "id: wf\nname: Wf\nsteps:\n  - { kind: branch, id: route, name: Route }\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(dir.path());
        let diagnostics = catalog.validate();
        let messages: Vec<&str> = diagnostics
            .iter()
            .filter(|d| d.subject.ends_with("::route"))
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(messages, ["Branch must have at least one case."]);
    }

    #[test]
    fn a_workflow_can_say_how_many_subagents_its_steps_run_at_once() {
        let raw = "id: wf\nname: Wf\nmax_concurrent_subagents: 2\nsteps: []\n";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(workflow.max_concurrent_subagents, Some(2));
        let yaml = workflow.to_yaml().unwrap();
        assert!(yaml.contains("max_concurrent_subagents: 2"), "{yaml}");
        let reparsed =
            WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert_eq!(reparsed, workflow);

        // Left out, it's left to the project and Preferences, and not written back.
        let unset = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        assert_eq!(unset.max_concurrent_subagents, None);
        assert!(
            !unset
                .to_yaml()
                .unwrap()
                .contains("max_concurrent_subagents")
        );
    }

    #[test]
    fn a_workflow_whose_commands_take_untrusted_text_is_not_saved() {
        let temp = TempDir::new().unwrap();
        let workflow = WorkflowDef {
            id: "leaky".to_owned(),
            name: "Leaky".to_owned(),
            description: String::new(),
            draft: false,
            inputs: BTreeMap::new(),
            nodes: vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "run".to_owned(),
                name: "Run".to_owned(),
                command: "echo {{ steps.plan.output }}".to_owned(),
                env: BTreeMap::new(),
                on_failure: None,
                writes: None,
            })],
            max_concurrent_subagents: None,
            origin: DefinitionOrigin::BuiltIn,
            has_triggers: false,
            max_parallel_steps: None,
        };

        let saved = BrukCatalog::save_project_workflow(temp.path(), &workflow);

        assert!(
            matches!(saved, Err(CatalogError::ShellStep(_))),
            "{saved:?}"
        );
        assert!(
            !temp
                .path()
                .join(BRUK_CONFIG_DIR)
                .join(BRUK_WORKFLOWS_SUBDIR)
                .join("leaky.yaml")
                .exists()
        );
    }

    #[test]
    fn validate_reports_untrusted_text_passed_to_a_composite_command() {
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("relay.yaml"),
            "id: relay\nname: Relay\nsteps:\n  - kind: composite\n    id: fix\n    name: Fix\n    uses: fix-until-tests-pass\n    with:\n      plan: Fix it\n      test_command: \"{{ inputs.prompt }}\"\n",
        )
        .unwrap();

        // Each file is fine on its own, so it loads; together they aren't.
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(catalog.resolve_workflow("relay").is_some());
        let diagnostics = catalog.validate();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error
                    && d.subject == "project/relay"
                    && d.message.contains("'fix → run_tests'")
                    && d.message.contains("'{{ inputs.prompt }}'")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn workflows_and_composites_whose_step_ids_are_not_identifiers_do_not_load() {
        let workflow = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: a/../../x\n    name: Run\n    command: \"true\"\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(
            matches!(&workflow, Err(CatalogError::InvalidStepId(id)) if id == "a/../../x"),
            "{workflow:?}"
        );
        let in_loop = CompositeDef::parse_yaml(
            "comp",
            "id: comp\nname: Comp\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    steps:\n      - kind: shell_command\n        id: /../worktree\n        name: Run\n        command: \"true\"\n",
            DefinitionOrigin::BuiltIn,
            "comp.yaml",
        );
        assert!(
            matches!(&in_loop, Err(CatalogError::InvalidStepId(id)) if id == "/../worktree"),
            "{in_loop:?}"
        );
        let in_handler = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    steps:\n      - kind: shell_command\n        id: run\n        name: Run\n        command: \"true\"\n    on_failure:\n      steps:\n        - kind: comment_on_issue\n          id: Report.Failure\n          name: Report\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(
            matches!(&in_handler, Err(CatalogError::InvalidStepId(id)) if id == "Report.Failure"),
            "{in_handler:?}"
        );

        // A project file like that is reported, and the rest of the catalog loads.
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("escape.yaml"),
            "id: escape\nname: Escape\nsteps:\n  - kind: shell_command\n    id: ../../worktree\n    name: Run\n    command: \"true\"\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(catalog.resolve_workflow("escape").is_none());
        assert!(catalog.resolve_workflow("fix-issue").is_some());
        assert!(
            catalog
                .load_diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error
                    && d.subject.ends_with("escape.yaml")
                    && d.message.contains("invalid step id '../../worktree'")),
            "{:?}",
            catalog.load_diagnostics
        );
    }

    #[test]
    fn a_workflow_whose_step_ids_are_not_identifiers_is_not_saved() {
        let temp = TempDir::new().unwrap();
        let workflow = WorkflowDef {
            id: "escape".to_owned(),
            name: "Escape".to_owned(),
            description: String::new(),
            draft: false,
            inputs: BTreeMap::new(),
            nodes: vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "a/../../x".to_owned(),
                name: "Run".to_owned(),
                command: "true".to_owned(),
                env: BTreeMap::new(),
                writes: None,
                on_failure: None,
            })],
            max_concurrent_subagents: None,
            origin: DefinitionOrigin::BuiltIn,
            has_triggers: false,
            max_parallel_steps: None,
        };

        let saved = BrukCatalog::save_project_workflow(temp.path(), &workflow);

        assert!(
            matches!(&saved, Err(CatalogError::InvalidStepId(id)) if id == "a/../../x"),
            "{saved:?}"
        );
        assert!(
            !temp
                .path()
                .join(BRUK_CONFIG_DIR)
                .join(BRUK_WORKFLOWS_SUBDIR)
                .join("escape.yaml")
                .exists()
        );
    }

    #[test]
    fn invalid_step_ids_lists_every_bad_id_in_loops_and_handlers() {
        let raw = "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: ok_1\n    name: Ok\n    command: \"true\"\n  - kind: loop\n    id: Loop\n    name: Loop\n    steps:\n      - kind: shell_command\n        id: ok-2\n        name: Ok\n        command: \"true\"\n      - kind: shell_command\n        id: \"two words\"\n        name: Bad\n        command: \"true\"\n    on_failure:\n      steps:\n        - kind: comment_on_issue\n          id: \"\"\n          name: Report\n";
        // Read without parse_yaml, which would refuse it.
        let workflow: WorkflowDef = serde_saphyr::from_str(raw).unwrap();

        assert_eq!(invalid_step_ids(&workflow.nodes), ["Loop", "two words", ""]);
    }

    #[test]
    fn workflows_and_composites_with_keys_bruk_does_not_read_do_not_load() {
        // A misspelt key would do nothing, wherever it is in the file, so the file is refused.
        let workflows = [
            (
                "node",
                "id: wf\nname: Wf\nnode:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n",
            ),
            (
                "requried",
                "id: wf\nname: Wf\ninputs:\n  target:\n    type: string\n    requried: true\n",
            ),
            (
                "promt",
                "id: wf\nname: Wf\nsteps:\n  - kind: agent_task\n    id: plan\n    name: Plan\n    promt: Plan the fix\n",
            ),
            (
                "max_attempt",
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    max_attempt: 3\n",
            ),
            (
                "timeout",
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    steps:\n      - kind: shell_command\n        id: run\n        name: Run\n        command: \"true\"\n        timeout: 30\n",
            ),
            (
                "message",
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    on_failure:\n      steps:\n        - kind: comment_on_issue\n          id: report\n          name: Report\n          message: Gave up\n",
            ),
            (
                "when",
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    exit_conditions:\n      - step: run\n        field: exit_code\n        operator: equals\n        expected: \"0\"\n        when: always\n",
            ),
        ];
        for (key, raw) in workflows {
            let workflow = WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml");
            assert!(
                matches!(
                    &workflow,
                    Err(CatalogError::YamlParse { message, .. })
                        if message.contains(&format!("unknown field `{key}`"))
                ),
                "{key}: {workflow:?}"
            );
        }
        let composites = [
            ("output", "id: comp\nname: Comp\noutput:\n  result: done\n"),
            (
                "titel",
                "id: comp\nname: Comp\nsteps:\n  - kind: open_pull_request\n    id: pr\n    name: Open PR\n    titel: Fix\n",
            ),
        ];
        for (key, raw) in composites {
            let composite =
                CompositeDef::parse_yaml("comp", raw, DefinitionOrigin::BuiltIn, "comp.yaml");
            assert!(
                matches!(
                    &composite,
                    Err(CatalogError::YamlParse { message, .. })
                        if message.contains(&format!("unknown field `{key}`"))
                ),
                "{key}: {composite:?}"
            );
        }

        // `mcp_sources` is from before the project's file became the only MCP source; it still
        // loads, and does nothing.
        let composite = CompositeDef::parse_yaml(
            "comp",
            "id: comp\nname: Comp\nmcp_sources: project\nsteps: []\n",
            DefinitionOrigin::BuiltIn,
            "comp.yaml",
        )
        .unwrap();
        assert!(!composite.to_yaml().unwrap().contains("mcp_sources"));

        // A project file like that is reported, and the rest of the catalog loads.
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("typo.yaml"),
            "id: typo\nname: Typo\nsteps:\n  - kind: agent_task\n    id: plan\n    name: Plan\n    agnet: planner\n    prompt: Plan the fix\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(catalog.resolve_workflow("typo").is_none());
        assert!(catalog.resolve_workflow("fix-issue").is_some());
        assert!(
            catalog
                .load_diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error
                    && d.subject.ends_with("typo.yaml")
                    && d.message.contains("unknown field `agnet`")),
            "{:?}",
            catalog.load_diagnostics
        );
    }

    /// Steps are under `steps:`, any step or block may have `on_failure: { steps, then }`, and a
    /// `fail` step fails with its message (BRUK-170). A bare list under `on_failure:` is refused
    /// with the form it takes, as are the keys and the kind the new format replaced.
    #[test]
    fn on_failure_is_its_steps_and_then_and_a_fail_step_has_a_message() {
        let raw = "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: build\n    name: Build\n    command: make\n    on_failure:\n      steps:\n        - kind: fail\n          id: stop\n          name: Stop\n          message: \"Build broke: {{ steps.build.stderr }}\"\n      then: continue\n  - kind: loop\n    id: fix\n    name: Fix\n    steps:\n      - kind: fail\n        id: again\n        name: Again\n    on_failure: { steps: [] }\n";
        let workflow =
            WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        let build = workflow.nodes[0].on_failure().unwrap();
        assert_eq!(build.then, Some(HandlerThen::Continue));
        assert_eq!(
            build.steps,
            [WorkflowNodeDef::Fail(FailStepDef {
                id: "stop".to_owned(),
                name: "Stop".to_owned(),
                message: "Build broke: {{ steps.build.stderr }}".to_owned(),
                on_failure: None,
            })]
        );
        // Without `then:`, the failure goes on outwards.
        let fix = workflow.nodes[1].on_failure().unwrap();
        assert_eq!((fix.then, fix.then()), (None, HandlerThen::Fail));
        let WorkflowNodeDef::Loop(lp) = &workflow.nodes[1] else {
            panic!("a loop");
        };
        assert!(matches!(&lp.steps[0], WorkflowNodeDef::Fail(step) if step.message.is_empty()));

        // It saves as it was written, and reads back the same.
        let saved = workflow.to_yaml().unwrap();
        assert!(
            saved.contains("steps:") && !saved.contains("nodes:"),
            "{saved}"
        );
        assert!(
            saved.contains("then: continue") && !saved.contains("then: fail"),
            "{saved}"
        );
        assert_eq!(
            WorkflowDef::parse_yaml("wf", &saved, DefinitionOrigin::BuiltIn, "wf.yaml")
                .unwrap()
                .nodes,
            workflow.nodes
        );

        let refused = [
            (
                "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n    on_failure:\n      - kind: comment_on_issue\n        id: report\n        name: Report\n",
                ON_FAILURE_FORM,
            ),
            (
                "id: wf\nname: Wf\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n    on_failure: { steps: [], then: retry }\n",
                "unknown variant `retry`",
            ),
            (
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    on_exhausted: go_to_fallback_step\n",
                "unknown field `on_exhausted`",
            ),
            (
                "id: wf\nname: Wf\nsteps:\n  - kind: loop\n    id: again\n    name: Again\n    fallback:\n      kind: comment_on_issue\n      id: report\n      name: Report\n",
                "unknown field `fallback`",
            ),
            (
                "id: wf\nname: Wf\nsteps:\n  - kind: condition\n    id: check\n    name: Check\n    expression: \"true\"\n",
                "condition",
            ),
            (
                "id: wf\nname: Wf\nnodes:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n",
                "unknown field `nodes`",
            ),
        ];
        for (raw, wants) in refused {
            let workflow = WorkflowDef::parse_yaml("wf", raw, DefinitionOrigin::BuiltIn, "wf.yaml");
            assert!(
                matches!(
                    &workflow,
                    Err(CatalogError::YamlParse { message, .. }) if message.contains(wants)
                ),
                "{wants}: {workflow:?}"
            );
        }
        let composite = CompositeDef::parse_yaml(
            "comp",
            "id: comp\nname: Comp\nsteps:\n  - kind: agent_task\n    id: plan\n    name: Plan\n    on_failure:\n      - kind: fail\n        id: stop\n        name: Stop\n",
            DefinitionOrigin::BuiltIn,
            "comp.yaml",
        );
        assert!(
            matches!(
                &composite,
                Err(CatalogError::YamlParse { message, .. }) if message.contains(ON_FAILURE_FORM)
            ),
            "{composite:?}"
        );
    }

    #[test]
    fn agent_frontmatter_keys_bruk_does_not_read_are_reported_and_the_agent_still_loads() {
        // Other tools read agent files too, so a key Bruk doesn't know is a warning, not a refusal.
        let temp = TempDir::new().unwrap();
        let agents = temp.path().join(BRUK_CONFIG_DIR).join(BRUK_AGENTS_SUBDIR);
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("auditor.md"),
            "---\nid: auditor\nmodle: opus\ncolor: red\nmcp_sources: project\ntools:\n  alow:\n    - Bash\n  deny:\n    - Write\n---\nAudit.\n",
        )
        .unwrap();
        fs::write(
            agents.join("tidy.md"),
            "---\nid: tidy\nmodel: sonnet\n---\nTidy.\n",
        )
        .unwrap();

        let catalog = BrukCatalog::load_for_project(temp.path());

        let auditor = catalog.resolve_agent("auditor").unwrap();
        assert_eq!(auditor.model, None);
        assert!(auditor.tools.allow.is_empty());
        assert_eq!(auditor.tools.deny, ["Write"]);
        assert_eq!(auditor.instructions, "Audit.");
        assert_eq!(
            catalog.resolve_agent("tidy").unwrap().model.as_deref(),
            Some("sonnet")
        );
        // `mcp_sources` is from before the project's file became the only MCP source, so it
        // isn't reported.
        let [warning] = catalog.load_diagnostics.as_slice() else {
            panic!("expected one warning, got {:?}", catalog.load_diagnostics);
        };
        assert_eq!(warning.severity, DiagnosticSeverity::Warning);
        assert!(warning.subject.ends_with("auditor.md"), "{warning:?}");
        assert!(
            warning
                .message
                .contains("'color', 'modle', 'tools.alow' in this agent's frontmatter"),
            "{warning:?}"
        );

        // Saving writes only the keys Bruk reads.
        let markdown = catalog.raw_agent("auditor").unwrap().to_markdown().unwrap();
        let (saved, unknown_keys) = AgentDef::parse_markdown_and_unknown_keys(
            "auditor",
            &markdown,
            DefinitionOrigin::BuiltIn,
            "auditor.md",
        )
        .unwrap();
        assert_eq!(unknown_keys, Vec::<String>::new(), "{markdown}");
        assert_eq!(saved.tools.deny, ["Write"]);
    }

    fn project_with_agents(temp: &TempDir, agents: &[(&str, &str)]) -> BrukCatalog {
        let dir = temp.path().join(BRUK_CONFIG_DIR).join(BRUK_AGENTS_SUBDIR);
        fs::create_dir_all(&dir).unwrap();
        for (id, raw) in agents {
            fs::write(dir.join(format!("{id}.md")), raw).unwrap();
        }
        BrukCatalog::load_for_project(temp.path())
    }

    fn offered(value: &str, name: &str) -> ClaudeModelOption {
        ClaudeModelOption {
            value: value.to_owned(),
            resolved_model: value.to_owned(),
            display_name: name.to_owned(),
            description: String::new(),
        }
    }

    /// The severity and message of each of `subject`'s diagnostics.
    fn diagnostics_of(
        diagnostics: &[CatalogDiagnostic],
        subject: &str,
    ) -> Vec<(DiagnosticSeverity, String)> {
        diagnostics
            .iter()
            .filter(|d| d.subject == subject)
            .map(|d| (d.severity, d.message.clone()))
            .collect()
    }

    #[test]
    fn subagents_that_cant_run_are_refused_and_those_that_run_otherwise_are_warned_about() {
        let temp = TempDir::new().unwrap();
        let catalog = project_with_agents(
            &temp,
            &[
                (
                    "lead",
                    "---\nname: Lead\nprovider: codex\nsubagents: [reviewer, scout, echo, ghost, broken]\n---\nLead.\n",
                ),
                (
                    "reviewer",
                    "---\nname: Reviewer\nmodel: opus\nsubagents: [scout]\n---\nReview.\n",
                ),
                ("scout", "---\nname: Scout\nmodel: GPT-5.5\n---\nScout.\n"),
                ("echo", "---\nname: Echo\nmodel: inherit\n---\nEcho.\n"),
                (
                    "broken",
                    "---\nname: Broken\nextends: missing\n---\nBroken.\n",
                ),
            ],
        );
        let nested = (
            DiagnosticSeverity::Warning,
            "Subagent 'reviewer' declares subagents of its own (scout), which are ignored: a subagent can't hand work to subagents".to_owned(),
        );
        let unknown = (
            DiagnosticSeverity::Error,
            "References unknown subagent 'ghost'".to_owned(),
        );

        // Without the agents' models, they aren't checked.
        let lead = diagnostics_of(&catalog.validate(), "project/lead");
        let [first, second, third] = lead.as_slice() else {
            panic!("{lead:?}");
        };
        assert_eq!(first, &nested);
        assert_eq!(second, &unknown);
        assert_eq!(third.0, DiagnosticSeverity::Error);
        assert!(
            third.1.starts_with("Subagent 'broken' can't be used: "),
            "{}",
            third.1
        );
        // A subagent's own subagents are only a problem when it runs as one.
        assert_eq!(diagnostics_of(&catalog.validate(), "project/reviewer"), []);

        // Lead runs its subagents on Codex, which offers GPT-5.5 (by its name, in any case) but
        // not opus; `inherit` asks for Lead's own model.
        let codex = AgentProviderId::from_static("codex");
        let models =
            AgentModels::default().with_offered(codex.clone(), &[offered("codex-1", "gpt-5.5")]);
        // The catalog doesn't check them: a step checks its agent's subagents against the agent
        // it runs on.
        let resolved = catalog.resolve_agent("lead").unwrap();
        let problems = catalog.subagent_problems(&resolved, resolved.provider.as_ref(), &models);
        let opus = SubagentProblem::ModelNotOffered {
            subagent: "reviewer".to_owned(),
            model: "opus".to_owned(),
            provider: codex.clone(),
        };
        assert!(problems.contains(&opus), "{problems:?}");
        assert_eq!(
            opus.to_string(),
            "Codex doesn't offer the model 'opus' that subagent 'reviewer' asks for, so it runs on its parent's model"
        );
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(diagnostics_of(&catalog.validate(), "project/lead"), lead);

        // Until an agent has listed its models, a model is unknown, not missing.
        let unlisted = AgentModels::default().with_offered(codex, &[]);
        assert_eq!(
            catalog
                .subagent_problems(&resolved, resolved.provider.as_ref(), &unlisted)
                .len(),
            3
        );
    }

    #[test]
    fn a_subagents_unknown_skill_is_an_error_of_the_agent_that_declares_it() {
        let temp = TempDir::new().unwrap();
        let catalog = project_with_agents(
            &temp,
            &[
                ("lead", "---\nname: Lead\nsubagents: [helper]\n---\nLead.\n"),
                (
                    "helper",
                    "---\nname: Helper\nskills: [minimal-diffs, ghost]\n---\nHelp.\n",
                ),
            ],
        );
        let diagnostics = catalog.validate();
        assert_eq!(
            diagnostics_of(&diagnostics, "project/lead"),
            [(
                DiagnosticSeverity::Error,
                "Subagent 'helper' references unknown skill 'ghost'".to_owned()
            )]
        );
        // And of the subagent's own definition, as for any agent.
        assert_eq!(
            diagnostics_of(&diagnostics, "project/helper"),
            [(
                DiagnosticSeverity::Error,
                "References unknown skill 'ghost'".to_owned()
            )]
        );
    }

    #[test]
    fn subagents_of_an_agent_that_names_no_agent_have_their_models_checked_against_the_one_given() {
        let temp = TempDir::new().unwrap();
        let catalog = project_with_agents(
            &temp,
            &[
                (
                    "lead",
                    "---\nname: Lead\nsubagents: [reviewer]\n---\nLead.\n",
                ),
                (
                    "reviewer",
                    "---\nname: Reviewer\nmodel: opus\n---\nReview.\n",
                ),
            ],
        );
        let lead = catalog.resolve_agent("lead").unwrap();
        let claude = AgentProviderId::from_static("claude");
        let codex = AgentProviderId::from_static("codex");
        let models = AgentModels::default()
            .with_offered(claude.clone(), &[offered("opus", "Opus 5.5")])
            .with_offered(codex.clone(), &[offered("gpt-5.5", "GPT-5.5")]);

        // The catalog can't tell which agent a step or chat runs Lead on.
        assert_eq!(catalog.validate(), []);
        assert_eq!(catalog.subagent_problems(&lead, None, &models), []);
        assert_eq!(catalog.subagent_problems(&lead, Some(&claude), &models), []);
        assert_eq!(
            catalog.subagent_problems(&lead, Some(&codex), &models),
            [SubagentProblem::ModelNotOffered {
                subagent: "reviewer".to_owned(),
                model: "opus".to_owned(),
                provider: codex,
            }]
        );
    }

    #[test]
    fn an_agent_whose_deny_rules_cover_bruks_own_tools_is_warned_that_they_dont_apply_to_them() {
        let temp = TempDir::new().unwrap();
        let catalog = project_with_agents(
            &temp,
            &[
                (
                    "lead",
                    "---\nname: Lead\nsubagents: [helper]\ntools:\n  deny:\n    - Bash\n    - mcp__*\n    - mcp__bruk__wait_for_subagents\n    - mcp__linear\n---\nLead.\n",
                ),
                (
                    "solo",
                    "---\nname: Solo\ntools:\n  deny:\n    - mcp__bruk\n---\nSolo.\n",
                ),
                (
                    "careful",
                    "---\nname: Careful\nsubagents: [helper]\ntools:\n  deny:\n    - mcp__bruk\n---\nCareful.\n",
                ),
                ("helper", "---\nname: Helper\n---\nHelp.\n"),
            ],
        );
        assert_eq!(
            diagnostics_of(&catalog.validate(), "project/lead"),
            [(
                DiagnosticSeverity::Warning,
                "The agent's tool deny rules `mcp__*` and `mcp__bruk__wait_for_subagents` cover `bruk`, Bruk's own MCP server, whose tools start the agent's subagents and wait for them, so Bruk doesn't apply them to those tools".to_owned(),
            )]
        );
        assert_eq!(
            diagnostics_of(&catalog.validate(), "project/careful"),
            [(
                DiagnosticSeverity::Warning,
                "The agent's tool deny rule `mcp__bruk` covers `bruk`, Bruk's own MCP server, whose tools start the agent's subagents and wait for them, so Bruk doesn't apply it to those tools".to_owned(),
            )]
        );
        // An agent without subagents never gets Bruk's tools.
        assert_eq!(diagnostics_of(&catalog.validate(), "project/solo"), []);
        let lead = catalog.resolve_agent("lead").unwrap();
        assert_eq!(
            catalog.subagent_problems(&lead, None, &AgentModels::default()),
            [SubagentProblem::DeniesBrukTools {
                rules: vec![
                    "mcp__*".to_owned(),
                    "mcp__bruk__wait_for_subagents".to_owned()
                ],
            }]
        );
    }

    #[test]
    fn a_workflow_whose_subagents_at_once_is_not_a_whole_number_of_at_least_1_does_not_load() {
        for (value, shown) in [
            ("0", "0"),
            ("-1", "-1"),
            ("2.5", "2.5"),
            ("two", "'two'"),
            ("\"3\"", "'3'"),
            ("true", "true"),
            ("99999999999", "99999999999"),
        ] {
            let raw = format!("id: wf\nname: Wf\nmax_concurrent_subagents: {value}\nsteps: []\n");
            let message = WorkflowDef::parse_yaml("wf", &raw, DefinitionOrigin::BuiltIn, "wf.yaml")
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(&format!(
                    "max_concurrent_subagents must be a whole number of at least 1, not {shown}"
                )),
                "{value}: {message}"
            );
        }

        // A held run saved with a 0 before it was refused still reads.
        let held: WorkflowDef =
            serde_json::from_str(r#"{"id":"wf","name":"Wf","max_concurrent_subagents":0}"#)
                .unwrap();
        assert_eq!(held.max_concurrent_subagents, Some(0));

        // Left empty, it's left to the project and Preferences, as when it's left out.
        let empty = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\nmax_concurrent_subagents:\nsteps: []\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        assert_eq!(empty.max_concurrent_subagents, None);

        // The catalog reports the file, and leaves the workflow out.
        let temp = TempDir::new().unwrap();
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("wf.yaml"),
            "id: wf\nname: Wf\nmax_concurrent_subagents: 0\nsteps: []\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(catalog.resolve_workflow("wf").is_none());
        assert!(
            catalog
                .validate()
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error
                    && d.message
                        .contains("max_concurrent_subagents must be a whole number")),
            "{:?}",
            catalog.validate()
        );
    }

    #[test]
    fn a_workflow_with_no_room_for_subagents_is_not_saved() {
        let temp = TempDir::new().unwrap();
        let workflow = WorkflowDef {
            id: "none-at-once".to_owned(),
            name: "None at once".to_owned(),
            description: String::new(),
            draft: false,
            inputs: BTreeMap::new(),
            nodes: Vec::new(),
            max_concurrent_subagents: Some(0),
            origin: DefinitionOrigin::BuiltIn,
            has_triggers: false,
            max_parallel_steps: None,
        };

        let saved = BrukCatalog::save_project_workflow(temp.path(), &workflow);

        assert!(
            matches!(saved, Err(CatalogError::SubagentsAtOnce(_))),
            "{saved:?}"
        );
        assert!(!temp.path().join(BRUK_CONFIG_DIR).exists());
    }
    /// A project workflow file from `.agents/bruk/workflows/` in `temp`, loaded with Bruk's
    /// built-in definitions.
    fn catalog_with_workflow(temp: &TempDir, yaml: &str) -> BrukCatalog {
        let workflows = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_WORKFLOWS_SUBDIR);
        fs::create_dir_all(&workflows).unwrap();
        fs::write(workflows.join("wf.yaml"), yaml).unwrap();
        BrukCatalog::load_for_project(temp.path())
    }

    /// `triggers:` does nothing any more: a file that still has it loads, Validate warns that it
    /// does nothing, and the workflow saves without it.
    #[test]
    fn a_workflow_file_with_triggers_loads_with_a_warning_that_they_do_nothing() {
        let temp = TempDir::new().unwrap();
        let catalog = catalog_with_workflow(
            &temp,
            "id: wf\nname: Wf\ntriggers:\n  work_queue: false\n  ad_hoc: true\n  issue_labels:\n    - bug\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n",
        );
        let workflow = catalog
            .resolve_workflow("wf")
            .unwrap_or_else(|| panic!("loads: {:?}", catalog.load_diagnostics));
        assert!(workflow.has_triggers);

        let diagnostics = catalog.validate();
        let warnings: Vec<&CatalogDiagnostic> = diagnostics
            .iter()
            .filter(|d| d.subject == "project/wf")
            .collect();
        assert_eq!(warnings.len(), 1, "{diagnostics:?}");
        assert_eq!(warnings[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(warnings[0].message, TRIGGERS_DO_NOTHING);

        let saved = workflow.to_yaml().unwrap();
        assert!(!saved.contains("triggers"), "{saved}");
        let reread =
            WorkflowDef::parse_yaml("wf", &saved, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
        assert!(!reread.has_triggers);

        // Even a `triggers:` with keys Bruk never read loads.
        let other = TempDir::new().unwrap();
        let catalog = catalog_with_workflow(
            &other,
            "id: wf\nname: Wf\ntriggers:\n  issue_label: [bug]\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"true\"\n",
        );
        assert!(
            catalog
                .resolve_workflow("wf")
                .is_some_and(|wf| wf.has_triggers)
        );
    }

    /// A step that reads an input its workflow doesn't declare reads nothing, so Validate reports
    /// it. Declared inputs, `run.title`, an issue input's number, key, title and body, and an
    /// agent step's own inputs in its prompt are fine.
    #[test]
    fn validate_reports_references_to_inputs_the_workflow_does_not_declare() {
        let temp = TempDir::new().unwrap();
        let catalog = catalog_with_workflow(
            &temp,
            concat!(
                "id: wf\nname: Wf\n",
                "inputs:\n  bug:\n    type: issue\n    required: true\n  target:\n    default: main\n",
                "steps:\n",
                "  - kind: agent_task\n    id: plan\n    name: Plan\n    inputs:\n      focus: \"{{ inputs.target }}\"\n",
                "    prompt: \"{{ inputs.bug }} {{ inputs.bug.title }} {{ focus }} {{ inputs.run.title }} {{ inputs.prompt }}\"\n",
                "  - kind: comment_on_issue\n    id: note\n    name: Note\n",
                "    body: \"#{{ inputs.bug.number }} {{ inputs.bug.key }} {{ inputs.bug.labels }} {{ inputs.focus }} {{ steps.plan.output }}\"\n",
            ),
        );
        assert!(
            catalog.resolve_workflow("wf").is_some(),
            "{:?}",
            catalog.load_diagnostics
        );

        let errors: Vec<String> = catalog
            .validate()
            .into_iter()
            .filter(|d| d.subject == "project/wf" && d.severity == DiagnosticSeverity::Error)
            .map(|d| d.message)
            .collect();
        assert_eq!(
            errors,
            [
                "Step 'Plan' reads '{{ inputs.prompt }}', an input the workflow doesn't declare",
                "Step 'Note' reads '{{ inputs.bug.labels }}', an input the workflow doesn't declare",
                "Step 'Note' reads '{{ inputs.focus }}', an input the workflow doesn't declare",
            ]
        );
    }

    /// An input of type `issue` carries the issue's text, whatever it's named, so a shell step
    /// takes it only through `env:`.
    #[test]
    fn an_issue_input_is_untrusted_text_for_shell_steps_whatever_its_name() {
        let refused = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\ninputs:\n  bug:\n    type: issue\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: echo {{ inputs.bug.title }}\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(
            matches!(&refused, Err(err) if err.to_string().contains("'{{ inputs.bug.title }}'")),
            "{refused:?}"
        );

        let through_env = WorkflowDef::parse_yaml(
            "wf",
            "id: wf\nname: Wf\ninputs:\n  bug:\n    type: issue\n  bugs_dir:\n    default: bugs\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: echo \"$TITLE\" > {{ inputs.bugs_dir }}/latest\n    env:\n      TITLE: \"{{ inputs.bug.title }}\"\n",
            DefinitionOrigin::BuiltIn,
            "wf.yaml",
        );
        assert!(through_env.is_ok(), "{through_env:?}");
    }

    #[test]
    fn pull_request_fields_reach_shell_commands_only_through_env() {
        let parse = |step: &str| {
            WorkflowDef::parse_yaml(
                "wf",
                &format!(
                    "id: wf\nname: Wf\ninputs:\n  patch: {{type: pull_request}}\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    {step}\n"
                ),
                DefinitionOrigin::BuiltIn,
                "wf.yaml",
            )
        };
        for field in [
            "", ".number", ".key", ".title", ".body", ".url", ".branch", ".base",
        ] {
            let expr = format!("{{{{ inputs.patch{field} }}}}");
            let error = parse(&format!("command: echo '{expr}'")).unwrap_err();
            assert!(error.to_string().contains(&expr), "{error}");
            let safe = parse(&format!(
                "command: echo \"$DATA\"\n    env:\n      DATA: \"{expr}\""
            ))
            .unwrap();
            assert!(safe.undeclared_input_references().is_empty(), "{expr}");
        }
        let unknown = parse(
            "command: echo \"$DATA\"\n    env:\n      DATA: \"{{ inputs.patch.fetch_ref }}\"",
        )
        .unwrap();
        assert_eq!(unknown.undeclared_input_references().len(), 1);
    }

    #[test]
    fn intake_fills_only_the_first_input_matching_the_work_kind() {
        for (kind, other) in [
            (WorkKind::Issue, WorkKind::PullRequest),
            (WorkKind::PullRequest, WorkKind::Issue),
        ] {
            let yaml = format!(
                "id: wf\nname: Wf\ninputs:\n  target: {{type: {}, required: true}}\n  version: {{required: true, default: latest}}\nsteps: []",
                kind.as_str()
            );
            let mut workflow =
                WorkflowDef::parse_yaml("wf", &yaml, DefinitionOrigin::BuiltIn, "wf.yaml").unwrap();
            assert_eq!(workflow.work_input(kind), Some("target"));
            assert_eq!(workflow.intake_problem(kind), None);
            assert_eq!(workflow.work_input(other), None);
            assert_eq!(
                workflow.intake_problem(other),
                Some(format!("it has no input of type {}", other.as_str()))
            );
            let extra = workflow.inputs.get_mut("version").unwrap();
            extra.default = None;
            for ty in ["string", kind.as_str(), other.as_str()] {
                workflow.inputs.get_mut("version").unwrap().r#type = ty.into();
                assert_eq!(
                    workflow.intake_problem(kind).as_deref(),
                    Some("its input 'version' is required and has no default")
                );
            }
        }
    }

    /// Intake sends an issue only to a workflow with an input of type `issue` and no other
    /// required input without a default. The built-in Fix issue takes issues; Review a pull
    /// request, which needs what to review, doesn't.
    #[test]
    fn only_workflows_with_an_issue_input_and_nothing_else_required_take_issues() {
        let catalog = BrukCatalog::builtin_only();
        let fix = catalog.resolve_workflow("fix-issue").unwrap();
        assert_eq!(fix.issue_input(), Some("issue"));
        assert!(fix.inputs["issue"].needs_value());
        assert_eq!(fix.issue_problem(), None);

        let review = catalog.resolve_workflow("review-pr").unwrap();
        assert_eq!(review.issue_input(), None);
        assert_eq!(review.work_input(WorkKind::PullRequest), Some("pr"));
        assert!(review.inputs["pr"].needs_value());
        assert!(!review.inputs["focus"].needs_value());
        assert_eq!(review.intake_problem(WorkKind::PullRequest), None);
        assert_eq!(
            review.issue_problem().as_deref(),
            Some("it has no input of type issue")
        );
    }

    /// Validate warns about what reads a step's output and would get nothing (BRUK-147): a
    /// `{{ steps.<id>.<name> }}` naming a step the workflow doesn't run itself or an output that
    /// step doesn't give, and a loop's exit condition on a step that isn't one of the loop's. An
    /// agent step's `outputs`, which nothing fills, is warned about, and the file still loads.
    #[test]
    fn validate_warns_about_step_outputs_that_read_nothing() {
        let temp = TempDir::new().unwrap();
        let catalog = catalog_with_workflow(
            &temp,
            concat!(
                "id: wf\nname: Wf\nsteps:\n",
                "  - kind: agent_task\n    id: plan\n    name: Plan\n    prompt: Plan it.\n",
                "    outputs: [verdict]\n",
                "  - kind: loop\n    id: retry\n    name: Retry\n    exit_conditions:\n",
                "      - step: run\n        field: exit_code\n        operator: equals\n        expected: \"0\"\n",
                "      - step: plan\n        field: stdout\n        operator: contains\n        expected: done\n",
                "    steps:\n",
                "      - kind: shell_command\n        id: run\n        name: Run\n        command: \"true\"\n",
                "        env:\n          PLAN: \"{{ steps.plan.output }}\"\n",
                "  - kind: composite\n    id: fix\n    name: Fix\n    uses: fix-until-tests-pass\n",
                "    with:\n      plan: \"{{ steps.plan.output }} {{ steps.run.stderr }}\"\n",
                "  - kind: set_issue_status\n    id: label\n    name: Label\n    add_labels: [done]\n",
                "  - kind: module_step\n    id: post\n    name: Post\n    uses: acme.chat/post\n",
                "  - kind: comment_on_issue\n    id: note\n    name: Note\n",
                "    body: \"{{ steps.plan.verdict }} {{ steps.plna.output }} {{ steps.plan.ouput }}",
                " {{ steps.run.exit_code }} {{ steps.fix.test_output }} {{ steps.fix.output }}",
                " {{ steps.fix.stdout }} {{ steps.label.output }} {{ steps.retry.output }}",
                " {{ steps.post.message_id }} {{ steps.plan.verdict }}\"\n",
            ),
        );
        let workflow = catalog
            .resolve_workflow("wf")
            .unwrap_or_else(|| panic!("loads: {:?}", catalog.load_diagnostics));
        let WorkflowNodeDef::AgentTask(plan) = &workflow.nodes[0] else {
            panic!("expected an agent step");
        };
        assert_eq!(plan.outputs, ["verdict"]);

        let diagnostics = catalog.validate();
        let of_wf: Vec<&CatalogDiagnostic> = diagnostics
            .iter()
            .filter(|d| d.subject.starts_with("project/wf"))
            .collect();
        assert!(
            of_wf
                .iter()
                .all(|d| d.severity == DiagnosticSeverity::Warning && d.subject == "project/wf"),
            "{of_wf:?}"
        );
        let four = "it gives output, stdout, stderr and exit_code";
        assert_eq!(
            of_wf.iter().map(|d| d.message.clone()).collect::<Vec<_>>(),
            [
                "Step 'Plan' has `outputs`, which agent steps don't use: read its reply as '{{ steps.plan.output }}'".to_owned(),
                "Loop 'Retry' has a condition on 'plan', which isn't one of its steps, so it reads nothing".to_owned(),
                format!("Step 'Note' reads '{{{{ steps.plan.verdict }}}}', which step 'Plan' doesn't give: {four}"),
                "Step 'Note' reads '{{ steps.plna.output }}', but no step has the id 'plna'".to_owned(),
                format!("Step 'Note' reads '{{{{ steps.plan.ouput }}}}', which step 'Plan' doesn't give: {four}"),
                "Step 'Note' reads '{{ steps.fix.stdout }}', which step 'Fix' doesn't give: it gives output and test_output".to_owned(),
                "Step 'Note' reads '{{ steps.label.output }}', which step 'Label' doesn't give: it gives none".to_owned(),
                "Step 'Note' reads '{{ steps.retry.output }}', which step 'Retry' doesn't give: it gives none".to_owned(),
            ]
        );

        // A module step's type declares its outputs, which only its module knows.
        let declared =
            BTreeMap::from([("acme.chat/post".to_owned(), vec!["message_id".to_owned()])]);
        let graph = WorkflowGraph::compile(workflow, &catalog);
        assert_eq!(graph.module_step_output_problems(&declared), []);
        let other = BTreeMap::from([("acme.chat/post".to_owned(), vec!["id".to_owned()])]);
        assert_eq!(
            graph
                .module_step_output_problems(&other)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "step 'Note' reads '{{ steps.post.message_id }}', which step 'Post' doesn't give: it gives output, stdout, stderr, exit_code and id"
            ]
        );
    }

    /// Validate reports what a workflow's graph, and each composite's, finds wrong with its shape
    /// (BRUK-167): composites that use themselves and two steps with one id are errors, about the
    /// step of its own they're at, and a step output read before its step always runs a warning.
    #[test]
    fn validate_reports_what_each_workflows_and_composites_graph_finds() {
        let temp = TempDir::new().unwrap();
        let composites = temp
            .path()
            .join(BRUK_CONFIG_DIR)
            .join(BRUK_COMPOSITES_SUBDIR);
        fs::create_dir_all(&composites).unwrap();
        fs::write(
            composites.join("ping.yaml"),
            "id: ping\nname: Ping\nsteps:\n  - { kind: composite, id: back, name: Back, uses: ping }\n",
        )
        .unwrap();
        let catalog = catalog_with_workflow(
            &temp,
            concat!(
                "id: wf\nname: Wf\nsteps:\n",
                "  - { kind: comment_on_issue, id: early, name: Early, body: \"{{ steps.run.stdout }}\" }\n",
                "  - { kind: shell_command, id: run, name: Run, command: \"true\" }\n",
                "  - { kind: shell_command, id: run, name: Run again, command: \"true\" }\n",
                "  - { kind: composite, id: loop_back, name: Loop back, uses: ping }\n",
            ),
        );
        let diagnostics = catalog.validate();
        let cycle = "Its composites use themselves (project/ping → project/ping)".to_owned();
        assert_eq!(
            diagnostics_of(&diagnostics, "project/wf::run"),
            [(
                DiagnosticSeverity::Error,
                "More than one step has the id 'run': each step needs one of its own".to_owned()
            )]
        );
        assert_eq!(
            diagnostics_of(&diagnostics, "project/wf::loop_back"),
            [(DiagnosticSeverity::Error, cycle.clone())]
        );
        assert_eq!(
            diagnostics_of(&diagnostics, "project/wf"),
            [(
                DiagnosticSeverity::Warning,
                "Step 'Early' reads '{{ steps.run.stdout }}' where it may be missing: step 'Run' doesn't always run before it".to_owned()
            )]
        );
        assert_eq!(
            diagnostics_of(&diagnostics, "project/ping::back"),
            [(DiagnosticSeverity::Error, cycle)]
        );
    }

    /// A composite's steps and outputs are checked against its own steps: a `{{ steps.<id>.<name> }}`
    /// naming another step may read one of the workflow that runs it. A workflow that runs the
    /// composite reports what's wrong in it too, and reads the composite's outputs.
    #[test]
    fn validate_warns_about_a_composites_step_outputs_that_read_nothing() {
        let temp = TempDir::new().unwrap();
        let bruk = temp.path().join(BRUK_CONFIG_DIR);
        let write = |dir: &str, file: &str, raw: &str| {
            fs::create_dir_all(bruk.join(dir)).unwrap();
            fs::write(bruk.join(dir).join(file), raw).unwrap();
        };
        write(
            BRUK_COMPOSITES_SUBDIR,
            "checks.yaml",
            concat!(
                "id: checks\nname: Checks\n",
                "outputs:\n  report: \"{{ steps.lint.stdot }}\"\n  plan: \"{{ steps.plan.output }}\"\n",
                "steps:\n",
                "  - kind: shell_command\n    id: lint\n    name: Lint\n    command: \"true\"\n",
                "  - kind: agent_task\n    id: review\n    name: Review\n    outputs: [verdict]\n",
                "    prompt: \"{{ steps.lint.output }} {{ steps.lint.verdict }} {{ steps.plan.anything }}\"\n",
            ),
        );
        write(
            BRUK_WORKFLOWS_SUBDIR,
            "wf.yaml",
            concat!(
                "id: wf\nname: Wf\nsteps:\n",
                "  - kind: shell_command\n    id: plan\n    name: Plan\n    command: \"true\"\n",
                "  - kind: composite\n    id: check\n    name: Check\n    uses: checks\n",
                "  - kind: comment_on_issue\n    id: note\n    name: Note\n",
                "    body: \"{{ steps.check.report }} {{ steps.check.reprot }}\"\n",
            ),
        );
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert!(
            catalog.load_diagnostics.is_empty(),
            "{:?}",
            catalog.load_diagnostics
        );

        let diagnostics = catalog.validate();
        let messages = |subject: &str| -> Vec<String> {
            diagnostics
                .iter()
                .filter(|d| d.subject == subject)
                .inspect(|d| assert_eq!(d.severity, DiagnosticSeverity::Warning, "{d:?}"))
                .map(|d| d.message.clone())
                .collect()
        };
        let lint = "which step 'Lint' doesn't give: it gives output, stdout, stderr and exit_code";
        let inside = [
            "step 'Review' has `outputs`, which agent steps don't use: read its reply as '{{ steps.review.output }}'".to_owned(),
            format!("step 'Review' reads '{{{{ steps.lint.verdict }}}}', {lint}"),
            format!("output 'report' reads '{{{{ steps.lint.stdot }}}}', {lint}"),
        ];
        assert_eq!(
            messages("project/checks"),
            inside.iter().map(|m| capitalized(m)).collect::<Vec<_>>()
        );
        assert_eq!(
            messages("project/wf::check"),
            inside
                .iter()
                .map(|m| format!("Composite 'project/checks': {m}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            messages("project/wf"),
            [
                "Step 'Note' reads '{{ steps.check.reprot }}', which step 'Check' doesn't give: it gives output, plan and report"
            ]
        );
    }
}
