//! Per-project settings domain model and placeholder fixtures.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_github::github::{DetectedGitRemote, current_unix_seconds};
use factory_types::{AgentProviderId, SecretId, default_provider, is_retired_provider};

use crate::{
    ProjectIntakes, ProjectSources, bruk_home::validate_branch_name, mcp::McpServerDef,
    sandbox_policy::SandboxNetworkPolicy,
};

/// The step timeout of a project that hasn't set its own, in minutes (BRUK-116).
pub const DEFAULT_STEP_TIMEOUT_MINUTES: u32 = 30;
/// The shortest step timeout Project Settings offers, in minutes.
pub const MIN_STEP_TIMEOUT_MINUTES: u32 = 5;
/// The longest step timeout Project Settings offers, in minutes.
pub const MAX_STEP_TIMEOUT_MINUTES: u32 = 120;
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
    /// Settings saved before workflow IDs were recorded match by name once.
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub summary: String,
    /// The project switch applies independently of publication.
    pub enabled: bool,
}

/// Validation errors returned when editing Project Settings.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProjectSettingsError {
    #[error("personal access token cannot be empty")]
    EmptyToken,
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
    pub auto_cleanup_worktrees: bool,
    pub archived: bool,

    // Issues & intake
    pub sources: ProjectSources,
    /// Intakes in routing priority order.
    pub intakes: ProjectIntakes,
    pub github_repo: String,
    pub github_auth_mode: IssueSourceAuthMode,
    /// Legacy preview field kept for backward-compat deserialization; replaced by `github_pat_id`.
    #[serde(default)]
    pub github_token_last4: Option<String>,
    /// The app's GitHub token credential (`Internal { purpose: Credential { credential: GitHubToken } }`)
    /// this project signs in with.
    #[serde(default)]
    pub github_pat_id: Option<SecretId>,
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

    // Providers
    /// A provider Bruk no longer offers (such as the removed OpenRouter) loads as Claude.
    #[serde(deserialize_with = "deserialize_default_provider")]
    pub default_provider: AgentProviderId,
    /// Stable local IDs. Keep an absent or revoked default so it can be repaired
    /// without silently changing the identity of the project's work.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub account_defaults: BTreeMap<AgentProviderId, String>,
    /// Absent means unrestricted. An explicit empty list denies all accounts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approved_accounts: BTreeMap<AgentProviderId, BTreeSet<String>>,
    pub model_override: String,

    // Workflows
    pub workflows_dir: String,
    pub workflows: Vec<ProjectWorkflowSetting>,
    pub auto_reload_workflows: bool,

    // Environment
    pub env_vars: Vec<ProjectEnvVar>,
    /// App-scoped Env secrets explicitly excluded from this project (opt-out of `AllProjects`).
    #[serde(default)]
    pub excluded_app_secrets: BTreeSet<SecretId>,
    pub inherit_host_path: bool,

    // Agents & limits
    pub step_timeout_minutes: u32,
    // Settings saved before Bruk dropped spending limits (BRUK-159) can also hold
    // `per_run_budget_cents`, `monthly_budget_cents` and `pause_on_budget_limit`, which are
    // ignored.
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

    next_env_id: u64,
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
    /// Only checks project policy. The caller must still validate account
    /// ownership and availability against the current profile.
    pub fn account_allowed(&self, provider: &AgentProviderId, id: &str) -> bool {
        self.approved_accounts
            .get(provider)
            .is_none_or(|ids| ids.contains(id))
    }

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
        self.sources
            .iter()
            .any(|source| source.settings.last_synced_at.is_some())
            && !self.archived
    }

    /// Whether the project starts matching work automatically: its switch is on, and it isn't
    /// archived.
    pub fn starts_matching_work_automatically(&self) -> bool {
        self.auto_start_matching_work && !self.archived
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
            auto_cleanup_worktrees: true,
            archived: false,

            sources: ProjectSources::github(),
            github_repo: String::new(),
            github_auth_mode: IssueSourceAuthMode::GitHubCli,
            github_token_last4: None,
            github_pat_id: None,
            intakes: ProjectIntakes::default(),
            max_concurrent_runs: 2,
            max_concurrent_subagents: None,
            max_parallel_steps: None,
            auto_start_matching_work: false,
            issue_check_minutes: DEFAULT_ISSUE_CHECK_MINUTES,

            default_provider: default_provider(),
            account_defaults: BTreeMap::new(),
            approved_accounts: BTreeMap::new(),
            model_override: String::new(),

            workflows_dir: ".agents/bruk".to_owned(),
            workflows: Vec::new(),
            auto_reload_workflows: true,

            env_vars: Vec::new(),
            excluded_app_secrets: BTreeSet::new(),
            inherit_host_path: true,

            step_timeout_minutes: DEFAULT_STEP_TIMEOUT_MINUTES,
            sandbox_mode: ProjectSandboxMode::WorkspaceWrite,
            sandbox_network: SandboxNetworkPolicy::default(),
            preferred_runner: "Any available machine".to_owned(),

            legacy_mcp_servers: Vec::new(),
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
            auto_cleanup_worktrees: true,
            archived: false,

            sources: {
                let mut sources = ProjectSources::github();
                let sample = sources.first_settings_mut().unwrap();
                sample.connected = true;
                sample
                    .open_counts
                    .insert(factory_types::WorkKind::Issue, 14);
                sample.last_synced_label = "synced 1 min ago".to_owned();
                sources
            },
            github_repo: "acme/api-gateway".to_owned(),
            github_auth_mode: IssueSourceAuthMode::GitHubCli,
            github_token_last4: None,
            github_pat_id: None,
            intakes: factory_github::work_queue::sample_intakes(),
            max_concurrent_runs: 2,
            max_concurrent_subagents: None,
            max_parallel_steps: None,
            auto_start_matching_work: true,
            issue_check_minutes: DEFAULT_ISSUE_CHECK_MINUTES,

            default_provider: default_provider(),
            account_defaults: BTreeMap::new(),
            approved_accounts: BTreeMap::new(),
            model_override: String::new(),

            workflows_dir: ".agents/bruk".to_owned(),
            workflows: vec![
                ProjectWorkflowSetting {
                    id: "fix-issue".to_owned(),
                    name: "Fix issue".to_owned(),
                    file_path: ".agents/bruk/workflows/fix-issue.yaml".to_owned(),
                    summary: "4 steps · Claude / Codex".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    id: "docs-refresh".to_owned(),
                    name: "Docs refresh".to_owned(),
                    file_path: ".agents/bruk/workflows/docs-refresh.yaml".to_owned(),
                    summary: "3 steps · Claude".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    id: "triage-new-issues".to_owned(),
                    name: "Triage new issues".to_owned(),
                    file_path: ".agents/bruk/workflows/triage-new-issues.yaml".to_owned(),
                    summary: "2 steps · Claude".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    id: "dependency-upgrade".to_owned(),
                    name: "Dependency upgrade".to_owned(),
                    file_path: ".agents/bruk/workflows/dependency-upgrade.yaml".to_owned(),
                    summary: "4 steps · Codex".to_owned(),
                    enabled: true,
                },
                ProjectWorkflowSetting {
                    id: "release-prep".to_owned(),
                    name: "Release prep".to_owned(),
                    file_path: ".agents/bruk/workflows/release-prep.yaml".to_owned(),
                    summary: "5 steps · Claude / Codex".to_owned(),
                    enabled: true,
                },
            ],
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
            inherit_host_path: true,

            step_timeout_minutes: 15,
            sandbox_mode: ProjectSandboxMode::WorkspaceWrite,
            sandbox_network: SandboxNetworkPolicy::default(),
            preferred_runner: "Auto".to_owned(),

            legacy_mcp_servers: Vec::new(),
            next_env_id: 5,
        }
    }

    fn sample_marketing_site(root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = "marketing-site".to_owned();
        settings.git_remote = "origin · git@github.com:acme/marketing-site.git".to_owned();
        settings.github_repo = "acme/marketing-site".to_owned();
        let source = settings.sources.first_settings_mut().unwrap();
        source.open_counts.insert(factory_types::WorkKind::Issue, 6);
        source.last_synced_label = "synced 3 min ago".to_owned();
        settings
    }

    fn sample_mobile_app(root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = "mobile-app".to_owned();
        settings.git_remote = "origin · git@github.com:acme/mobile-app.git".to_owned();
        settings.github_repo = "acme/mobile-app".to_owned();
        let source = settings.sources.first_settings_mut().unwrap();
        source.open_counts.insert(factory_types::WorkKind::Issue, 9);
        source.last_synced_label = "synced 2 min ago".to_owned();
        settings.default_provider = AgentProviderId::from_static("codex");
        settings
    }

    fn sample_generic(project_name: &str, root_path: String, default_branch: String) -> Self {
        let mut settings = Self::sample_api_gateway(root_path, default_branch);
        settings.project_name = project_name.to_owned();
        settings.git_remote = format!("origin · git@github.com:acme/{project_name}.git");
        settings.github_repo = format!("acme/{project_name}");
        let source = settings.sources.first_settings_mut().unwrap();
        source.open_counts.insert(factory_types::WorkKind::Issue, 4);
        source.last_synced_label = "synced just now".to_owned();
        settings
    }

    /// Window title matching `api-gateway — Project Settings`.
    pub fn window_title(&self) -> String {
        format!("{} — Project Settings", self.project_name)
    }

    /// Human-readable status text shown in the Issue source details card.
    pub fn source_status_text(&self) -> String {
        self.source_status_text_at(current_unix_seconds())
    }

    /// [`ProjectSettings::source_status_text`] as of `now_unix`, in Unix seconds.
    pub fn source_status_text_at(&self, now_unix: i64) -> String {
        self.sources.first().map_or_else(
            || "No source configured".to_owned(),
            |source| source.settings.status_text_at(now_unix),
        )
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

    /// GitHub sign-in for merge checks, for the `Sign-in` row under General › Pull requests.
    pub fn sign_in_summary(&self) -> String {
        self.sign_in_summary_with_pat(None, None)
    }

    /// GitHub sign-in for merge checks, naming the selected GitHub PAT when available.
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

    /// The module shown by the single-source picker.
    pub fn issue_source(&self) -> Option<IssueSourceKind> {
        self.sources
            .first()
            .map(|source| IssueSourceKind::Module(source.module_source_id.clone()))
    }

    pub fn set_issue_source(&mut self, source: IssueSourceKind) {
        self.sources.select(source.module_source());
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
        Ok(())
    }

    /// Switches GitHub sign-in back to the local GitHub CLI session.
    pub fn use_github_cli(&mut self) {
        self.github_auth_mode = IssueSourceAuthMode::GitHubCli;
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

    /// The saved switch for this ID, with a name fallback for older settings.
    pub fn workflow_switched_on(&self, id: &str, name: &str) -> Option<bool> {
        self.workflows
            .iter()
            .find(|wf| wf.id == id || wf.id.is_empty() && wf.name == name)
            .map(|wf| wf.enabled)
    }

    pub fn toggle_workflow(&mut self, id: &str) {
        if let Some(wf) = self.workflows.iter_mut().find(|w| w.id == id) {
            wf.enabled = !wf.enabled;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_drops_unused_pull_request_settings() {
        let mut json =
            serde_json::to_value(ProjectSettings::empty("api", "/tmp/api", "main")).unwrap();
        json["open_prs_as_draft"] = true.into();
        json["link_pr_closes_issue"] = true.into();
        json["require_review_before_pr"] = true.into();

        let loaded: ProjectSettings = serde_json::from_value(json).unwrap();
        let saved = serde_json::to_value(loaded).unwrap();
        assert!(saved.get("open_prs_as_draft").is_none());
        assert!(saved.get("link_pr_closes_issue").is_none());
        assert!(saved.get("require_review_before_pr").is_none());
    }

    #[test]
    fn project_approvals_are_local_and_fail_closed_for_replacements() {
        let claude = AgentProviderId::from_static("claude");
        let codex = AgentProviderId::from_static("codex");
        let mut prefs = crate::AppPreferences::empty();
        let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
        let personal = prefs.add_named_agent_account(&claude, "Personal").unwrap();
        let mut one = ProjectSettings::empty("one", "/tmp/one", "main");
        let mut two = ProjectSettings::empty("two", "/tmp/two", "main");
        one.account_defaults.insert(claude.clone(), work.clone());
        one.approved_accounts
            .insert(claude.clone(), BTreeSet::from([work.clone()]));
        one.approved_accounts.insert(codex.clone(), BTreeSet::new());
        two.approved_accounts
            .insert(claude.clone(), BTreeSet::from([personal.clone()]));

        let restored: ProjectSettings =
            serde_json::from_str(&serde_json::to_string(&one).unwrap()).unwrap();
        assert_eq!(one, restored);
        prefs.rename_agent_account(&work, "Team").unwrap();
        assert!(restored.account_allowed(&claude, &work));
        assert!(!restored.account_allowed(&claude, &personal));
        assert!(!restored.account_allowed(&codex, &work));
        assert!(two.account_allowed(&claude, &personal));
        assert!(!two.account_allowed(&claude, &work));
        assert!(two.account_allowed(&codex, "any"));
        prefs.remove_agent_account_by_id(&work).unwrap();
        let replacement = prefs.add_named_agent_account(&claude, "Team").unwrap();
        assert!(!restored.account_allowed(&claude, &replacement));
        assert_eq!(restored.account_defaults[&claude], work);
    }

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
    fn older_project_settings_drop_obsolete_keys_and_keep_the_rest() {
        for enabled in [true, false] {
            let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
            assert!(settings.auto_reload_workflows);
            settings.auto_reload_workflows = enabled;
            settings.sandbox_mode = ProjectSandboxMode::ReadOnly;
            settings.step_timeout_minutes = 55;
            settings.max_concurrent_runs = 3;
            settings.max_concurrent_subagents = Some(2);
            settings.max_parallel_steps = Some(4);
            settings.inherit_host_path = !enabled;
            settings.add_env_var("REGION", "west", false).unwrap();
            settings
                .add_env_var("API_TOKEN", "reference", true)
                .unwrap();
            settings.excluded_app_secrets.insert("excluded".into());
            settings
                .sources
                .first_settings_mut()
                .unwrap()
                .add_working_label = true;
            let mut second =
                crate::ProjectSource::new(factory_types::ProjectSourceId::new("other"), "other");
            second.settings.add_working_label = false;
            settings.sources.add(second).unwrap();

            let expected = serde_json::to_value(&settings).unwrap();
            let mut legacy = expected.clone();
            legacy["comment_with_run_summary"] = enabled.into();
            legacy["load_dotenv_local"] = enabled.into();
            legacy["max_loop_attempts"] = 1.into();
            legacy["require_approval_for_ci"] = enabled.into();

            let loaded: ProjectSettings = serde_json::from_value(legacy).unwrap();
            let saved = serde_json::to_value(loaded).unwrap();
            assert!(saved.get("comment_with_run_summary").is_none());
            assert!(saved.get("load_dotenv_local").is_none());
            assert!(saved.get("max_loop_attempts").is_none());
            assert!(saved.get("require_approval_for_ci").is_none());
            assert_eq!(saved, expected);
            assert_eq!(
                serde_json::from_value::<ProjectSettings>(saved).unwrap(),
                settings
            );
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

    /// Only a source whose issues have synced checks for new ones by itself, and not while its
    /// project is archived.
    #[test]
    fn a_project_checks_for_new_issues_by_itself_once_its_issues_have_synced() {
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        assert!(!settings.checks_issues_by_itself());
        settings
            .sources
            .first_settings_mut()
            .unwrap()
            .apply_sync_error("gh isn't on PATH");
        assert!(!settings.checks_issues_by_itself());
        settings
            .sources
            .first_settings_mut()
            .unwrap()
            .apply_sync_success(factory_types::WorkKind::Issue, 3, 1_700_000_000);
        assert!(settings.checks_issues_by_itself());
        // A sync that fails later tries again at the next check.
        settings
            .sources
            .first_settings_mut()
            .unwrap()
            .apply_sync_error("HTTP 502");
        assert!(settings.checks_issues_by_itself());

        settings.archived = true;
        assert!(!settings.checks_issues_by_itself());
    }

    /// How long ago a module's source synced is told from the time it's shown.
    #[test]
    fn a_sources_last_sync_is_told_from_the_time_its_shown() {
        let synced_at = 1_700_000_000;
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .sources
            .first_settings_mut()
            .unwrap()
            .apply_sync_success(factory_types::WorkKind::Issue, 3, synced_at);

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
    fn sample_api_gateway_matches_reference_project_settings_mockup() {
        let settings =
            ProjectSettings::for_project("api-gateway", "/workspace/api-gateway", "main");

        assert_eq!(settings.window_title(), "api-gateway — Project Settings");
        assert_eq!(settings.issue_source(), Some(IssueSourceKind::github()));
        assert_eq!(settings.github_repo, "acme/api-gateway");
        assert_eq!(settings.sign_in_summary(), "Your GitHub CLI (gh) sign-in");
        assert_eq!(
            settings.source_status_text(),
            "Connected · 14 open issues · synced 1 min ago"
        );
        assert_eq!(
            settings
                .intakes
                .iter()
                .map(|row| row.workflow_name.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("Fix issue"),
                Some("Docs refresh"),
                Some("Triage new issues")
            ]
        );
        assert_eq!(settings.max_concurrent_runs, 2);
        assert!(settings.auto_start_matching_work);
        assert!(settings.sources.first().unwrap().settings.add_working_label);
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
}
