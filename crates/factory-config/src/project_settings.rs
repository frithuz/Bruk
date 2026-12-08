//! Per-project settings domain model and placeholder fixtures.

use std::{collections::BTreeSet, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_github::github::{DetectedGitRemote, current_unix_seconds, format_synced_relative};
use factory_module_api::issues::{IssueFilterClause, IssueFilterQualifier, effective_clauses};
use factory_types::{AgentProviderId, SecretId, default_provider, is_retired_provider};

use crate::{
    bruk_home::validate_branch_name, mcp::McpServerDef, sandbox_policy::SandboxNetworkPolicy,
};

/// The step timeout of a project that hasn't set its own, in minutes (BRUK-116).
pub const DEFAULT_STEP_TIMEOUT_MINUTES: u32 = 30;
/// The shortest step timeout Project Settings offers, in minutes.
pub const MIN_STEP_TIMEOUT_MINUTES: u32 = 5;
/// The longest step timeout Project Settings offers, in minutes.
pub const MAX_STEP_TIMEOUT_MINUTES: u32 = 120;
/// How many of a project's runs failing one after another turn its Start matching work
/// automatically off (BRUK-153). Fixed, not a setting.
pub const FAILED_RUNS_BEFORE_AUTO_START_OFF: usize = 2;
/// How often Bruk checks a project's issue source for new issues by itself unless the project
/// says otherwise, in minutes (BRUK-141).
pub const DEFAULT_ISSUE_CHECK_MINUTES: u32 = 5;
/// The most often Project Settings lets a project check for new issues, in minutes.
pub const MIN_ISSUE_CHECK_MINUTES: u32 = 1;
/// The least often Project Settings lets a project check for new issues, in minutes.
pub const MAX_ISSUE_CHECK_MINUTES: u32 = 60;

/// Left-rail navigation sections inside the Project Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSettingsTab {
    General,
    #[default]
    IssuesAndIntake,
    Providers,
    Workflows,
    Environment,
    McpServers,
    AgentsAndLimits,
}

impl ProjectSettingsTab {
    pub const ALL: &'static [Self] = &[
        Self::General,
        Self::IssuesAndIntake,
        Self::Providers,
        Self::Workflows,
        Self::Environment,
        Self::McpServers,
        Self::AgentsAndLimits,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::IssuesAndIntake => "Issues & intake",
            Self::Providers => "Providers",
            Self::Workflows => "Workflows",
            Self::Environment => "Environment",
            Self::McpServers => "MCP servers",
            Self::AgentsAndLimits => "Agents & limits",
        }
    }
}

pub use factory_types::{IssueSourceAuthMode, IssueSourceKind, ProjectSandboxMode};

/// One ordered rule row in the Intake rules table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIntakeRule {
    pub id: u64,
    /// Legacy/simple single-label shorthand (`Some(label)` matches `"has label <label>"`).
    pub label: Option<String>,
    /// Filter clauses (AND-combined), with qualifiers of the project's issue source. When empty
    /// and `label` is `None`, this row acts as the catch-all fallback rule.
    #[serde(default)]
    pub clauses: Vec<IssueFilterClause>,
    pub workflow_name: String,
}

impl ProjectIntakeRule {
    /// Returns the effective filter clauses evaluated by this rule.
    pub fn effective_clauses(&self) -> Vec<IssueFilterClause> {
        if !self.clauses.is_empty() {
            self.clauses.clone()
        } else if let Some(label) = &self.label {
            vec![IssueFilterClause::label(label)]
        } else {
            Vec::new()
        }
    }

    /// How the rule's conditions read, `qualifiers` being the issue source's.
    pub fn condition_text(&self, qualifiers: &[IssueFilterQualifier]) -> String {
        let clauses = self.effective_clauses();
        if clauses.is_empty() {
            "matches anything else".to_owned()
        } else {
            clauses
                .iter()
                .map(|clause| clause.summary_in(qualifiers))
                .collect::<Vec<_>>()
                .join(" and ")
        }
    }

    pub fn is_fallback(&self) -> bool {
        self.clauses.is_empty() && self.label.is_none()
    }
}

/// One environment variable injected into workflow steps for a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEnvVar {
    pub id: u64,
    pub key: String,
    pub value: String,
    pub is_secret: bool,
}

impl ProjectEnvVar {
    /// Returns the raw value for plain variables or a masked placeholder for secrets.
    pub fn display_value(&self) -> String {
        if !self.is_secret {
            return self.value.clone();
        }
        let chars: Vec<char> = self.value.chars().collect();
        if chars.len() <= 4 {
            "••••••••".to_owned()
        } else {
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("••••••••••••{tail}")
        }
    }
}

/// One workflow definition entry listed in `Project Settings › Workflows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorkflowSetting {
    pub name: String,
    pub file_path: String,
    pub summary: String,
    /// Its switch: a workflow switched off starts no run, by Run… or through intake. A draft's
    /// starts off.
    pub enabled: bool,
}

/// One of a project's runs that failed while the project started matching work automatically, as
/// the count of failed runs in a row keeps it (BRUK-153).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRun {
    pub run_number: u32,
    pub workflow_name: String,
    /// Why it failed, as the run said.
    pub error: String,
}

/// Validation errors returned when editing Project Settings.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProjectSettingsError {
    #[error("personal access token cannot be empty")]
    EmptyToken,
    #[error("issue label cannot be empty")]
    EmptyRuleLabel,
    #[error("filter value cannot be empty")]
    EmptyFilterValue,
    #[error("a filter for '{0}' already exists")]
    DuplicateFilterClause(String),
    #[error("intake rule needs at least one filter condition")]
    EmptyRuleConditions,
    #[error("workflow name cannot be empty")]
    EmptyWorkflowName,
    #[error("a rule for label '{0}' already exists")]
    DuplicateRuleLabel(String),
    #[error("a rule matching '{0}' already exists")]
    DuplicateRuleCondition(String),
    #[error("runs at once must be a whole number between 1 and 16")]
    InvalidConcurrency,
    #[error("branch prefix '{0}' doesn't make a valid git branch name, as in '{0}chat-sample'")]
    InvalidBranchPrefix(String),
    #[error("variable name cannot be empty")]
    EmptyEnvKey,
    #[error("environment variable '{0}' already exists")]
    DuplicateEnvKey(String),
}

/// Complete settings state for a single project (initialized with realistic placeholder data).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSettings {
    pub project_name: String,
    pub root_path: String,
    pub default_branch: String,
    pub git_remote: String,
    pub branch_prefix: String,
    pub use_isolated_worktrees: bool,
    pub open_prs_as_draft: bool,
    pub auto_cleanup_worktrees: bool,
    pub archived: bool,

    // Issues & intake
    pub issue_source: IssueSourceKind,
    pub github_repo: String,
    pub github_auth_mode: IssueSourceAuthMode,
    /// Legacy preview field kept for backward-compat deserialization; replaced by `github_pat_id`.
    #[serde(default)]
    pub github_token_last4: Option<String>,
    /// The app's GitHub token credential (`Internal { purpose: Credential { credential: GitHubToken } }`)
    /// this project signs in with.
    #[serde(default)]
    pub github_pat_id: Option<SecretId>,
    pub source_connected: bool,
    pub open_issues_count: u32,
    pub last_synced_label: String,
    #[serde(default)]
    pub last_synced_at: Option<i64>,
    #[serde(default)]
    pub source_error: Option<String>,
    /// Filter clauses (AND-combined) an issue has to pass to become work, with qualifiers of the
    /// project's issue source, which applies them when it lists issues.
    #[serde(default)]
    pub intake_filters: Vec<IssueFilterClause>,
    pub intake_rules: Vec<ProjectIntakeRule>,
    /// Whether only issues opened by the repository's owner, members and collaborators are
    /// queued. On unless turned off, settings saved before it existed included.
    #[serde(default = "trusted_authors_only_by_default")]
    pub trusted_authors_only: bool,
    pub max_concurrent_runs: u32,
    /// How many subagents an agent step or a chat turn runs at once in this project, unless a
    /// step's workflow says otherwise; `None` follows Preferences (see [`crate::subagents`]).
    #[serde(default)]
    pub max_concurrent_subagents: Option<u32>,
    /// How many steps of a run run at once in its parallel blocks' lanes in this project, unless
    /// its workflow says otherwise; `None` follows Preferences (see [`crate::parallel_steps`],
    /// BRUK-175).
    #[serde(default)]
    pub max_parallel_steps: Option<u32>,
    pub auto_start_matching_work: bool,
    /// How often Bruk checks the issue source for new issues by itself, in minutes: "Check for
    /// new issues every N minutes". Settings saved before it existed check every
    /// [`DEFAULT_ISSUE_CHECK_MINUTES`].
    #[serde(default = "default_issue_check_minutes")]
    pub issue_check_minutes: u32,
    /// The project's runs that have failed in a row, the latest last, counted only while it starts
    /// matching work automatically (BRUK-153). A run that succeeds clears them, and so
    /// does turning automatic starting back on. The [`FAILED_RUNS_BEFORE_AUTO_START_OFF`]th turns
    /// automatic starting off, and they stay as the reason until it's back on.
    #[serde(default)]
    pub failed_runs_in_a_row: Vec<FailedRun>,
    pub add_working_label: bool,
    pub comment_with_run_summary: bool,
    pub link_pr_closes_issue: bool,

    // Providers
    /// A provider Bruk no longer offers (such as the removed OpenRouter) loads as Claude.
    #[serde(deserialize_with = "deserialize_default_provider")]
    pub default_provider: AgentProviderId,
    pub model_override: String,

    // Workflows
    pub workflows_dir: String,
    pub workflows: Vec<ProjectWorkflowSetting>,
    pub require_review_before_pr: bool,
    pub auto_reload_workflows: bool,

    // Environment
    pub env_vars: Vec<ProjectEnvVar>,
    /// App-scoped Env secrets explicitly excluded from this project (opt-out of `AllProjects`).
    #[serde(default)]
    pub excluded_app_secrets: BTreeSet<SecretId>,
    pub load_dotenv_local: bool,
    pub inherit_host_path: bool,

    // Agents & limits
    pub max_loop_attempts: u32,
    pub step_timeout_minutes: u32,
    // Settings saved before Bruk dropped spending limits (BRUK-159) can also hold
    // `per_run_budget_cents`, `monthly_budget_cents` and `pause_on_budget_limit`, which are
    // ignored.
    pub require_approval_for_ci: bool,
    pub sandbox_mode: ProjectSandboxMode,
    /// How workspace-write steps and chats answer network requests and sandbox escapes.
    #[serde(default)]
    pub sandbox_network: SandboxNetworkPolicy,
    pub preferred_runner: String,

    // MCP servers come only from the repository's file. Settings saved before then can also
    // hold `approved_mcp_fingerprint`, which is ignored.
    /// The MCP servers this user once added for this project. Never used, and never saved
    /// again: read only so the plaintext-secrets migration can drop any credential written in
    /// them.
    #[serde(default, rename = "mcp_servers", skip_serializing)]
    pub legacy_mcp_servers: Vec<McpServerDef>,

    next_rule_id: u64,
    next_env_id: u64,
}

fn trusted_authors_only_by_default() -> bool {
    true
}

fn default_issue_check_minutes() -> u32 {
    DEFAULT_ISSUE_CHECK_MINUTES
}

/// Reads a saved default provider, falling back to Claude for one Bruk no longer offers (such
/// as `open_router`, from before OpenRouter was removed) or that isn't an agent id at all, so
/// older settings keep loading.
fn deserialize_default_provider<'de, D>(deserializer: D) -> Result<AgentProviderId, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    match AgentProviderId::new(raw.as_str()) {
        Ok(provider) if !is_retired_provider(provider.as_str()) => Ok(provider),
        _ => {
            log::warn!(
                "project_settings.default_provider_unsupported provider={raw:?} fallback=claude"
            );
            Ok(default_provider())
        }
    }
}

impl ProjectSettings {
    /// How long an agent step's or chat turn's agent may send nothing before Bruk stops it
    /// (BRUK-116): the project's step timeout, within what Project Settings offers.
    pub fn step_timeout(&self) -> Duration {
        let minutes = self
            .step_timeout_minutes
            .clamp(MIN_STEP_TIMEOUT_MINUTES, MAX_STEP_TIMEOUT_MINUTES);
        Duration::from_secs(u64::from(minutes) * 60)
    }

    /// [`ProjectSettings::step_timeout`] for a project without settings.
    pub fn default_step_timeout() -> Duration {
        Duration::from_secs(u64::from(DEFAULT_STEP_TIMEOUT_MINUTES) * 60)
    }

    /// How long after one check of the issue source Bruk checks it again by itself (BRUK-141):
    /// the project's interval, within what Project Settings offers.
    pub fn issue_check_interval(&self) -> Duration {
        let minutes = self
            .issue_check_minutes
            .clamp(MIN_ISSUE_CHECK_MINUTES, MAX_ISSUE_CHECK_MINUTES);
        Duration::from_secs(u64::from(minutes) * 60)
    }

    /// Steps how often the issue source is checked for new issues, within what Project Settings
    /// offers.
    pub fn step_issue_check_minutes(&mut self, delta: i32) {
        self.issue_check_minutes = (self.issue_check_minutes as i32 + delta).clamp(
            MIN_ISSUE_CHECK_MINUTES as i32,
            MAX_ISSUE_CHECK_MINUTES as i32,
        ) as u32;
    }

    /// Whether Bruk checks the issue source for new issues by itself (BRUK-141): once its issues
    /// have synced (with Sync or Test & Sync), in a project that isn't archived. Whether the
    /// source's module is on is the module host's to say.
    pub fn checks_issues_by_itself(&self) -> bool {
        self.last_synced_at.is_some() && !self.archived
    }

    /// Turns Start matching work automatically on or off. Turning it on starts the count of failed
    /// runs in a row again (BRUK-153).
    pub fn set_auto_start_matching_work(&mut self, on: bool) {
        if on {
            self.failed_runs_in_a_row.clear();
        }
        self.auto_start_matching_work = on;
    }

    /// Whether the project starts matching work automatically: its switch is on, and it isn't
    /// archived.
    pub fn starts_matching_work_automatically(&self) -> bool {
        self.auto_start_matching_work && !self.archived
    }

    /// Notes that one of the project's runs succeeded (BRUK-153): while the project starts
    /// matching work automatically, the runs that failed before it no longer count. Returns
    /// whether that changed anything.
    pub fn note_run_succeeded(&mut self) -> bool {
        if !self.starts_matching_work_automatically() || self.failed_runs_in_a_row.is_empty() {
            return false;
        }
        self.failed_runs_in_a_row.clear();
        true
    }

    /// Notes that run `run` of the project failed (BRUK-153). While the project starts matching
    /// work automatically, it counts, and the [`FAILED_RUNS_BEFORE_AUTO_START_OFF`]th in a row
    /// turns automatic starting off: then it returns the runs that did, the latest last. While
    /// automatic starting is off, or the project archived, a run counts for nothing: turning it
    /// back on starts again.
    pub fn note_run_failed(&mut self, run: FailedRun) -> Option<Vec<FailedRun>> {
        if !self.starts_matching_work_automatically() {
            return None;
        }
        self.failed_runs_in_a_row.push(run);
        let count = self.failed_runs_in_a_row.len();
        if count < FAILED_RUNS_BEFORE_AUTO_START_OFF {
            return None;
        }
        self.failed_runs_in_a_row
            .drain(..count - FAILED_RUNS_BEFORE_AUTO_START_OFF);
        self.auto_start_matching_work = false;
        Some(self.failed_runs_in_a_row.clone())
    }

    /// The runs after which Bruk turned Start matching work automatically off, the latest last,
    /// while it is still off for them (BRUK-153).
    pub fn auto_start_turned_off_after(&self) -> Option<&[FailedRun]> {
        (!self.auto_start_matching_work
            && self.failed_runs_in_a_row.len() >= FAILED_RUNS_BEFORE_AUTO_START_OFF)
            .then_some(self.failed_runs_in_a_row.as_slice())
    }

    /// Clean initial settings for a real project with no mocked issue counts, rules, or secrets.
    pub fn empty(project_name: &str, root_path: &str, default_branch: &str) -> Self {
        let branch = if default_branch.trim().is_empty() {
            "main"
        } else {
            default_branch.trim()
        };
        Self {
            project_name: project_name.to_owned(),
            root_path: root_path.to_owned(),
            default_branch: branch.to_owned(),
            git_remote: String::new(),
            branch_prefix: "agent/".to_owned(),
            use_isolated_worktrees: true,
            open_prs_as_draft: false,
            auto_cleanup_worktrees: true,
            archived: false,

            issue_source: IssueSourceKind::github(),
            github_repo: String::new(),
            github_auth_mode: IssueSourceAuthMode::GitHubCli,
            github_token_last4: None,
            github_pat_id: None,
            source_connected: false,
            open_issues_count: 0,
            last_synced_label: "Never synced".to_owned(),
            last_synced_at: None,
            source_error: None,
            intake_filters: Vec::new(),
            intake_rules: Vec::new(),
            trusted_authors_only: true,
            max_concurrent_runs: 2,
            max_concurrent_subagents: None,
            max_parallel_steps: None,
            auto_start_matching_work: false,
            issue_check_minutes: DEFAULT_ISSUE_CHECK_MINUTES,
            failed_runs_in_a_row: Vec::new(),
            add_working_label: true,
            comment_with_run_summary: true,
            link_pr_closes_issue: true,

            default_provider: default_provider(),
            model_override: String::new(),

            workflows_dir: ".agents/bruk".to_owned(),
            workflows: Vec::new(),
            require_review_before_pr: true,
            auto_reload_workflows: true,

            env_vars: Vec::new(),
            excluded_app_secrets: BTreeSet::new(),
            load_dotenv_local: false,
            inherit_host_path: true,

            max_loop_attempts: 5,
            step_timeout_minutes: DEFAULT_STEP_TIMEOUT_MINUTES,
            require_approval_for_ci: true,
            sandbox_mode: ProjectSandboxMode::WorkspaceWrite,
            sandbox_network: SandboxNetworkPolicy::default(),
            preferred_runner: "Any available machine".to_owned(),

            legacy_mcp_servers: Vec::new(),
            next_rule_id: 1,
            next_env_id: 1,
        }
    }

    /// Builds placeholder settings for `project_name`.
    ///
    /// `"api-gateway"` matches the `05 ProjectSettings.png` reference mockup verbatim;
    /// other sample or registered projects receive tailored placeholder settings.
    pub fn for_project(project_name: &str, root_path: &str, default_branch: &str) -> Self {
        let branch = if default_branch.trim().is_empty() {
            "main"
        } else {
            default_branch.trim()
        };
        let path = if root_path.trim().is_empty() {
            format!("/Users/jonathan/src/{project_name}")
        } else {
            root_path.to_owned()
        };

        match project_name {
            "api-gateway" => Self::sample_api_gateway(path, branch.to_owned()),
            "marketing-site" => Self::sample_marketing_site(path, branch.to_owned()),
            "mobile-app" => Self::sample_mobile_app(path, branch.to_owned()),
            other => Self::sample_generic(other, path, branch.to_owned()),
        }
    }

    /// Reference fixture for `api-gateway` matching `05 ProjectSettings.png`.
    pub fn sample_api_gateway(root_path: String, default_branch: String) -> Self {
        Self {
            project_name: "api-gateway".to_owned(),
            root_path,
            default_branch,
            git_remote: "origin · git@github.com:acme/api-gateway.git".to_owned(),
            branch_prefix: "agent/".to_owned(),
            use_isolated_worktrees: true,
            open_prs_as_draft: false,
            auto_cleanup_worktrees: true,
            archived: false,

            issue_source: IssueSourceKind::github(),
            github_repo: "acme/api-gateway".to_owned(),
            github_auth_mode: IssueSourceAuthMode::GitHubCli,
            github_token_last4: None,
            github_pat_id: None,
            source_connected: true,
            open_issues_count: 14,
            last_synced_label: "synced 1 min ago".to_owned(),
            last_synced_at: None,
            source_error: None,
            intake_filters: vec![IssueFilterClause::label("agent-ready")],
            intake_rules: vec![
                ProjectIntakeRule {
                    id: 1,
                    label: Some("bug".to_owned()),
                    clauses: Vec::new(),
                    workflow_name: "Fix issue".to_owned(),
                },
                ProjectIntakeRule {
                    id: 2,
                    label: Some("docs".to_owned()),
                    clauses: Vec::new(),
                    workflow_name: "Docs refresh".to_owned(),
                },
                ProjectIntakeRule {
                    id: 3,
                    label: None,
                    clauses: Vec::new(),
                    workflow_name: "Triage new issues".to_owned(),
                },
            ],
            trusted_authors_only: true,
            max_concurrent_runs: 2,
            max_concurrent_subagents: None,
            max_parallel_steps: None,
            auto_start_matching_work: true,
            issue_check_minutes: DEFAULT_ISSUE_CHECK_MINUTES,
            failed_runs_in_a_row: Vec::new(),
            add_working_label: true,
            comment_with_run_summary: true,
            link_pr_closes_issue: true,

            default_provider: default_provider(),
            model_override: String::new(),

            workflows_dir: ".agents/bruk".to_owned(),
            workflows: vec![
                ProjectWorkflowSetting {
                    name: "Fix issue".to_owned(),
                    file_path: ".agents/bruk/workflows/fix-issue.yaml".to_owned(),
                    summary: "4 steps · Claude / Codex".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    name: "Docs refresh".to_owned(),
                    file_path: ".agents/bruk/workflows/docs-refresh.yaml".to_owned(),
                    summary: "3 steps · Claude".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    name: "Triage new issues".to_owned(),
                    file_path: ".agents/bruk/workflows/triage-new-issues.yaml".to_owned(),
                    summary: "2 steps · Claude".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    name: "Dependency upgrade".to_owned(),
                    file_path: ".agents/bruk/workflows/dependency-upgrade.yaml".to_owned(),
                    summary: "4 steps · Codex".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    name: "Release prep".to_owned(),
                    file_path: ".agents/bruk/workflows/release-prep.yaml".to_owned(),
                    summary: "5 steps · Claude / Codex".to_owned(),
                    enabled: true,
                },
            ],
            require_review_before_pr: true,
            auto_reload_workflows: true,

            env_vars: vec![
                ProjectEnvVar {
                    id: 1,
                    key: "NODE_ENV".to_owned(),
                    value: "test".to_owned(),
                    is_secret: false,
                },
                ProjectEnvVar {
                    id: 2,
                    key: "LOG_LEVEL".to_owned(),
                    value: "debug".to_owned(),
                    is_secret: false,
                },
                ProjectEnvVar {
                    id: 3,
                    key: "REDIS_URL".to_owned(),
                    value: "redis://127.0.0.1:6379/1".to_owned(),
                    is_secret: false,
                },
                ProjectEnvVar {
                    id: 4,
                    key: "STAGING_API_TOKEN".to_owned(),
                    value: "sf_stg_live_token_9b4e".to_owned(),
                    is_secret: true,
                },
            ],
            excluded_app_secrets: BTreeSet::new(),
            load_dotenv_local: true,
            inherit_host_path: true,

            max_loop_attempts: 5,
            step_timeout_minutes: 15,
            require_approval_for_ci: true,
            sandbox_mode: ProjectSandboxMode::WorkspaceWrite,
            sandbox_network: SandboxNetworkPolicy::default(),
            preferred_runner: "Auto".to_owned(),

            legacy_mcp_servers: Vec::new(),
            next_rule_id: 4,
            next_env_id: 5,
        }
    }

    fn sample_marketing_site(root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = "marketing-site".to_owned();
        settings.git_remote = "origin · git@github.com:acme/marketing-site.git".to_owned();
        settings.github_repo = "acme/marketing-site".to_owned();
        settings.open_issues_count = 6;
        settings.last_synced_label = "synced 3 min ago".to_owned();
        settings
    }

    fn sample_mobile_app(root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = "mobile-app".to_owned();
        settings.git_remote = "origin · git@github.com:acme/mobile-app.git".to_owned();
        settings.github_repo = "acme/mobile-app".to_owned();
        settings.open_issues_count = 9;
        settings.last_synced_label = "synced 2 min ago".to_owned();
        settings.default_provider = AgentProviderId::from_static("codex");
        settings
    }

    fn sample_generic(project_name: &str, root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = project_name.to_owned();
        settings.git_remote = format!("origin · git@github.com:acme/{project_name}.git");
        settings.github_repo = format!("acme/{project_name}");
        settings.open_issues_count = 4;
        settings.last_synced_label = "synced just now".to_owned();
        settings
    }

    /// Window title matching `api-gateway — Project Settings`.
    pub fn window_title(&self) -> String {
        format!("{} — Project Settings", self.project_name)
    }

    /// Subtitle displayed below the `Intake rules` heading, `qualifiers` being the issue
    /// source's.
    pub fn intake_rules_subtitle(&self, qualifiers: &[IssueFilterQualifier]) -> String {
        let clauses = self.effective_intake_filter_clauses();
        if clauses.is_empty() {
            "All open issues become work. The first matching rule picks the workflow.".to_owned()
        } else if clauses.len() == 1 && clauses[0].is_label() {
            format!(
                "Open issues labeled {} become work. The first matching rule picks the workflow.",
                clauses[0].value
            )
        } else {
            let summary = clauses
                .iter()
                .map(|clause| clause.summary_in(qualifiers))
                .collect::<Vec<_>>()
                .join(" and ");
            format!(
                "Open issues matching {summary} become work. The first matching rule picks the workflow."
            )
        }
    }

    /// Returns all active non-empty filter clauses configured for intake.
    pub fn effective_intake_filter_clauses(&self) -> Vec<IssueFilterClause> {
        effective_clauses(&self.intake_filters)
    }

    /// The project's intake filters as `qualifier:value` tokens (`label:agent-ready -label:wip`),
    /// for the preview under them.
    pub fn intake_filter_preview(&self) -> String {
        self.effective_intake_filter_clauses()
            .iter()
            .map(IssueFilterClause::token)
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Adds an optional filter clause to this project's intake filter.
    pub fn add_intake_filter(
        &mut self,
        clause: IssueFilterClause,
    ) -> Result<(), ProjectSettingsError> {
        if clause.is_empty() {
            return Err(ProjectSettingsError::EmptyFilterValue);
        }
        let key = clause.dedupe_key();
        if self
            .effective_intake_filter_clauses()
            .iter()
            .any(|existing| existing.dedupe_key() == key)
        {
            return Err(ProjectSettingsError::DuplicateFilterClause(clause.token()));
        }
        self.intake_filters.push(clause);
        Ok(())
    }

    /// Removes an optional project intake filter clause by index.
    pub fn remove_intake_filter(&mut self, index: usize) -> bool {
        if index < self.intake_filters.len() {
            self.intake_filters.remove(index);
            true
        } else {
            false
        }
    }

    /// Clears all optional additional project intake filters.
    pub fn clear_intake_filters(&mut self) {
        self.intake_filters.clear();
    }

    /// Human-readable status text shown in the Issue source details card.
    pub fn source_status_text(&self) -> String {
        self.source_status_text_at(current_unix_seconds())
    }

    /// [`ProjectSettings::source_status_text`] as of `now_unix`, in Unix seconds.
    pub fn source_status_text_at(&self, now_unix: i64) -> String {
        if let Some(err) = self
            .source_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("Sync error · {err}")
        } else if !self.source_connected {
            "Ready to verify · press Test & Sync".to_owned()
        } else {
            let synced = match self.last_synced_at {
                Some(ts) => format_synced_relative(ts, now_unix),
                None => self.last_synced_label.clone(),
            };
            format!(
                "Connected · {} open issues · {}",
                self.open_issues_count, synced
            )
        }
    }

    /// Applies auto-detected git remote metadata when the fields have not yet been configured.
    pub fn apply_detected_git_remote(&mut self, detected: &DetectedGitRemote) {
        if self.git_remote.trim().is_empty() {
            self.git_remote = detected.remote_display.clone();
        }
        if self.github_repo.trim().is_empty()
            && let Some(slug) = &detected.github_repo
        {
            self.github_repo = slug.clone();
        }
    }

    /// Records a successful sync with the project's issue source.
    pub fn apply_sync_success(&mut self, open_issues_count: u32, synced_at_unix: i64) {
        self.apply_sync_success_at(open_issues_count, synced_at_unix, current_unix_seconds());
    }

    /// [`ProjectSettings::apply_sync_success`] as of `now_unix`, in Unix seconds.
    pub fn apply_sync_success_at(
        &mut self,
        open_issues_count: u32,
        synced_at_unix: i64,
        now_unix: i64,
    ) {
        self.source_connected = true;
        self.source_error = None;
        self.open_issues_count = open_issues_count;
        self.last_synced_at = Some(synced_at_unix);
        self.last_synced_label = format_synced_relative(synced_at_unix, now_unix);
    }

    /// Records a failed sync with the project's issue source.
    pub fn apply_sync_error(&mut self, error: impl Into<String>) {
        self.source_connected = false;
        self.source_error = Some(error.into());
    }

    /// Returns the workflow name configured on the catch-all fallback intake rule, if any.
    pub fn fallback_workflow_name(&self) -> String {
        self.intake_rules
            .iter()
            .find(|rule| rule.is_fallback())
            .map(|rule| rule.workflow_name.clone())
            .unwrap_or_default()
    }

    /// Sets or updates the catch-all fallback intake rule (clears it if blank).
    pub fn set_fallback_workflow(&mut self, workflow_name: &str) {
        let trimmed = workflow_name.trim();
        if trimmed.is_empty() {
            self.intake_rules.retain(|rule| !rule.is_fallback());
            return;
        }
        if let Some(existing) = self.intake_rules.iter_mut().find(|rule| rule.is_fallback()) {
            existing.workflow_name = trimmed.to_owned();
        } else {
            let id = self.next_rule_id;
            self.next_rule_id += 1;
            self.intake_rules.push(ProjectIntakeRule {
                id,
                label: None,
                clauses: Vec::new(),
                workflow_name: trimmed.to_owned(),
            });
        }
    }

    /// How pull requests sign in to GitHub, for the `Sign-in` row under General › Pull requests.
    pub fn sign_in_summary(&self) -> String {
        self.sign_in_summary_with_pat(None, None)
    }

    /// The pull requests' GitHub sign-in, naming the selected GitHub PAT when available.
    pub fn sign_in_summary_with_pat(
        &self,
        pat_name: Option<&str>,
        pat_preview: Option<&str>,
    ) -> String {
        match self.github_auth_mode {
            IssueSourceAuthMode::GitHubCli => "Your GitHub CLI (gh) sign-in".to_owned(),
            IssueSourceAuthMode::PersonalToken => {
                if let Some(name) = pat_name {
                    match pat_preview {
                        Some(preview) => format!("Personal access token · {name} ({preview})"),
                        None => format!("Personal access token · {name}"),
                    }
                } else if let Some(tail) = self.github_token_last4.as_deref() {
                    format!("Personal access token (ghp_••••••••••••{tail})")
                } else if self.github_pat_id.is_some() {
                    "Personal access token (configured)".to_owned()
                } else {
                    "Personal access token (not selected)".to_owned()
                }
            }
        }
    }

    /// Selects the project's issue source. Switching to another one leaves it unverified until
    /// it syncs.
    pub fn set_issue_source(&mut self, source: IssueSourceKind) {
        if self.issue_source != source {
            self.issue_source = source;
            self.source_connected = false;
            self.source_error = None;
        }
    }

    /// Switches GitHub sign-in to a masked personal access token.
    pub fn set_github_token(&mut self, raw_token: &str) -> Result<(), ProjectSettingsError> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Err(ProjectSettingsError::EmptyToken);
        }
        let chars: Vec<char> = trimmed.chars().collect();
        let tail: String = if chars.len() >= 4 {
            chars[chars.len() - 4..].iter().collect()
        } else {
            trimmed.to_owned()
        };
        self.github_auth_mode = IssueSourceAuthMode::PersonalToken;
        self.github_token_last4 = Some(tail);
        self.source_connected = true;
        Ok(())
    }

    /// Switches GitHub sign-in back to the local GitHub CLI session.
    pub fn use_github_cli(&mut self) {
        self.github_auth_mode = IssueSourceAuthMode::GitHubCli;
        self.source_connected = true;
    }

    /// Adds a new label intake rule right before the catch-all fallback row.
    pub fn add_intake_rule(
        &mut self,
        label: &str,
        workflow_name: &str,
    ) -> Result<u64, ProjectSettingsError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(ProjectSettingsError::EmptyRuleLabel);
        }
        let workflow_name = workflow_name.trim();
        if workflow_name.is_empty() {
            return Err(ProjectSettingsError::EmptyWorkflowName);
        }
        if self.intake_rules.iter().any(|rule| {
            rule.label
                .as_deref()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(label))
        }) {
            return Err(ProjectSettingsError::DuplicateRuleLabel(label.to_owned()));
        }

        let id = self.next_rule_id;
        self.next_rule_id += 1;
        let new_rule = ProjectIntakeRule {
            id,
            label: Some(label.to_owned()),
            clauses: vec![IssueFilterClause::label(label)],
            workflow_name: workflow_name.to_owned(),
        };

        if let Some(fallback_pos) = self.intake_rules.iter().position(|r| r.is_fallback()) {
            self.intake_rules.insert(fallback_pos, new_rule);
        } else {
            self.intake_rules.push(new_rule);
        }
        Ok(id)
    }

    /// Adds an intake rule of filter clauses (single or multi-clause AND)
    /// right before any catch-all fallback row.
    pub fn add_intake_rule_with_clauses(
        &mut self,
        clauses: Vec<IssueFilterClause>,
        workflow_name: &str,
    ) -> Result<u64, ProjectSettingsError> {
        let cleaned: Vec<IssueFilterClause> = clauses
            .into_iter()
            .filter(|clause| !clause.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Err(ProjectSettingsError::EmptyRuleConditions);
        }

        // Preserve existing single positive-label error messages for callers.
        if cleaned.len() == 1 && cleaned[0].is_label() {
            return self.add_intake_rule(&cleaned[0].value, workflow_name);
        }

        let workflow_name = workflow_name.trim();
        if workflow_name.is_empty() {
            return Err(ProjectSettingsError::EmptyWorkflowName);
        }

        let candidate_keys: Vec<String> =
            cleaned.iter().map(IssueFilterClause::dedupe_key).collect();
        let candidate_summary = cleaned
            .iter()
            .map(|clause| clause.summary(None))
            .collect::<Vec<_>>()
            .join(" and ");

        if self.intake_rules.iter().any(|existing| {
            let existing_keys: Vec<String> = existing
                .effective_clauses()
                .iter()
                .map(IssueFilterClause::dedupe_key)
                .collect();
            existing_keys == candidate_keys
        }) {
            return Err(ProjectSettingsError::DuplicateRuleCondition(
                candidate_summary,
            ));
        }

        let id = self.next_rule_id;
        self.next_rule_id += 1;
        let new_rule = ProjectIntakeRule {
            id,
            label: None,
            clauses: cleaned,
            workflow_name: workflow_name.to_owned(),
        };

        if let Some(fallback_pos) = self.intake_rules.iter().position(|r| r.is_fallback()) {
            self.intake_rules.insert(fallback_pos, new_rule);
        } else {
            self.intake_rules.push(new_rule);
        }
        Ok(id)
    }

    /// Removes a non-fallback intake rule by id.
    pub fn remove_intake_rule(&mut self, id: u64) -> bool {
        if let Some(pos) = self
            .intake_rules
            .iter()
            .position(|rule| rule.id == id && !rule.is_fallback())
        {
            self.intake_rules.remove(pos);
            true
        } else {
            false
        }
    }

    /// Parses and updates `max_concurrent_runs` from a text field value.
    pub fn set_max_concurrent_runs_str(&mut self, value: &str) -> Result<(), ProjectSettingsError> {
        let trimmed = value.trim();
        let parsed: u32 = trimmed
            .parse()
            .map_err(|_| ProjectSettingsError::InvalidConcurrency)?;
        if !(1..=16).contains(&parsed) {
            return Err(ProjectSettingsError::InvalidConcurrency);
        }
        self.max_concurrent_runs = parsed;
        Ok(())
    }

    /// Updates `branch_prefix` from a text field value, when git takes a branch named with it
    /// (`<prefix>chat-sample`, as a chat's would be; the prefix alone, such as the default
    /// `agent/`, needn't be a branch name). A blank prefix stands for the default.
    pub fn set_branch_prefix(&mut self, value: &str) -> Result<(), ProjectSettingsError> {
        let prefix = value.trim();
        if !prefix.is_empty() && validate_branch_name(&format!("{prefix}chat-sample")).is_err() {
            return Err(ProjectSettingsError::InvalidBranchPrefix(prefix.to_owned()));
        }
        self.branch_prefix = value.to_owned();
        Ok(())
    }

    /// Steps `max_concurrent_runs` up or down within `1..=16`.
    pub fn step_max_concurrent_runs(&mut self, delta: i32) {
        self.max_concurrent_runs = (self.max_concurrent_runs as i32 + delta).clamp(1, 16) as u32;
    }

    /// Adds a project environment variable.
    pub fn add_env_var(
        &mut self,
        key: &str,
        value: &str,
        is_secret: bool,
    ) -> Result<u64, ProjectSettingsError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(ProjectSettingsError::EmptyEnvKey);
        }
        if self
            .env_vars
            .iter()
            .any(|v| v.key.eq_ignore_ascii_case(key))
        {
            return Err(ProjectSettingsError::DuplicateEnvKey(key.to_owned()));
        }
        let id = self.next_env_id;
        self.next_env_id += 1;
        self.env_vars.push(ProjectEnvVar {
            id,
            key: key.to_owned(),
            value: value.trim().to_owned(),
            is_secret,
        });
        Ok(id)
    }

    /// Removes a project environment variable by id.
    pub fn remove_env_var(&mut self, id: u64) -> bool {
        let before = self.env_vars.len();
        self.env_vars.retain(|v| v.id != id);
        self.env_vars.len() != before
    }

    /// Whether the workflow named `name` is switched on, when the project lists it.
    pub fn workflow_switched_on(&self, name: &str) -> Option<bool> {
        self.workflows
            .iter()
            .find(|wf| wf.name == name)
            .map(|wf| wf.enabled)
    }

    /// Toggles whether a project workflow is enabled.
    pub fn toggle_workflow(&mut self, name: &str) {
        if let Some(wf) = self.workflows.iter_mut().find(|w| w.name == name) {
            wf.enabled = !wf.enabled;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::issues::standard;

    #[test]
    fn settings_saved_with_openrouter_load_with_claude_as_default_provider() {
        // Before OpenRouter was removed, a project could pick it as its default provider and an
        // OpenRouter key; settings saved then must still load.
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        let object = json.as_object_mut().unwrap();
        object.insert(
            "default_provider".to_owned(),
            serde_json::json!("open_router"),
        );
        object.insert(
            "openrouter_key_id".to_owned(),
            serde_json::json!("openrouter-acme"),
        );

        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.default_provider, "claude");
        assert_eq!(loaded, ProjectSettings::empty("api", "/tmp/api", "main"));

        let mut codex = ProjectSettings::empty("api", "/tmp/api", "main");
        codex.default_provider = AgentProviderId::from_static("codex");
        let round_trip: ProjectSettings =
            serde_json::from_str(&serde_json::to_string(&codex).unwrap()).unwrap();
        assert_eq!(round_trip.default_provider, "codex");

        // Any module's agent can be the default; something that isn't an agent id loads as Claude.
        let mut gemini = serde_json::to_value(&codex).unwrap();
        gemini["default_provider"] = serde_json::json!("gemini");
        let loaded: ProjectSettings = serde_json::from_value(gemini.clone()).unwrap();
        assert_eq!(loaded.default_provider, "gemini");
        gemini["default_provider"] = serde_json::json!("Not An Agent");
        let loaded: ProjectSettings = serde_json::from_value(gemini).unwrap();
        assert_eq!(loaded.default_provider, "claude");
    }

    #[test]
    fn settings_saved_with_bruks_own_mcp_servers_load_and_save_without_them() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        let object = json.as_object_mut().unwrap();
        object.insert(
            "approved_mcp_fingerprint".to_owned(),
            serde_json::json!("abc"),
        );
        object.insert(
            "mcp_servers".to_owned(),
            serde_json::json!([{"name": "mine", "transport": {"type": "http", "url": "https://x/mcp"}}]),
        );

        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.legacy_mcp_servers.len(), 1);
        let saved = serde_json::to_value(&loaded).unwrap();
        assert!(saved.get("mcp_servers").is_none());
        assert!(saved.get("approved_mcp_fingerprint").is_none());
    }

    #[test]
    fn settings_saved_with_a_budget_load_and_save_without_it() {
        let empty = ProjectSettings::empty("api", "/tmp/api", "main");
        let mut json = serde_json::to_value(&empty).unwrap();
        let object = json.as_object_mut().unwrap();
        // What Bruk saved while it had spending limits.
        object.insert("per_run_budget_cents".to_owned(), serde_json::json!(750));
        object.insert("monthly_budget_cents".to_owned(), serde_json::json!(6_000));
        object.insert("pause_on_budget_limit".to_owned(), serde_json::json!(false));

        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded, empty);
        let saved = serde_json::to_value(&loaded).unwrap();
        for key in [
            "per_run_budget_cents",
            "monthly_budget_cents",
            "pause_on_budget_limit",
        ] {
            assert!(saved.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn settings_saved_before_subagents_ran_follow_preferences_for_how_many_run_at_once() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove("max_concurrent_subagents");
        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.max_concurrent_subagents, None);

        let mut set = loaded;
        set.max_concurrent_subagents = Some(2);
        let again: ProjectSettings =
            serde_json::from_value(serde_json::to_value(&set).unwrap()).unwrap();
        assert_eq!(again.max_concurrent_subagents, Some(2));
    }

    #[test]
    fn settings_saved_before_the_trusted_author_check_load_with_it_on() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        json.as_object_mut().unwrap().remove("trusted_authors_only");

        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert!(loaded.trusted_authors_only);

        let mut anyone = ProjectSettings::empty("api", "/tmp/api", "main");
        anyone.trusted_authors_only = false;
        let round_trip: ProjectSettings =
            serde_json::from_str(&serde_json::to_string(&anyone).unwrap()).unwrap();
        assert!(!round_trip.trusted_authors_only);
    }

    /// Every project checks for new issues every five minutes unless it says otherwise, settings
    /// saved before the check existed included, and Project Settings keeps it between one minute
    /// and an hour (BRUK-141).
    #[test]
    fn a_project_checks_for_new_issues_every_five_minutes_unless_it_says_otherwise() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        json.as_object_mut().unwrap().remove("issue_check_minutes");
        let mut loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.issue_check_minutes, DEFAULT_ISSUE_CHECK_MINUTES);
        assert_eq!(loaded.issue_check_interval(), Duration::from_secs(5 * 60));

        loaded.step_issue_check_minutes(-10);
        assert_eq!(loaded.issue_check_minutes, MIN_ISSUE_CHECK_MINUTES);
        loaded.step_issue_check_minutes(100);
        assert_eq!(loaded.issue_check_minutes, MAX_ISSUE_CHECK_MINUTES);
        assert_eq!(loaded.issue_check_interval(), Duration::from_secs(60 * 60));
        loaded.issue_check_minutes = 0;
        assert_eq!(loaded.issue_check_interval(), Duration::from_secs(60));

        let mut set = ProjectSettings::empty("api", "/tmp/api", "main");
        set.issue_check_minutes = 15;
        let round_trip: ProjectSettings =
            serde_json::from_str(&serde_json::to_string(&set).unwrap()).unwrap();
        assert_eq!(round_trip.issue_check_minutes, 15);
    }

    fn failed(run_number: u32) -> FailedRun {
        FailedRun {
            run_number,
            workflow_name: "Fix issue".to_owned(),
            error: format!("step 'Work' failed: exit code {run_number}"),
        }
    }

    /// Two of a project's runs failing one after another turn its automatic starting off, giving
    /// the runs that did; it stays off, with them as the reason, until it's turned back on, which
    /// starts the count again (BRUK-153).
    #[test]
    fn two_failed_runs_in_a_row_turn_automatic_starting_off_until_it_is_turned_back_on() {
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings.set_auto_start_matching_work(true);
        assert_eq!(settings.note_run_failed(failed(1)), None);
        assert!(settings.auto_start_matching_work);
        assert_eq!(settings.auto_start_turned_off_after(), None);

        assert_eq!(
            settings.note_run_failed(failed(2)),
            Some(vec![failed(1), failed(2)])
        );
        assert!(!settings.auto_start_matching_work);
        assert_eq!(
            settings.auto_start_turned_off_after(),
            Some([failed(1), failed(2)].as_slice())
        );

        // While it's off, runs count for nothing either way, so the reason stays.
        assert_eq!(settings.note_run_failed(failed(3)), None);
        assert!(!settings.note_run_succeeded());
        assert_eq!(settings.failed_runs_in_a_row, [failed(1), failed(2)]);

        // Turned back on, the count starts again: one more failure leaves it on.
        settings.set_auto_start_matching_work(true);
        assert!(settings.failed_runs_in_a_row.is_empty());
        assert_eq!(settings.auto_start_turned_off_after(), None);
        assert_eq!(settings.note_run_failed(failed(4)), None);
        assert!(settings.auto_start_matching_work);
    }

    /// A run that succeeds between two that fail starts the count again (BRUK-153).
    #[test]
    fn a_run_that_succeeds_starts_the_count_of_failed_runs_again() {
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings.set_auto_start_matching_work(true);
        assert!(!settings.note_run_succeeded());
        assert_eq!(settings.note_run_failed(failed(1)), None);
        assert!(settings.note_run_succeeded());
        assert_eq!(settings.note_run_failed(failed(3)), None);
        assert!(settings.auto_start_matching_work);
        assert_eq!(settings.failed_runs_in_a_row, [failed(3)]);

        // In an archived project, which starts nothing by itself, runs count for nothing.
        settings.archived = true;
        assert_eq!(settings.note_run_failed(failed(4)), None);
        assert!(!settings.note_run_succeeded());
        assert!(settings.auto_start_matching_work);
        assert_eq!(settings.failed_runs_in_a_row, [failed(3)]);
        settings.archived = false;

        // Turned off by hand, the count stays as it was, and turning it on starts it again.
        settings.set_auto_start_matching_work(false);
        assert_eq!(settings.failed_runs_in_a_row, [failed(3)]);
        assert_eq!(settings.auto_start_turned_off_after(), None);
        settings.set_auto_start_matching_work(true);
        assert!(settings.failed_runs_in_a_row.is_empty());
    }

    /// The count is saved with the settings, and settings saved before it existed have none
    /// (BRUK-153).
    #[test]
    fn the_count_of_failed_runs_is_saved_with_the_settings() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        json.as_object_mut().unwrap().remove("failed_runs_in_a_row");
        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert!(loaded.failed_runs_in_a_row.is_empty());

        let mut counting = loaded;
        counting.set_auto_start_matching_work(true);
        counting.note_run_failed(failed(7));
        let round_trip: ProjectSettings =
            serde_json::from_str(&serde_json::to_string(&counting).unwrap()).unwrap();
        assert_eq!(round_trip.failed_runs_in_a_row, [failed(7)]);
    }

    /// Only a source whose issues have synced checks for new ones by itself, and not while its
    /// project is archived.
    #[test]
    fn a_project_checks_for_new_issues_by_itself_once_its_issues_have_synced() {
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        assert!(!settings.checks_issues_by_itself());
        settings.apply_sync_error("gh isn't on PATH");
        assert!(!settings.checks_issues_by_itself());
        settings.apply_sync_success(3, 1_700_000_000);
        assert!(settings.checks_issues_by_itself());
        // A sync that fails later tries again at the next check.
        settings.apply_sync_error("HTTP 502");
        assert!(settings.checks_issues_by_itself());

        settings.archived = true;
        assert!(!settings.checks_issues_by_itself());
    }

    /// How long ago a module's source synced is told from the time it's shown.
    #[test]
    fn a_sources_last_sync_is_told_from_the_time_its_shown() {
        let synced_at = 1_700_000_000;
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings.apply_sync_success_at(3, synced_at, synced_at + 2 * 60 * 60);
        assert_eq!(settings.last_synced_label, "synced 2 hr ago");

        let status = |now| settings.source_status_text_at(now);
        assert_eq!(
            status(synced_at + 10),
            "Connected · 3 open issues · synced just now"
        );
        assert_eq!(
            status(synced_at + 3 * 60),
            "Connected · 3 open issues · synced 3 min ago"
        );
        assert_eq!(
            status(synced_at + 2 * 86_400),
            "Connected · 3 open issues · synced 2 days ago"
        );
        // A clock set back before the sync says just now.
        assert_eq!(
            status(synced_at - 60),
            "Connected · 3 open issues · synced just now"
        );
    }

    #[test]
    fn issue_sources_saved_before_modules_load_as_githubs() {
        for saved in [r#""git_hub_issues""#, r#""module""#, r#""extension""#] {
            assert_eq!(
                serde_json::from_str::<IssueSourceKind>(saved).unwrap(),
                IssueSourceKind::github(),
                "{saved}"
            );
        }
        let jira = IssueSourceKind::Module("jira".to_owned());
        let saved = serde_json::to_string(&jira).unwrap();
        assert_eq!(saved, r#"{"module":"jira"}"#);
        assert_eq!(
            serde_json::from_str::<IssueSourceKind>(&saved).unwrap(),
            jira
        );
        assert!(serde_json::from_str::<IssueSourceKind>(r#""linear""#).is_err());
    }

    /// A project that picked the itsaplan placeholder Bruk showed before It's a Plan had a module
    /// loads with that module's source picked, its workspace and agent member left behind, and
    /// waits to be verified. Saved again, it names the module's source (BRUK-195).
    #[test]
    fn settings_saved_with_the_itsaplan_placeholder_load_with_its_a_plans_module_source() {
        let its_a_plan = IssueSourceKind::Module(factory_types::ITS_A_PLAN_ISSUE_SOURCE.to_owned());
        assert_eq!(
            serde_json::from_str::<IssueSourceKind>(r#""its_a_plan""#).unwrap(),
            its_a_plan
        );

        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        let object = json.as_object_mut().unwrap();
        object.insert("issue_source".to_owned(), serde_json::json!("its_a_plan"));
        object.insert(
            "itsaplan_workspace".to_owned(),
            serde_json::json!("acme-engineering"),
        );
        object.insert(
            "itsaplan_agent_member".to_owned(),
            serde_json::json!("@factory-bot"),
        );
        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.issue_source, its_a_plan);
        assert_eq!(
            loaded.source_status_text(),
            "Ready to verify · press Test & Sync"
        );

        let saved = serde_json::to_value(&loaded).unwrap();
        assert_eq!(
            saved["issue_source"],
            serde_json::json!({ "module": "itsaplan" })
        );
        assert!(saved.get("itsaplan_workspace").is_none());
        assert!(saved.get("itsaplan_agent_member").is_none());
    }

    #[test]
    fn sample_api_gateway_matches_reference_project_settings_mockup() {
        let settings =
            ProjectSettings::for_project("api-gateway", "/workspace/api-gateway", "main");

        assert_eq!(settings.window_title(), "api-gateway — Project Settings");
        assert_eq!(settings.issue_source, IssueSourceKind::github());
        assert_eq!(settings.github_repo, "acme/api-gateway");
        assert_eq!(settings.sign_in_summary(), "Your GitHub CLI (gh) sign-in");
        assert_eq!(
            settings.source_status_text(),
            "Connected · 14 open issues · synced 1 min ago"
        );
        assert_eq!(
            settings.intake_rules_subtitle(&[]),
            "Open issues labeled agent-ready become work. The first matching rule picks the workflow."
        );
        assert_eq!(settings.intake_rules.len(), 3);
        assert_eq!(
            settings.intake_rules[0].condition_text(&[]),
            "has label bug"
        );
        assert_eq!(settings.intake_rules[0].workflow_name, "Fix issue");
        assert_eq!(
            settings.intake_rules[1].condition_text(&[]),
            "has label docs"
        );
        assert_eq!(settings.intake_rules[1].workflow_name, "Docs refresh");
        assert_eq!(
            settings.intake_rules[2].condition_text(&[]),
            "matches anything else"
        );
        assert_eq!(settings.intake_rules[2].workflow_name, "Triage new issues");
        assert_eq!(settings.max_concurrent_runs, 2);
        assert!(settings.auto_start_matching_work);
        assert!(settings.add_working_label);
        assert!(settings.comment_with_run_summary);
        assert!(settings.link_pr_closes_issue);
    }

    #[test]
    fn adding_intake_rule_inserts_before_fallback_and_validates_duplicates() {
        let mut settings =
            ProjectSettings::for_project("api-gateway", "/workspace/api-gateway", "main");

        let id = settings
            .add_intake_rule("security", "Fix issue")
            .expect("rule should be added");
        assert_eq!(settings.intake_rules.len(), 4);
        assert_eq!(
            settings.intake_rules[2].condition_text(&[]),
            "has label security"
        );
        assert!(settings.intake_rules[3].is_fallback());

        let dup = settings.add_intake_rule("BUG", "Docs refresh");
        assert_eq!(
            dup,
            Err(ProjectSettingsError::DuplicateRuleLabel("BUG".to_owned()))
        );

        assert!(settings.remove_intake_rule(id));
        assert_eq!(settings.intake_rules.len(), 3);
        // Fallback row cannot be removed.
        let fallback_id = settings.intake_rules[2].id;
        assert!(!settings.remove_intake_rule(fallback_id));
    }

    #[test]
    fn branch_prefixes_must_make_valid_branch_names() {
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        // The prefix alone needn't be a branch name: the default ends in a slash.
        for good in ["agent/", "bot-", "team/bot/", "", "  ", "agent/ "] {
            settings.set_branch_prefix(good).unwrap();
            assert_eq!(settings.branch_prefix, good);
        }
        settings.set_branch_prefix("agent/").unwrap();
        for bad in [
            "agent//", "a b/", "x..y", "-x", "/x", "x.lock/", "ok/.dot", "a~b", "a@{", "x:y",
        ] {
            assert_eq!(
                settings.set_branch_prefix(bad),
                Err(ProjectSettingsError::InvalidBranchPrefix(
                    bad.trim().to_owned()
                )),
                "{bad}"
            );
            assert_eq!(settings.branch_prefix, "agent/");
        }
        assert_eq!(
            ProjectSettingsError::InvalidBranchPrefix("a b/".to_owned()).to_string(),
            "branch prefix 'a b/' doesn't make a valid git branch name, as in 'a b/chat-sample'"
        );
    }

    #[test]
    fn token_auth_concurrency_and_env_var_mutations_validate_cleanly() {
        let mut settings =
            ProjectSettings::for_project("api-gateway", "/workspace/api-gateway", "main");

        assert_eq!(
            settings.set_github_token("   "),
            Err(ProjectSettingsError::EmptyToken)
        );
        settings.set_github_token("ghp_demo_secret_77ab").unwrap();
        assert_eq!(
            settings.sign_in_summary(),
            "Personal access token (ghp_••••••••••••77ab)"
        );
        settings.use_github_cli();
        assert_eq!(settings.sign_in_summary(), "Your GitHub CLI (gh) sign-in");

        assert_eq!(
            settings.set_max_concurrent_runs_str("0"),
            Err(ProjectSettingsError::InvalidConcurrency)
        );
        settings.set_max_concurrent_runs_str("4").unwrap();
        assert_eq!(settings.max_concurrent_runs, 4);

        let env_id = settings
            .add_env_var("WEBHOOK_SECRET", "whsec_abcdef1234", true)
            .unwrap();
        assert_eq!(
            settings.env_vars.last().unwrap().display_value(),
            "••••••••••••1234"
        );
        assert!(settings.remove_env_var(env_id));
    }

    /// Masks keep whole characters: a token or secret of multibyte characters neither panics
    /// nor shows part of a character (BRUK-33).
    #[test]
    fn token_and_secret_masks_count_characters_not_bytes() {
        let mut settings =
            ProjectSettings::for_project("api-gateway", "/workspace/api-gateway", "main");

        settings.set_github_token("ghp_🔑🔑🔑🔑x").unwrap();
        assert_eq!(settings.github_token_last4.as_deref(), Some("🔑🔑🔑x"));
        settings.set_github_token("🔑🔑").unwrap();
        assert_eq!(settings.github_token_last4.as_deref(), Some("🔑🔑"));

        settings.add_env_var("SHORT_SECRET", "🔑🔑", true).unwrap();
        assert_eq!(
            settings.env_vars.last().unwrap().display_value(),
            "••••••••"
        );
        settings
            .add_env_var("LONG_SECRET", "пароль-ab𝄞𝄞", true)
            .unwrap();
        assert_eq!(
            settings.env_vars.last().unwrap().display_value(),
            "••••••••••••ab𝄞𝄞"
        );
    }

    #[test]
    fn supports_optional_github_search_filters_and_assignee_or_multi_clause_intake_rules() {
        let mut settings = ProjectSettings::empty("my-service", "/repo/my-service", "main");
        assert!(settings.effective_intake_filter_clauses().is_empty());
        settings
            .add_intake_filter(IssueFilterClause::standard(
                standard::ASSIGNEE,
                "@factory-bot",
                false,
            ))
            .unwrap();
        settings
            .add_intake_filter(IssueFilterClause::standard(
                standard::LABEL,
                "blocked",
                true,
            ))
            .unwrap();
        assert_eq!(
            settings.intake_filter_preview(),
            "assignee:factory-bot -label:blocked"
        );
        assert_eq!(
            settings.intake_rules_subtitle(&[]),
            "Open issues matching assigned to @factory-bot and excludes label blocked become work. The first matching rule picks the workflow."
        );

        settings.set_fallback_workflow("Triage new issues");
        let rule_id = settings
            .add_intake_rule_with_clauses(
                vec![
                    IssueFilterClause::standard(standard::ASSIGNEE, "@alice", false),
                    IssueFilterClause::standard(standard::MILESTONE, "v2.0", false),
                ],
                "Release prep",
            )
            .unwrap();
        assert_eq!(settings.intake_rules.len(), 2);
        assert_eq!(
            settings.intake_rules[0].condition_text(&[]),
            "assigned to @alice and milestone v2.0"
        );
        assert!(settings.intake_rules[1].is_fallback());

        // Duplicate multi-clause condition is rejected.
        assert!(matches!(
            settings.add_intake_rule_with_clauses(
                vec![
                    IssueFilterClause::standard(standard::ASSIGNEE, "ALICE", false),
                    IssueFilterClause::standard(standard::MILESTONE, "V2.0", false),
                ],
                "Other",
            ),
            Err(ProjectSettingsError::DuplicateRuleCondition(_))
        ));

        assert!(settings.remove_intake_rule(rule_id));
        assert!(settings.remove_intake_filter(0));
        assert_eq!(settings.intake_filter_preview(), "-label:blocked");
    }
}
