//! Application preferences, provider account configuration, and validation logic.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_providers::{
    antigravity_cli::{
        ANTIGRAVITY_BINARY_NAME, ANTIGRAVITY_DEFAULT_CONFIG_DIR, ANTIGRAVITY_DEFAULT_MODEL,
        AntigravityCliDetails, AntigravityCliProbe,
    },
    claude_cli::{
        ClaudeCliDetails, ClaudeCliProbe, ClaudeModelOption, ClaudeUsageSummary, ClaudeUsageWindow,
    },
    claude_settings::{
        ClaudeSettingsError, ClaudeSpawnOptions, ClaudeSpawnPlan, ClaudeSpawnSettings,
        build_claude_spawn_plan,
    },
    codex_cli::{CODEX_BINARY_NAME, CodexCliDetails, CodexCliProbe},
    codex_settings::{
        CodexSettingsError, CodexSpawnOptions, CodexSpawnPlan, CodexSpawnSettings,
        build_codex_spawn_plan,
    },
};
use factory_secrets::SecretsSettings;

use crate::bruk_home::BrukHome;

/// Top-level toolbar tabs inside the macOS Preferences window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferencesTab {
    General,
    Appearance,
    #[default]
    Providers,
    Secrets,
    Machines,
    /// Was `extensions` before Extensions were renamed to Modules.
    #[serde(alias = "extensions")]
    Modules,
    Advanced,
}

impl PreferencesTab {
    pub const ALL: &'static [PreferencesTab] = &[
        Self::General,
        Self::Appearance,
        Self::Providers,
        Self::Secrets,
        Self::Machines,
        Self::Modules,
        Self::Advanced,
    ];

    /// Whether this tab exists in the current build (see `factory_flags`).
    pub fn is_available(self) -> bool {
        match self {
            Self::Machines => factory_flags::machines(),
            _ => true,
        }
    }

    /// The tabs to show, in toolbar order.
    pub fn available() -> impl Iterator<Item = PreferencesTab> {
        Self::ALL.iter().copied().filter(|tab| tab.is_available())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Providers => "Providers",
            Self::Secrets => "Secrets",
            Self::Machines => "Machines",
            Self::Modules => "Modules",
            Self::Advanced => "Advanced",
        }
    }
}

pub use factory_types::{
    AppearanceMode, AppearanceSettings, DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY,
    FontPreference, ProviderKind, SSH_AUTH_SOCK_ENV, format_dollars_cents, format_whole_or_cents,
};

/// Which main view opens by default when the application launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultLandingView {
    #[default]
    Dashboard,
    Inbox,
    Machines,
    Workspace,
}

impl DefaultLandingView {
    pub const ALL: &'static [DefaultLandingView] = &[
        Self::Dashboard,
        Self::Inbox,
        Self::Machines,
        Self::Workspace,
    ];

    /// Whether this view exists in the current build (see `factory_flags`).
    pub fn is_available(self) -> bool {
        match self {
            Self::Machines => factory_flags::machines(),
            _ => true,
        }
    }

    /// The landing views to offer, in picker order.
    pub fn available() -> impl Iterator<Item = DefaultLandingView> {
        Self::ALL.iter().copied().filter(|view| view.is_available())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Inbox => "Inbox",
            Self::Machines => "Machines",
            Self::Workspace => "Workspace",
        }
    }
}

/// Outcome of the most recent connectivity or credential check for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum ConnectionTestState {
    #[default]
    Untested,
    Works,
    Failed(String),
}

fn default_true() -> bool {
    true
}

/// Single-account CLI provider configuration (Claude, Codex, or Antigravity).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub display_name: String,
    pub email: String,
    pub plan: String,
    pub connected: bool,
    pub cli_binary: String,
    /// Optional user-specified path to the CLI binary when it is not on the default `PATH`.
    #[serde(default)]
    pub custom_cli_path: Option<String>,
    /// Whether the CLI executable was found on the system (`PATH` or `custom_cli_path`).
    #[serde(default = "default_true")]
    pub binary_found: bool,
    /// Whether this provider uses the user's existing system CLI login instead of an isolated config.
    #[serde(default)]
    pub uses_system_login: bool,
    pub config_dir: String,
    pub default_model: String,
    /// Model families unchecked in the Model Family Filter (e.g. `["Fable"]`).
    #[serde(default)]
    pub hidden_model_families: Vec<String>,
    /// Live model choices queried from the CLI (never persisted so upgrades stay fresh).
    #[serde(skip)]
    pub available_models: Vec<ClaudeModelOption>,
    /// Live plan usage/rate-limit windows queried from the CLI (never persisted).
    #[serde(skip)]
    pub usage: Option<ClaudeUsageSummary>,
    /// Optional non-fatal note if querying models/usage from the CLI returned a warning.
    #[serde(skip)]
    pub usage_warning: Option<String>,
    pub test_state: ConnectionTestState,
    pub used_by_projects: Vec<String>,
}

impl CliAccount {
    /// Compact subtitle displayed beneath the provider name in the account list.
    pub fn list_subtitle(&self) -> String {
        if !self.binary_found {
            return "CLI not found".to_owned();
        }
        if !self.connected {
            return "Not signed in".to_owned();
        }
        match (self.email.trim(), self.plan.trim()) {
            ("", "") => "Signed in".to_owned(),
            (email, "") => email.to_owned(),
            ("", plan) => plan.to_owned(),
            (email, plan) => format!("{email} · {plan}"),
        }
    }

    /// Subtitle displayed beneath the title in the detail header.
    pub fn header_subtitle(&self) -> String {
        if self.uses_system_login {
            format!("{} · System CLI login", self.provider.label())
        } else {
            format!("{} · CLI account", self.provider.label())
        }
    }

    /// Returns whether the given model family is enabled (visible) in the model selection view.
    pub fn is_model_family_visible(&self, family: &str) -> bool {
        !self
            .hidden_model_families
            .iter()
            .any(|hidden| hidden.eq_ignore_ascii_case(family))
    }

    /// Returns the distinct model families available for filtering, preserving CLI discovery order.
    pub fn available_model_families(&self) -> Vec<String> {
        let mut families = Vec::new();
        let mut push_unique = |family: String| {
            if !family.is_empty()
                && !families
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&family))
            {
                families.push(family);
            }
        };

        if !self.available_models.is_empty() {
            for model in &self.available_models {
                push_unique(model.family());
            }
        } else if self.provider == ProviderKind::Claude {
            for fallback in ["Opus", "Sonnet", "Haiku"] {
                push_unique(fallback.to_owned());
            }
        } else if self.provider == ProviderKind::Codex {
            for fallback in ["Codex", "o-series"] {
                push_unique(fallback.to_owned());
            }
        } else if self.provider == ProviderKind::Antigravity {
            for fallback in ["Neon", "Flash"] {
                push_unique(fallback.to_owned());
            }
        }

        // Ensure previously hidden families remain toggleable even before live models finish loading.
        for hidden in &self.hidden_model_families {
            push_unique(hidden.clone());
        }

        families
    }

    /// Returns only the CLI-reported models whose family is currently enabled by the filter.
    pub fn visible_available_models(&self) -> Vec<ClaudeModelOption> {
        self.available_models
            .iter()
            .filter(|model| self.is_model_family_visible(&model.family()))
            .cloned()
            .collect()
    }
}

/// General startup and workflow behavior preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub default_landing_view: DefaultLandingView,
    /// Where Bruk clones new projects. Empty means `<Bruk folder>/projects`, so the default
    /// follows whichever folder was chosen at setup.
    pub default_projects_dir: String,
    pub confirm_before_cancel: bool,
    pub notify_on_human_gate: bool,
    pub notify_on_run_failure: bool,
    pub auto_check_updates: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            default_landing_view: DefaultLandingView::Dashboard,
            default_projects_dir: String::new(),
            confirm_before_cancel: true,
            notify_on_human_gate: true,
            notify_on_run_failure: true,
            auto_check_updates: true,
        }
    }
}

impl GeneralSettings {
    /// The folder new projects are cloned into: the custom directory if one is set, otherwise
    /// `projects/` inside the Bruk folder.
    pub fn projects_dir(&self, home: &BrukHome) -> PathBuf {
        match self.default_projects_dir.trim() {
            "" => home.projects_dir(),
            custom => factory_types::expand_tilde(custom),
        }
    }

    /// Whether the default projects directory follows the Bruk folder (no custom directory set).
    pub fn projects_dir_follows_home(&self) -> bool {
        self.default_projects_dir.trim().is_empty()
    }
}

/// Built-in default for `default_projects_dir` before projects moved into the Bruk folder.
const LEGACY_DEFAULT_PROJECTS_DIR: &str = "~/src";

/// Compute machine execution preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachinesSettings {
    pub max_concurrent_runs: u32,
    pub heartbeat_interval_secs: u32,
    pub auto_reconnect_runners: bool,
    pub prefer_local_machine: bool,
}

impl Default for MachinesSettings {
    fn default() -> Self {
        Self {
            max_concurrent_runs: 3,
            heartbeat_interval_secs: 15,
            auto_reconnect_runners: true,
            prefer_local_machine: true,
        }
    }
}

/// One installed module listed in Preferences › Modules, which can be turned on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub enabled: bool,
}

/// Preferences › Modules: installed modules and tool integrations.
///
/// Preferences saved before the repository's MCP file became the only MCP source also hold an
/// `allow_project_mcp_servers` switch, which is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulesSettings {
    pub entries: Vec<ModuleEntry>,
    /// The MCP servers this user once added to every project, from before the repository's
    /// file became the only source. Never used, and never saved again: read only so the
    /// plaintext-secrets migration can drop any credential written in them.
    #[serde(default, rename = "mcp_servers", skip_serializing)]
    pub legacy_mcp_servers: Vec<crate::mcp::McpServerDef>,
}

impl Default for ModulesSettings {
    fn default() -> Self {
        Self::empty()
    }
}

impl ModulesSettings {
    /// Clean default with no mock modules installed.
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            legacy_mcp_servers: Vec::new(),
        }
    }

    /// Sample modules populated in Demo Mode.
    pub fn sample() -> Self {
        Self {
            legacy_mcp_servers: Vec::new(),
            entries: vec![
                ModuleEntry {
                    id: "github".to_owned(),
                    name: "GitHub Issues & Pull Requests".to_owned(),
                    description: "Sync issues, open draft PRs, and monitor CI checks.".to_owned(),
                    version: "1.2.0".to_owned(),
                    enabled: true,
                },
                ModuleEntry {
                    id: "itsaplan".to_owned(),
                    name: "itsaplan Issue Tracker".to_owned(),
                    description: "Pull project tasks and update issue status on run completion."
                        .to_owned(),
                    version: "0.9.4".to_owned(),
                    enabled: true,
                },
                ModuleEntry {
                    id: "git-worktrees".to_owned(),
                    name: "Isolated Git Worktrees".to_owned(),
                    description: "Run parallel agent workflows in clean per-run worktrees."
                        .to_owned(),
                    version: "1.0.0".to_owned(),
                    enabled: true,
                },
                ModuleEntry {
                    id: "mcp-bridge".to_owned(),
                    name: "Local MCP Tool Bridge".to_owned(),
                    description: "Expose local developer tools to agent steps over stdio."
                        .to_owned(),
                    version: "0.4.1".to_owned(),
                    enabled: false,
                },
            ],
        }
    }
}

/// Each agent's "Use the new agent module" switch: whether it runs through its agent module (the
/// module host in `factory-modules`) rather than its old CLI driver.
///
/// Only builds with the `agent_modules` flag read it, and every switch is off until it is turned
/// on, so an agent keeps its CLI driver until its module has been tested side by side with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModuleSettings {
    /// Agents whose switch is on, by id (`"claude"`, `"codex"`, `"antigravity"`).
    pub use_module: BTreeSet<String>,
    /// What the last check of each agent's module found, by id, so the agent's row can say
    /// whether it's ready before its module has been asked again.
    pub last_checks: BTreeMap<String, AgentModuleCheck>,
}

impl AgentModuleSettings {
    /// Whether `agent`'s switch is on.
    pub fn is_on(&self, agent: &str) -> bool {
        self.use_module.contains(agent)
    }

    /// Turns `agent`'s switch on or off.
    pub fn set(&mut self, agent: &str, on: bool) {
        if on {
            self.use_module.insert(agent.to_owned());
        } else {
            self.use_module.remove(agent);
        }
    }

    /// What the last check of `agent`'s module found, if it has been checked.
    pub fn last_check(&self, agent: &str) -> Option<&AgentModuleCheck> {
        self.last_checks.get(agent)
    }

    /// Keeps what a check of `agent`'s module found. Returns whether it differs from the last one.
    pub fn record_check(&mut self, agent: &str, check: AgentModuleCheck) -> bool {
        if self.last_checks.get(agent) == Some(&check) {
            return false;
        }
        self.last_checks.insert(agent.to_owned(), check);
        true
    }
}

/// What a check of an agent's module found: whether the agent is installed and signed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentModuleCheck {
    NotInstalled,
    Installing,
    /// Installing failed and no version is left that runs.
    InstallFailed {
        message: String,
    },
    SignedOut {
        version: String,
    },
    /// Installed, but the module couldn't tell whether the agent is signed in.
    SignInUnknown {
        version: String,
    },
    Ready {
        version: String,
        #[serde(default)]
        account: Option<String>,
        #[serde(default)]
        plan: Option<String>,
    },
    /// The module couldn't be asked, or its answer was an error.
    CheckFailed {
        message: String,
    },
}

impl AgentModuleCheck {
    /// Installed and signed in.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// The agent's subtitle in the account list, like [`CliAccount::list_subtitle`].
    pub fn list_subtitle(&self) -> String {
        match self {
            Self::NotInstalled => "Not installed".to_owned(),
            Self::Installing => "Installing\u{2026}".to_owned(),
            Self::InstallFailed { .. } => "Install failed".to_owned(),
            Self::SignedOut { .. } => "Not signed in".to_owned(),
            Self::SignInUnknown { .. } => "Sign-in unknown".to_owned(),
            Self::CheckFailed { .. } => "Couldn\u{2019}t check".to_owned(),
            Self::Ready { account, plan, .. } => {
                let account = account.as_deref().map(str::trim).unwrap_or_default();
                let plan = plan.as_deref().map(str::trim).unwrap_or_default();
                match (account, plan) {
                    ("", "") => "Signed in".to_owned(),
                    (account, "") => account.to_owned(),
                    ("", plan) => plan.to_owned(),
                    (account, plan) => format!("{account} · {plan}"),
                }
            }
        }
    }
}

/// Advanced storage, logging, and diagnostic settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedSettings {
    pub verbose_step_logs: bool,
    pub keep_worktrees_on_failure: bool,
    pub log_retention_days: u32,
    /// SSH agent socket handed to every agent as `SSH_AUTH_SOCK`, for when the one Bruk
    /// inherits is missing or points at the wrong agent (1Password, Secretive, gpg-agent).
    /// Empty means agents inherit whatever Bruk detected.
    #[serde(default)]
    pub ssh_auth_sock: String,
}

impl Default for AdvancedSettings {
    fn default() -> Self {
        Self {
            verbose_step_logs: false,
            keep_worktrees_on_failure: true,
            log_retention_days: 30,
            ssh_auth_sock: String::new(),
        }
    }
}

/// A well-known SSH agent and where it puts its socket on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshAgentPreset {
    pub id: &'static str,
    pub label: &'static str,
    /// Socket path, written with `~` so it reads the same for every user.
    pub socket_path: &'static str,
}

impl SshAgentPreset {
    /// Whether the agent's socket exists on this machine.
    pub fn is_installed(&self) -> bool {
        factory_types::expand_tilde(self.socket_path).exists()
    }
}

/// SSH agents offered as quick picks for [`AdvancedSettings::ssh_auth_sock`].
pub const SSH_AGENT_PRESETS: &[SshAgentPreset] = &[
    SshAgentPreset {
        id: "1password",
        label: "1Password",
        socket_path: "~/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock",
    },
    SshAgentPreset {
        id: "secretive",
        label: "Secretive",
        socket_path: "~/Library/Containers/com.maxgoedjen.Secretive.SecretAgent/Data/socket.ssh",
    },
];

/// The SSH agent socket Bruk inherited from its own environment, if any.
pub fn detected_ssh_auth_sock() -> Option<String> {
    std::env::var(SSH_AUTH_SOCK_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

impl AdvancedSettings {
    /// The configured SSH agent socket with `~` expanded, or `None` to inherit the detected one.
    pub fn ssh_auth_sock_override(&self) -> Option<String> {
        match self.ssh_auth_sock.trim() {
            "" => None,
            custom => Some(
                factory_types::expand_tilde(custom)
                    .to_string_lossy()
                    .into_owned(),
            ),
        }
    }

    /// Adds the configured `SSH_AUTH_SOCK` to an agent's environment. A value the project
    /// already sets is kept, so a per-project socket still wins.
    pub fn apply_agent_env(&self, env: &mut std::collections::BTreeMap<String, String>) {
        if let Some(sock) = self.ssh_auth_sock_override() {
            env.entry(SSH_AUTH_SOCK_ENV.to_owned()).or_insert(sock);
        }
    }
}

/// Validation and lookup errors returned when mutating [`AppPreferences`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PreferencesError {
    #[error("model identifier cannot be empty")]
    EmptyModel,
    #[error("provider account '{0}' was not found")]
    ProviderNotFound(String),
}

/// Current persisted preferences schema version.
///
/// - Version 2 separates real user preferences from Demo Mode fixtures; older
///   pre-Demo-Mode rows (`schema_version < 2`) were pre-seeded with mock provider
///   accounts and modules and are automatically cleaned on load.
/// - Version 3 makes the Codex CLI provider opt-in (`Option<CliAccount>`); v2
///   rows that only carried the default unconnected Codex placeholder are cleared
///   automatically while preserving Claude and all other settings.
pub const PREFERENCES_SCHEMA_VERSION: u32 = 4;

/// Complete persisted application preferences aggregate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPreferences {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub demo_mode: bool,
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub claude: CliAccount,
    #[serde(default)]
    pub claude_spawn_settings: ClaudeSpawnSettings,
    #[serde(default)]
    pub codex: Option<CliAccount>,
    #[serde(default)]
    pub codex_spawn_settings: CodexSpawnSettings,
    /// The Antigravity CLI (`agy`), registered on request like Codex.
    #[serde(default)]
    pub antigravity: Option<CliAccount>,
    #[serde(default)]
    pub secrets: SecretsSettings,
    pub machines: MachinesSettings,
    /// Saved as `extensions` before Extensions were renamed to Modules.
    #[serde(alias = "extensions")]
    pub modules: ModulesSettings,
    pub advanced: AdvancedSettings,
    /// Which agents run through their agent module (see [`AppPreferences::uses_agent_module`]).
    #[serde(default)]
    pub agent_modules: AgentModuleSettings,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self::empty()
    }
}

impl AppPreferences {
    /// Clean initial preferences with no fake accounts, keys, or demo data.
    pub fn empty() -> Self {
        Self {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            demo_mode: false,
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            claude: CliAccount {
                id: "claude".to_owned(),
                provider: ProviderKind::Claude,
                display_name: "Claude".to_owned(),
                email: String::new(),
                plan: String::new(),
                connected: false,
                cli_binary: "claude".to_owned(),
                custom_cli_path: None,
                binary_found: false,
                uses_system_login: true,
                config_dir: "~/.claude".to_owned(),
                default_model: "claude-sonnet-4-6".to_owned(),
                hidden_model_families: Vec::new(),
                available_models: Vec::new(),
                usage: None,
                usage_warning: None,
                test_state: ConnectionTestState::Untested,
                used_by_projects: Vec::new(),
            },
            claude_spawn_settings: ClaudeSpawnSettings::default(),
            codex: None,
            codex_spawn_settings: CodexSpawnSettings::default(),
            antigravity: None,
            secrets: SecretsSettings::default(),
            machines: MachinesSettings::default(),
            modules: ModulesSettings::empty(),
            advanced: AdvancedSettings::default(),
            agent_modules: AgentModuleSettings::default(),
        }
    }

    /// Sample preferences pre-populated to match the reference macOS Preferences design in Demo Mode.
    pub fn sample() -> Self {
        Self {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            demo_mode: false,
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            claude: CliAccount {
                id: "claude".to_owned(),
                provider: ProviderKind::Claude,
                display_name: "Claude".to_owned(),
                email: "jonathan@garbee.me".to_owned(),
                plan: "Max".to_owned(),
                connected: true,
                cli_binary: "claude".to_owned(),
                custom_cli_path: None,
                binary_found: true,
                uses_system_login: true,
                config_dir: "~/.claude".to_owned(),
                default_model: "claude-sonnet-4-6".to_owned(),
                hidden_model_families: Vec::new(),
                available_models: vec![
                    ClaudeModelOption {
                        value: "opus".to_owned(),
                        resolved_model: "claude-opus-5-5".to_owned(),
                        display_name: "Opus 5.5".to_owned(),
                        description: "For complex work and everyday tasks".to_owned(),
                    },
                    ClaudeModelOption {
                        value: "fable".to_owned(),
                        resolved_model: "claude-fable-5-2".to_owned(),
                        display_name: "Fable 5.2".to_owned(),
                        description: "For your toughest challenges".to_owned(),
                    },
                    ClaudeModelOption {
                        value: "sonnet".to_owned(),
                        resolved_model: "claude-sonnet-5-5".to_owned(),
                        display_name: "Sonnet 5.5".to_owned(),
                        description: "Most efficient for simpler tasks".to_owned(),
                    },
                    ClaudeModelOption {
                        value: "haiku".to_owned(),
                        resolved_model: "claude-haiku-5-5".to_owned(),
                        display_name: "Haiku 5.5".to_owned(),
                        description: "Fastest for quick answers".to_owned(),
                    },
                ],
                usage: Some(ClaudeUsageSummary {
                    rate_limits_available: true,
                    windows: vec![
                        ClaudeUsageWindow {
                            label: "Current session (5h)".to_owned(),
                            used_percent: 18,
                            remaining_percent: 82,
                            resets_at: Some("2026-11-23T00:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                        ClaudeUsageWindow {
                            label: "Weekly (all models)".to_owned(),
                            used_percent: 9,
                            remaining_percent: 91,
                            resets_at: Some("2026-11-29T20:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                    ],
                    extra_usage_note: None,
                }),
                usage_warning: None,
                test_state: ConnectionTestState::Works,
                used_by_projects: vec![
                    "api-gateway".to_owned(),
                    "marketing-site".to_owned(),
                    "mobile-app".to_owned(),
                ],
            },
            claude_spawn_settings: ClaudeSpawnSettings::default(),
            codex: Some(CliAccount {
                id: "codex".to_owned(),
                provider: ProviderKind::Codex,
                display_name: "Codex".to_owned(),
                email: "jonathan@garbee.me".to_owned(),
                plan: "Pro".to_owned(),
                connected: true,
                cli_binary: "codex".to_owned(),
                custom_cli_path: None,
                binary_found: true,
                uses_system_login: true,
                config_dir: "~/.codex".to_owned(),
                default_model: "gpt-5.3-codex".to_owned(),
                hidden_model_families: Vec::new(),
                available_models: vec![
                    ClaudeModelOption {
                        value: "gpt-6.2-sol".to_owned(),
                        resolved_model: "gpt-6.2-sol".to_owned(),
                        display_name: "GPT-6.2-Sol".to_owned(),
                        description: "Fast, go-to model for coding and everyday work.".to_owned(),
                    },
                    ClaudeModelOption {
                        value: "gpt-6.2-astra".to_owned(),
                        resolved_model: "gpt-6.2-astra".to_owned(),
                        display_name: "GPT-6.2-Astra".to_owned(),
                        description: "Most capable model for complex coding and professional work."
                            .to_owned(),
                    },
                    ClaudeModelOption {
                        value: "gpt-6.1-terra".to_owned(),
                        resolved_model: "gpt-6.1-terra".to_owned(),
                        display_name: "GPT-6.1 Terra".to_owned(),
                        description: "Efficient model for visual understanding and computer use."
                            .to_owned(),
                    },
                    ClaudeModelOption {
                        value: "gpt-6-luna".to_owned(),
                        resolved_model: "gpt-6-luna".to_owned(),
                        display_name: "GPT-6-Luna".to_owned(),
                        description: "Fast and affordable model for easier tasks.".to_owned(),
                    },
                ],
                usage: Some(ClaudeUsageSummary {
                    rate_limits_available: true,
                    windows: vec![
                        ClaudeUsageWindow {
                            label: "Current session (5h)".to_owned(),
                            used_percent: 12,
                            remaining_percent: 88,
                            resets_at: Some("2026-11-23T01:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                        ClaudeUsageWindow {
                            label: "Weekly (all models)".to_owned(),
                            used_percent: 6,
                            remaining_percent: 94,
                            resets_at: Some("2026-11-29T00:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                    ],
                    extra_usage_note: None,
                }),
                usage_warning: None,
                test_state: ConnectionTestState::Works,
                used_by_projects: vec!["api-gateway".to_owned(), "mobile-app".to_owned()],
            }),
            codex_spawn_settings: CodexSpawnSettings::default(),
            antigravity: Some(CliAccount {
                id: "antigravity".to_owned(),
                provider: ProviderKind::Antigravity,
                display_name: "Antigravity".to_owned(),
                email: String::new(),
                plan: String::new(),
                connected: true,
                cli_binary: "agy".to_owned(),
                custom_cli_path: None,
                binary_found: true,
                uses_system_login: true,
                config_dir: ANTIGRAVITY_DEFAULT_CONFIG_DIR.to_owned(),
                default_model: ANTIGRAVITY_DEFAULT_MODEL.to_owned(),
                hidden_model_families: Vec::new(),
                available_models: vec![
                    ClaudeModelOption {
                        value: "gemini-4-neon-medium".to_owned(),
                        resolved_model: "gemini-4-neon-medium".to_owned(),
                        display_name: "Gemini 4 Neon (Medium)".to_owned(),
                        description: String::new(),
                    },
                    ClaudeModelOption {
                        value: "gemini-3.8-flash-medium".to_owned(),
                        resolved_model: "gemini-3.8-flash-medium".to_owned(),
                        display_name: "Gemini 3.8 Flash (Medium)".to_owned(),
                        description: String::new(),
                    },
                ],
                usage: Some(ClaudeUsageSummary {
                    rate_limits_available: true,
                    windows: vec![
                        ClaudeUsageWindow {
                            label: "5-hour (Gemini Models)".to_owned(),
                            used_percent: 22,
                            remaining_percent: 78,
                            resets_at: Some("2026-11-23T02:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                        ClaudeUsageWindow {
                            label: "Weekly (Gemini Models)".to_owned(),
                            used_percent: 8,
                            remaining_percent: 92,
                            resets_at: Some("2026-11-30T12:00:00+00:00".to_owned()),
                            severity: "normal".to_owned(),
                        },
                    ],
                    extra_usage_note: None,
                }),
                usage_warning: None,
                test_state: ConnectionTestState::Works,
                used_by_projects: vec!["marketing-site".to_owned()],
            }),
            secrets: SecretsSettings::default(),
            machines: MachinesSettings::default(),
            modules: ModulesSettings::sample(),
            advanced: AdvancedSettings::default(),
            agent_modules: AgentModuleSettings::default(),
        }
    }

    /// Migrates older persisted preferences schemas to [`PREFERENCES_SCHEMA_VERSION`].
    ///
    /// - `< 2`: clears legacy pre-Demo-Mode sample providers and modules while
    ///   preserving general/appearance settings.
    /// - `2`: clears the previously always-seeded unconnected Codex CLI placeholder
    ///   now that Codex is an opt-in registered provider.
    ///
    /// Returns `true` if a migration was applied.
    pub fn migrate_legacy_sample_defaults(&mut self) -> bool {
        if self.schema_version >= PREFERENCES_SCHEMA_VERSION {
            return false;
        }
        if self.schema_version < 2 {
            let clean = Self::empty();
            self.claude = clean.claude;
            self.codex = clean.codex;
            self.modules = clean.modules;
        } else if self.schema_version < 3
            && self
                .codex
                .as_ref()
                .is_some_and(|codex| !codex.connected && codex.used_by_projects.is_empty())
        {
            self.codex = None;
        }
        if self.schema_version < 4
            && self.general.default_projects_dir.trim() == LEGACY_DEFAULT_PROJECTS_DIR
        {
            // The untouched old default moves into the Bruk folder; a directory the user
            // picked themselves is kept.
            self.general.default_projects_dir.clear();
        }
        self.schema_version = PREFERENCES_SCHEMA_VERSION;
        true
    }

    /// Whether `provider` runs through its agent module instead of its CLI driver: the build has the
    /// `agent_modules` flag, and the agent's "Use the new agent module" switch is on. Callers also
    /// need the module host to provide the agent; otherwise the CLI driver stays in use.
    pub fn uses_agent_module(&self, provider: ProviderKind) -> bool {
        factory_flags::agent_modules() && self.agent_modules.is_on(provider.slug())
    }

    /// `account`'s subtitle in the account lists: what its module's last check found when the
    /// agent runs through its module, and what its CLI's last probe found otherwise.
    pub fn agent_list_subtitle(&self, account: &CliAccount) -> String {
        if !self.uses_agent_module(account.provider) {
            return account.list_subtitle();
        }
        self.agent_modules
            .last_check(account.provider.slug())
            .map_or_else(
                || "Not checked yet".to_owned(),
                AgentModuleCheck::list_subtitle,
            )
    }

    /// Puts the models an agent's module reported in its pickers, in place of the ones its CLI
    /// listed. Like the CLI's, they aren't saved.
    pub fn set_agent_module_models(
        &mut self,
        provider: ProviderKind,
        models: Vec<ClaudeModelOption>,
    ) {
        let account = match provider {
            ProviderKind::Claude => Some(&mut self.claude),
            ProviderKind::Codex => self.codex.as_mut(),
            ProviderKind::Antigravity => self.antigravity.as_mut(),
        };
        if let Some(account) = account {
            account.available_models = models;
        }
    }

    /// Looks up a registered CLI account by id (`"claude"`, `"codex"` or `"antigravity"`).
    pub fn cli_account(&self, id: &str) -> Option<&CliAccount> {
        if self.claude.id == id {
            Some(&self.claude)
        } else if let Some(codex) = &self.codex
            && codex.id == id
        {
            Some(codex)
        } else if let Some(antigravity) = &self.antigravity
            && antigravity.id == id
        {
            Some(antigravity)
        } else {
            None
        }
    }

    fn cli_account_mut(&mut self, id: &str) -> Option<&mut CliAccount> {
        if self.claude.id == id {
            Some(&mut self.claude)
        } else if let Some(codex) = self.codex.as_mut().filter(|c| c.id == id) {
            Some(codex)
        } else {
            self.antigravity.as_mut().filter(|a| a.id == id)
        }
    }

    /// The registered account of a CLI provider, if any.
    pub fn cli_account_for(&self, provider: ProviderKind) -> Option<&CliAccount> {
        match provider {
            ProviderKind::Claude => Some(&self.claude),
            ProviderKind::Codex => self.codex.as_ref(),
            ProviderKind::Antigravity => self.antigravity.as_ref(),
        }
    }

    /// Registers the Antigravity CLI provider account with the requested binary and default
    /// model.
    pub fn add_antigravity_account(
        &mut self,
        cli_binary: &str,
        default_model: &str,
    ) -> Result<String, PreferencesError> {
        let binary = cli_binary.trim();
        let is_default_binary =
            binary.is_empty() || binary == "agy" || binary == ANTIGRAVITY_BINARY_NAME;
        let model = default_model.trim();
        self.antigravity = Some(CliAccount {
            id: "antigravity".to_owned(),
            provider: ProviderKind::Antigravity,
            display_name: "Antigravity".to_owned(),
            email: String::new(),
            plan: String::new(),
            connected: false,
            cli_binary: if is_default_binary {
                "agy".to_owned()
            } else {
                binary.to_owned()
            },
            custom_cli_path: (!is_default_binary).then(|| binary.to_owned()),
            binary_found: false,
            uses_system_login: true,
            config_dir: ANTIGRAVITY_DEFAULT_CONFIG_DIR.to_owned(),
            default_model: if model.is_empty() {
                ANTIGRAVITY_DEFAULT_MODEL.to_owned()
            } else {
                model.to_owned()
            },
            hidden_model_families: Vec::new(),
            available_models: Vec::new(),
            usage: None,
            usage_warning: None,
            test_state: ConnectionTestState::Untested,
            used_by_projects: Vec::new(),
        });
        Ok("antigravity".to_owned())
    }

    /// Unregisters the Antigravity CLI provider account. Returns the next provider id to select.
    pub fn remove_antigravity_account(&mut self) -> Result<String, PreferencesError> {
        if self.antigravity.take().is_none() {
            return Err(PreferencesError::ProviderNotFound("antigravity".to_owned()));
        }
        Ok(self.claude.id.clone())
    }

    /// Sets or clears the optional custom binary path override for the Antigravity CLI.
    ///
    /// Empty or whitespace-only input clears the override and reverts to default `PATH` lookup.
    pub fn set_antigravity_custom_path(&mut self, custom_path: Option<&str>) {
        let Some(antigravity) = &mut self.antigravity else {
            return;
        };
        antigravity.custom_cli_path = custom_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }

    /// Applies the outcome of probing the local `agy` CLI onto `self.antigravity` (if
    /// registered). A signed-in probe also carries the model list.
    pub fn apply_antigravity_probe(&mut self, probe: &AntigravityCliProbe, explicit_test: bool) {
        let Some(account) = &mut self.antigravity else {
            return;
        };
        account.uses_system_login = true;
        let clear_live = |account: &mut CliAccount| {
            account.email.clear();
            account.plan.clear();
            account.available_models.clear();
            account.usage = None;
            account.usage_warning = None;
        };
        match probe {
            AntigravityCliProbe::Authenticated {
                binary_path,
                models,
                config_dir,
            } => {
                account.binary_found = true;
                account.connected = true;
                account.cli_binary = binary_path.display().to_string();
                account.config_dir = config_dir.clone();
                if !models.is_empty() {
                    account.available_models = models.clone();
                }
                account.test_state = ConnectionTestState::Works;
            }
            AntigravityCliProbe::NotAuthenticated {
                binary_path,
                config_dir,
            } => {
                clear_live(account);
                account.binary_found = true;
                account.connected = false;
                account.cli_binary = binary_path.display().to_string();
                account.config_dir = config_dir.clone();
                account.test_state = if explicit_test {
                    ConnectionTestState::Failed("Sign in to the Antigravity CLI first".to_owned())
                } else {
                    ConnectionTestState::Untested
                };
            }
            AntigravityCliProbe::BinaryNotFound { error } => {
                clear_live(account);
                account.binary_found = false;
                account.connected = false;
                account.cli_binary = account
                    .custom_cli_path
                    .clone()
                    .unwrap_or_else(|| "agy".to_owned());
                account.config_dir = ANTIGRAVITY_DEFAULT_CONFIG_DIR.to_owned();
                account.test_state = ConnectionTestState::Failed(error.short_status());
            }
            AntigravityCliProbe::ProbeFailed {
                binary_path,
                message,
            } => {
                clear_live(account);
                account.binary_found = true;
                account.connected = false;
                account.cli_binary = binary_path.display().to_string();
                account.test_state = ConnectionTestState::Failed(message.clone());
            }
        }
    }

    /// Applies live model options fetched from the Antigravity CLI.
    pub fn apply_antigravity_details(&mut self, details: AntigravityCliDetails) {
        let Some(account) = &mut self.antigravity else {
            return;
        };
        if !details.models.is_empty() {
            account.available_models = details.models;
        }
        if details.usage.is_some() {
            account.usage = details.usage;
        }
        account.usage_warning = details.warning;
    }

    /// Toggles visibility of an Antigravity model family (e.g. `"Flash"`) in the model picker.
    ///
    /// Returns `true` if the family is now visible (checked), or `false` if hidden (unchecked).
    pub fn toggle_antigravity_model_family(&mut self, family: &str) -> bool {
        let Some(account) = &mut self.antigravity else {
            return true;
        };
        toggle_account_model_family(account, family)
    }

    /// The `agy` binary turns spawn: the custom path, else the probed binary, else `agy`.
    pub fn antigravity_binary(&self) -> Option<String> {
        let account = self.antigravity.as_ref()?;
        Some(
            account
                .custom_cli_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| Some(account.cli_binary.trim()).filter(|s| !s.is_empty()))
                .unwrap_or("agy")
                .to_owned(),
        )
    }

    /// Registers the Codex CLI provider account with the requested binary and default model.
    pub fn add_codex_account(
        &mut self,
        cli_binary: &str,
        default_model: &str,
    ) -> Result<String, PreferencesError> {
        let binary = cli_binary.trim();
        let is_default_binary =
            binary.is_empty() || binary == "codex" || binary == CODEX_BINARY_NAME;
        let cli_binary = if is_default_binary {
            "codex".to_owned()
        } else {
            binary.to_owned()
        };
        let custom_cli_path = if is_default_binary {
            None
        } else {
            Some(binary.to_owned())
        };
        let model = default_model.trim();
        let default_model = if model.is_empty() {
            "gpt-5.3-codex".to_owned()
        } else {
            model.to_owned()
        };

        self.codex = Some(CliAccount {
            id: "codex".to_owned(),
            provider: ProviderKind::Codex,
            display_name: "Codex".to_owned(),
            email: String::new(),
            plan: String::new(),
            connected: false,
            cli_binary,
            custom_cli_path,
            binary_found: false,
            uses_system_login: true,
            config_dir: "~/.codex".to_owned(),
            default_model,
            hidden_model_families: Vec::new(),
            available_models: Vec::new(),
            usage: None,
            usage_warning: None,
            test_state: ConnectionTestState::Untested,
            used_by_projects: Vec::new(),
        });
        Ok("codex".to_owned())
    }

    /// Unregisters the Codex CLI provider account. Returns the next provider id to select.
    pub fn remove_codex_account(&mut self) -> Result<String, PreferencesError> {
        if self.codex.take().is_none() {
            return Err(PreferencesError::ProviderNotFound("codex".to_owned()));
        }
        Ok(self.claude.id.clone())
    }

    /// Updates the default model for a CLI account.
    pub fn update_provider_model(&mut self, id: &str, model: &str) -> Result<(), PreferencesError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(PreferencesError::EmptyModel);
        }
        let account = self
            .cli_account_mut(id)
            .ok_or_else(|| PreferencesError::ProviderNotFound(id.to_owned()))?;
        account.default_model = model.to_owned();
        Ok(())
    }

    /// Runs a lightweight local check for the specified provider account.
    pub fn test_provider(&mut self, id: &str) -> Result<ConnectionTestState, PreferencesError> {
        if self.claude.id == id {
            self.claude.test_state = if self.claude.connected {
                ConnectionTestState::Works
            } else {
                ConnectionTestState::Failed("Sign in to the Claude CLI first".to_owned())
            };
            return Ok(self.claude.test_state.clone());
        }
        if let Some(account) = self.cli_account_mut(id) {
            account.test_state = if account.connected {
                ConnectionTestState::Works
            } else {
                ConnectionTestState::Failed(format!(
                    "Sign in to the {} CLI first",
                    account.provider.label()
                ))
            };
            return Ok(account.test_state.clone());
        }
        Err(PreferencesError::ProviderNotFound(id.to_owned()))
    }

    /// Connects or disconnects a registered CLI provider account (`"claude"`, `"codex"` or
    /// `"antigravity"`).
    pub fn set_cli_connected(&mut self, id: &str, connected: bool) -> Result<(), PreferencesError> {
        let Some(account) = self.cli_account_mut(id) else {
            return Err(PreferencesError::ProviderNotFound(id.to_owned()));
        };
        account.connected = connected;
        account.test_state = if connected {
            ConnectionTestState::Works
        } else {
            ConnectionTestState::Untested
        };
        Ok(())
    }

    /// Sets or clears the optional custom binary path override for the Claude CLI.
    ///
    /// Empty or whitespace-only input clears the override and reverts to default `PATH` lookup.
    pub fn set_claude_custom_path(&mut self, custom_path: Option<&str>) {
        let normalized = custom_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.claude.custom_cli_path = normalized;
    }

    /// Applies the outcome of probing the local `claude` CLI onto `self.claude`.
    pub fn apply_claude_probe(&mut self, probe: &ClaudeCliProbe, explicit_test: bool) {
        self.claude.uses_system_login = true;
        match probe {
            ClaudeCliProbe::Authenticated {
                binary_path,
                email,
                plan,
                config_dir,
                ..
            } => {
                self.claude.binary_found = true;
                self.claude.connected = true;
                self.claude.cli_binary = binary_path.display().to_string();
                self.claude.email = email.clone();
                self.claude.plan = plan.clone();
                self.claude.config_dir = config_dir.clone();
                self.claude.test_state = ConnectionTestState::Works;
            }
            ClaudeCliProbe::NotAuthenticated {
                binary_path,
                config_dir,
            } => {
                self.claude.binary_found = true;
                self.claude.connected = false;
                self.claude.cli_binary = binary_path.display().to_string();
                self.claude.email.clear();
                self.claude.plan.clear();
                self.claude.available_models.clear();
                self.claude.usage = None;
                self.claude.usage_warning = None;
                self.claude.config_dir = config_dir.clone();
                self.claude.test_state = if explicit_test {
                    ConnectionTestState::Failed("Sign in to the Claude CLI first".to_owned())
                } else {
                    ConnectionTestState::Untested
                };
            }
            ClaudeCliProbe::BinaryNotFound { error } => {
                self.claude.binary_found = false;
                self.claude.connected = false;
                self.claude.cli_binary = self
                    .claude
                    .custom_cli_path
                    .clone()
                    .unwrap_or_else(|| "claude".to_owned());
                self.claude.email.clear();
                self.claude.plan.clear();
                self.claude.available_models.clear();
                self.claude.usage = None;
                self.claude.usage_warning = None;
                self.claude.config_dir = "~/.claude".to_owned();
                self.claude.test_state = ConnectionTestState::Failed(error.short_status());
            }
            ClaudeCliProbe::ProbeFailed {
                binary_path,
                message,
            } => {
                self.claude.binary_found = true;
                self.claude.connected = false;
                self.claude.cli_binary = binary_path.display().to_string();
                self.claude.email.clear();
                self.claude.plan.clear();
                self.claude.available_models.clear();
                self.claude.usage = None;
                self.claude.usage_warning = None;
                self.claude.test_state = ConnectionTestState::Failed(message.clone());
            }
        }
    }

    /// Applies live model options and usage limits fetched from the Claude CLI.
    pub fn apply_claude_details(&mut self, details: ClaudeCliDetails) {
        if !details.models.is_empty() {
            self.claude.available_models = details.models;
        }
        if details.usage.is_some() {
            self.claude.usage = details.usage;
        }
        self.claude.usage_warning = details.warning;
    }

    /// Toggles visibility of a Claude model family (e.g. `"Fable"`) in the model selection view.
    ///
    /// Returns `true` if the family is now visible (checked), or `false` if hidden (unchecked).
    pub fn toggle_claude_model_family(&mut self, family: &str) -> bool {
        toggle_account_model_family(&mut self.claude, family)
    }

    /// Builds a resolved [`ClaudeSpawnPlan`] using this account's binary, default model,
    /// and all custom [`ClaudeSpawnSettings`] configured in Preferences.
    pub fn build_claude_spawn_plan(
        &self,
        options: &ClaudeSpawnOptions,
    ) -> Result<ClaudeSpawnPlan, ClaudeSettingsError> {
        let binary = self
            .claude
            .custom_cli_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let b = self.claude.cli_binary.trim();
                if b.is_empty() { "claude" } else { b }
            });
        build_claude_spawn_plan(
            binary,
            Some(self.claude.default_model.as_str()),
            &self.claude_spawn_settings,
            options,
        )
    }

    /// Sets or clears the optional custom binary path override for the Codex CLI.
    ///
    /// Empty or whitespace-only input clears the override and reverts to default `PATH` lookup.
    pub fn set_codex_custom_path(&mut self, custom_path: Option<&str>) {
        let Some(codex) = &mut self.codex else {
            return;
        };
        let normalized = custom_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        codex.custom_cli_path = normalized;
    }

    /// Applies the outcome of probing the local `codex` CLI onto `self.codex` (if registered).
    pub fn apply_codex_probe(&mut self, probe: &CodexCliProbe, explicit_test: bool) {
        let Some(codex) = &mut self.codex else {
            return;
        };
        codex.uses_system_login = true;
        match probe {
            CodexCliProbe::Authenticated {
                binary_path,
                email,
                plan,
                config_dir,
                ..
            } => {
                codex.binary_found = true;
                codex.connected = true;
                codex.cli_binary = binary_path.display().to_string();
                codex.email = email.clone();
                codex.plan = plan.clone();
                codex.config_dir = config_dir.clone();
                codex.test_state = ConnectionTestState::Works;
            }
            CodexCliProbe::NotAuthenticated {
                binary_path,
                config_dir,
            } => {
                codex.binary_found = true;
                codex.connected = false;
                codex.cli_binary = binary_path.display().to_string();
                codex.email.clear();
                codex.plan.clear();
                codex.available_models.clear();
                codex.usage = None;
                codex.usage_warning = None;
                codex.config_dir = config_dir.clone();
                codex.test_state = if explicit_test {
                    ConnectionTestState::Failed("Sign in to the Codex CLI first".to_owned())
                } else {
                    ConnectionTestState::Untested
                };
            }
            CodexCliProbe::BinaryNotFound { error } => {
                codex.binary_found = false;
                codex.connected = false;
                codex.cli_binary = codex
                    .custom_cli_path
                    .clone()
                    .unwrap_or_else(|| "codex".to_owned());
                codex.email.clear();
                codex.plan.clear();
                codex.available_models.clear();
                codex.usage = None;
                codex.usage_warning = None;
                codex.config_dir = "~/.codex".to_owned();
                codex.test_state = ConnectionTestState::Failed(error.short_status());
            }
            CodexCliProbe::ProbeFailed {
                binary_path,
                message,
            } => {
                codex.binary_found = true;
                codex.connected = false;
                codex.cli_binary = binary_path.display().to_string();
                codex.email.clear();
                codex.plan.clear();
                codex.available_models.clear();
                codex.usage = None;
                codex.usage_warning = None;
                codex.test_state = ConnectionTestState::Failed(message.clone());
            }
        }
    }

    /// Applies live model options and usage limits fetched from the Codex CLI.
    pub fn apply_codex_details(&mut self, details: CodexCliDetails) {
        let Some(codex) = &mut self.codex else {
            return;
        };
        if !details.models.is_empty() {
            codex.available_models = details.models;
        }
        if details.usage.is_some() {
            codex.usage = details.usage;
        }
        codex.usage_warning = details.warning;
    }

    /// Toggles visibility of a Codex model family (e.g. `"Luna"`) in the model selection view.
    ///
    /// Returns `true` if the family is now visible (checked), or `false` if hidden (unchecked).
    pub fn toggle_codex_model_family(&mut self, family: &str) -> bool {
        let Some(codex) = &mut self.codex else {
            return true;
        };
        toggle_account_model_family(codex, family)
    }

    /// Builds a resolved [`CodexSpawnPlan`] using the Codex account's binary, default model,
    /// and all custom [`CodexSpawnSettings`] configured in Preferences.
    pub fn build_codex_spawn_plan(
        &self,
        options: &CodexSpawnOptions,
    ) -> Result<CodexSpawnPlan, CodexSettingsError> {
        let binary = self
            .codex
            .as_ref()
            .and_then(|c| c.custom_cli_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.codex
                    .as_ref()
                    .map(|c| c.cli_binary.trim())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("codex");
        let default_model = self.codex.as_ref().map(|c| c.default_model.as_str());
        build_codex_spawn_plan(binary, default_model, &self.codex_spawn_settings, options)
    }

    /// Toggles a module entry by id.
    pub fn toggle_module(&mut self, id: &str) {
        if let Some(entry) = self.modules.entries.iter_mut().find(|e| e.id == id) {
            entry.enabled = !entry.enabled;
        }
    }
}

fn toggle_account_model_family(account: &mut CliAccount, family: &str) -> bool {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return true;
    }
    if let Some(idx) = account
        .hidden_model_families
        .iter()
        .position(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        account.hidden_model_families.remove(idx);
        true
    } else {
        account.hidden_model_families.push(trimmed.to_owned());
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_module_switches_are_off_by_default_and_follow_the_build_flag() {
        let mut json = serde_json::to_value(AppPreferences::sample()).unwrap();
        json.as_object_mut().unwrap().remove("agent_modules");
        let mut prefs: AppPreferences = serde_json::from_value(json).unwrap();
        assert!(prefs.agent_modules.use_module.is_empty());
        assert!(!prefs.uses_agent_module(ProviderKind::Codex));

        prefs.agent_modules.set("codex", true);
        assert!(prefs.agent_modules.is_on("codex"));
        assert_eq!(
            prefs.uses_agent_module(ProviderKind::Codex),
            factory_flags::agent_modules()
        );
        assert!(!prefs.uses_agent_module(ProviderKind::Claude));

        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert!(saved.agent_modules.is_on("codex"));
        prefs.agent_modules.set("codex", false);
        assert!(!prefs.agent_modules.is_on("codex"));
    }

    #[test]
    fn agent_module_checks_are_kept_and_say_whether_they_changed() {
        // Preferences saved before checks were kept have none.
        let mut json = serde_json::to_value(AppPreferences::sample()).unwrap();
        json["agent_modules"]
            .as_object_mut()
            .unwrap()
            .remove("last_checks");
        let mut prefs: AppPreferences = serde_json::from_value(json).unwrap();
        assert!(prefs.agent_modules.last_check("claude").is_none());

        let ready = AgentModuleCheck::Ready {
            version: "1.2.0".to_owned(),
            account: Some("me@example.com".to_owned()),
            plan: Some("Max".to_owned()),
        };
        assert!(prefs.agent_modules.record_check("claude", ready.clone()));
        assert!(!prefs.agent_modules.record_check("claude", ready.clone()));
        assert!(ready.is_ready());

        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(saved.agent_modules.last_check("claude"), Some(&ready));

        assert!(prefs.agent_modules.record_check(
            "claude",
            AgentModuleCheck::SignedOut {
                version: "1.2.0".to_owned()
            }
        ));
        assert!(!prefs.agent_modules.last_check("claude").unwrap().is_ready());
    }

    #[test]
    fn agent_module_checks_have_list_subtitles() {
        let ready = |account: Option<&str>, plan: Option<&str>| AgentModuleCheck::Ready {
            version: "1.2.0".to_owned(),
            account: account.map(str::to_owned),
            plan: plan.map(str::to_owned),
        };
        assert_eq!(
            ready(Some("me@example.com"), Some("Max")).list_subtitle(),
            "me@example.com · Max"
        );
        assert_eq!(
            ready(Some("me@example.com"), None).list_subtitle(),
            "me@example.com"
        );
        assert_eq!(ready(None, Some("Max")).list_subtitle(), "Max");
        assert_eq!(ready(None, Some("  ")).list_subtitle(), "Signed in");
        assert_eq!(
            AgentModuleCheck::NotInstalled.list_subtitle(),
            "Not installed"
        );
        assert_eq!(
            AgentModuleCheck::SignedOut {
                version: "1.2.0".to_owned()
            }
            .list_subtitle(),
            "Not signed in"
        );
        assert_eq!(
            AgentModuleCheck::CheckFailed {
                message: "the module panicked".to_owned()
            }
            .list_subtitle(),
            "Couldn\u{2019}t check"
        );
    }

    #[test]
    fn module_backed_agents_take_their_list_subtitle_from_their_module() {
        let mut prefs = AppPreferences::sample();
        let cli_subtitle = prefs.claude.list_subtitle();
        assert_eq!(prefs.agent_list_subtitle(&prefs.claude), cli_subtitle);

        prefs.agent_modules.set("claude", true);
        prefs
            .agent_modules
            .record_check("claude", AgentModuleCheck::NotInstalled);
        let expected = if factory_flags::agent_modules() {
            "Not installed".to_owned()
        } else {
            cli_subtitle
        };
        assert_eq!(prefs.agent_list_subtitle(&prefs.claude), expected);
    }

    #[test]
    fn preferences_saved_before_the_modules_rename_still_load() {
        let prefs = AppPreferences::sample();
        let mut json = serde_json::to_value(&prefs).unwrap();
        let object = json.as_object_mut().unwrap();
        let modules = object.remove("modules").expect("saved under the new key");
        object.insert("extensions".to_owned(), modules);

        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.modules, prefs.modules);
        assert_eq!(loaded.modules.entries.len(), 4);

        assert_eq!(
            serde_json::from_str::<PreferencesTab>(r#""extensions""#).unwrap(),
            PreferencesTab::Modules
        );
        assert_eq!(
            serde_json::to_string(&PreferencesTab::Modules).unwrap(),
            r#""modules""#
        );
    }

    #[test]
    fn preferences_saved_with_bruks_own_mcp_servers_load_and_save_without_them() {
        let mut json = serde_json::to_value(AppPreferences::sample()).unwrap();
        let modules = json["modules"].as_object_mut().unwrap();
        modules.insert("allow_project_mcp_servers".to_owned(), false.into());
        modules.insert(
            "mcp_servers".to_owned(),
            serde_json::json!([{
                "name": "mine",
                "transport": {"type": "stdio", "command": "npx", "env": {"TOKEN": "inline"}}
            }]),
        );

        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.modules.legacy_mcp_servers.len(), 1);
        assert_eq!(loaded.modules.legacy_mcp_servers[0].name, "mine");

        let saved = serde_json::to_value(&loaded).unwrap();
        let modules = saved["modules"].as_object().unwrap();
        assert!(!modules.contains_key("mcp_servers"));
        assert!(!modules.contains_key("allow_project_mcp_servers"));
    }

    #[test]
    fn sample_preferences_match_reference_providers() {
        let prefs = AppPreferences::sample();
        assert_eq!(prefs.claude.list_subtitle(), "jonathan@garbee.me · Max");
        assert_eq!(
            prefs.codex.as_ref().unwrap().list_subtitle(),
            "jonathan@garbee.me · Pro"
        );
    }

    #[test]
    fn preferences_saved_with_openrouter_keys_still_load() {
        // Bruk used to keep OpenRouter keys in preferences; rows saved then must still load.
        let mut json = serde_json::to_value(AppPreferences::empty()).unwrap();
        let object = json.as_object_mut().unwrap();
        object.insert(
            "openrouter_keys".to_owned(),
            serde_json::json!([{
                "id": "openrouter-1",
                "name": "Personal",
                "secret_id": "5f2c8e1a-0000-4000-8000-000000000001",
                "key_prefix": "sk-or-",
                "key_last4": "3f9a",
                "monthly_cap_cents": 2500,
                "monthly_used_cents": 0,
                "cap_note": "",
                "default_model": "openrouter/auto",
                "is_default": true,
                "used_by_projects": [],
                "test_state": { "state": "works" }
            }]),
        );
        object.insert("next_key_seq".to_owned(), serde_json::json!(2));

        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        assert_eq!(loaded, AppPreferences::empty());
    }

    #[test]
    fn update_provider_model_targets_cli_accounts_only() {
        let mut prefs = AppPreferences::sample();
        prefs
            .update_provider_model("claude", "claude-opus-5-5")
            .unwrap();
        assert_eq!(prefs.claude.default_model, "claude-opus-5-5");
        assert_eq!(
            prefs.update_provider_model("claude", "  "),
            Err(PreferencesError::EmptyModel)
        );
        assert_eq!(
            prefs.update_provider_model("openrouter-acme", "openrouter/auto"),
            Err(PreferencesError::ProviderNotFound(
                "openrouter-acme".to_owned()
            ))
        );
    }

    #[test]
    fn claude_probe_updates_account_status_and_custom_path() {
        use std::path::PathBuf;

        use factory_providers::claude_cli::ClaudeBinaryError;

        let mut prefs = AppPreferences::empty();
        assert!(!prefs.claude.binary_found);
        assert_eq!(prefs.claude.list_subtitle(), "CLI not found");

        prefs.apply_claude_probe(
            &ClaudeCliProbe::Authenticated {
                binary_path: PathBuf::from("/Users/dev/.local/bin/claude"),
                email: "dev@example.com".to_owned(),
                plan: "Max 5x".to_owned(),
                auth_method: "claude.ai".to_owned(),
                config_dir: "/Users/dev/.claude".to_owned(),
            },
            false,
        );
        assert!(prefs.claude.connected);
        assert!(prefs.claude.binary_found);
        assert!(prefs.claude.uses_system_login);
        assert_eq!(prefs.claude.cli_binary, "/Users/dev/.local/bin/claude");
        assert_eq!(prefs.claude.config_dir, "/Users/dev/.claude");
        assert_eq!(prefs.claude.list_subtitle(), "dev@example.com · Max 5x");
        assert_eq!(prefs.claude.test_state, ConnectionTestState::Works);

        prefs.apply_claude_probe(
            &ClaudeCliProbe::NotAuthenticated {
                binary_path: PathBuf::from("/Users/dev/.local/bin/claude"),
                config_dir: "/Users/dev/.claude".to_owned(),
            },
            false,
        );
        assert!(!prefs.claude.connected);
        assert!(prefs.claude.binary_found);
        assert_eq!(prefs.claude.list_subtitle(), "Not signed in");
        assert_eq!(prefs.claude.test_state, ConnectionTestState::Untested);

        prefs.set_claude_custom_path(Some("  /opt/claude/bin/claude  "));
        assert_eq!(
            prefs.claude.custom_cli_path.as_deref(),
            Some("/opt/claude/bin/claude")
        );
        prefs.apply_claude_probe(
            &ClaudeCliProbe::BinaryNotFound {
                error: ClaudeBinaryError::CustomPathNotFound(PathBuf::from(
                    "/opt/claude/bin/claude",
                )),
            },
            false,
        );
        assert!(!prefs.claude.binary_found);
        assert!(!prefs.claude.connected);
        assert_eq!(prefs.claude.list_subtitle(), "CLI not found");
        assert_eq!(
            prefs.claude.test_state,
            ConnectionTestState::Failed("Custom path not found".to_owned())
        );

        prefs.set_claude_custom_path(Some("   "));
        assert_eq!(prefs.claude.custom_cli_path, None);
    }

    #[test]
    fn deserializes_legacy_cli_account_without_new_claude_fields() {
        let legacy_json = r#"{
            "id": "claude",
            "provider": "claude",
            "display_name": "Claude",
            "email": "",
            "plan": "",
            "connected": false,
            "cli_binary": "claude",
            "config_dir": "~/.claude",
            "default_model": "claude-sonnet-4-6",
            "test_state": {"state": "untested"},
            "used_by_projects": []
        }"#;
        let account: CliAccount = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(account.custom_cli_path, None);
        assert!(account.binary_found);
        assert!(!account.uses_system_login);
        assert!(account.hidden_model_families.is_empty());
    }

    #[test]
    fn model_family_filter_hides_and_restores_matching_models() {
        let mut prefs = AppPreferences::sample();
        assert_eq!(
            prefs.claude.available_model_families(),
            vec!["Opus", "Fable", "Sonnet", "Haiku"]
        );
        assert_eq!(prefs.claude.visible_available_models().len(), 4);

        // Uncheck Fable.
        assert!(!prefs.toggle_claude_model_family("Fable"));
        assert!(!prefs.claude.is_model_family_visible("fable"));
        let visible = prefs.claude.visible_available_models();
        assert_eq!(visible.len(), 3);
        assert!(visible.iter().all(|m| m.family() != "Fable"));

        // Re-check Fable (case-insensitive).
        assert!(prefs.toggle_claude_model_family("fable"));
        assert!(prefs.claude.is_model_family_visible("Fable"));
        assert_eq!(prefs.claude.visible_available_models().len(), 4);
    }

    #[test]
    fn codex_account_is_unregistered_by_default_and_supports_add_and_remove() {
        let mut prefs = AppPreferences::empty();
        assert!(prefs.codex.is_none());
        assert!(prefs.cli_account("codex").is_none());
        assert_eq!(
            prefs.test_provider("codex"),
            Err(PreferencesError::ProviderNotFound("codex".to_owned()))
        );

        let id = prefs.add_codex_account("", "").unwrap();
        assert_eq!(id, "codex");
        let codex = prefs.cli_account("codex").unwrap();
        assert_eq!(codex.cli_binary, "codex");
        assert_eq!(codex.default_model, "gpt-5.3-codex");
        assert!(!codex.connected);

        let next = prefs.remove_codex_account().unwrap();
        assert_eq!(next, "claude");
        assert!(prefs.codex.is_none());
        assert!(prefs.cli_account("codex").is_none());
    }

    #[test]
    fn antigravity_account_is_opt_in_and_tracks_probe_state() {
        use std::path::PathBuf;

        use factory_providers::antigravity_cli::AntigravityBinaryError;

        let mut prefs = AppPreferences::empty();
        assert!(prefs.antigravity.is_none());
        assert!(prefs.cli_account_for(ProviderKind::Antigravity).is_none());

        assert_eq!(
            prefs.add_antigravity_account("", "").unwrap(),
            "antigravity"
        );
        let account = prefs.cli_account("antigravity").unwrap();
        assert_eq!(account.cli_binary, "agy");
        assert_eq!(account.default_model, ANTIGRAVITY_DEFAULT_MODEL);
        assert!(account.custom_cli_path.is_none());

        prefs.apply_antigravity_probe(
            &AntigravityCliProbe::Authenticated {
                binary_path: PathBuf::from("/opt/homebrew/bin/agy"),
                models: vec![
                    ClaudeModelOption {
                        value: "gemini-4-neon-high".to_owned(),
                        resolved_model: "gemini-4-neon-high".to_owned(),
                        display_name: "Gemini 4 Neon (High)".to_owned(),
                        description: String::new(),
                    },
                    ClaudeModelOption {
                        value: "gemini-3.8-flash-low".to_owned(),
                        resolved_model: "gemini-3.8-flash-low".to_owned(),
                        display_name: "Gemini 3.8 Flash (Low)".to_owned(),
                        description: String::new(),
                    },
                ],
                config_dir: "~/.gemini".to_owned(),
            },
            false,
        );
        let account = prefs.antigravity.as_ref().unwrap();
        assert!(account.connected);
        assert_eq!(account.list_subtitle(), "Signed in");
        assert_eq!(account.available_model_families(), vec!["Neon", "Flash"]);
        assert!(!prefs.toggle_antigravity_model_family("Flash"));
        assert_eq!(
            prefs
                .antigravity
                .as_ref()
                .unwrap()
                .visible_available_models()
                .len(),
            1
        );

        prefs
            .update_provider_model("antigravity", "gemini-3.8-flash-low")
            .unwrap();
        assert_eq!(
            prefs.antigravity.as_ref().unwrap().default_model,
            "gemini-3.8-flash-low"
        );
        assert_eq!(
            prefs.antigravity_binary().as_deref(),
            Some("/opt/homebrew/bin/agy")
        );

        prefs.set_antigravity_custom_path(Some("/opt/agy/agy"));
        prefs.apply_antigravity_probe(
            &AntigravityCliProbe::BinaryNotFound {
                error: AntigravityBinaryError::CustomPathNotFound(PathBuf::from("/opt/agy/agy")),
            },
            true,
        );
        let account = prefs.antigravity.as_ref().unwrap();
        assert!(!account.connected);
        assert_eq!(account.cli_binary, "/opt/agy/agy");
        assert!(account.available_models.is_empty());
        assert_eq!(
            prefs.test_provider("antigravity").unwrap(),
            ConnectionTestState::Failed("Sign in to the Antigravity CLI first".to_owned())
        );

        assert_eq!(prefs.remove_antigravity_account().unwrap(), "claude");
        assert!(prefs.antigravity.is_none());
    }

    #[test]
    fn codex_probe_and_model_family_filter_update_account_state() {
        use std::path::PathBuf;

        use factory_providers::codex_cli::CodexBinaryError;

        let mut prefs = AppPreferences::empty();
        prefs.add_codex_account("", "").unwrap();
        prefs.apply_codex_probe(
            &CodexCliProbe::Authenticated {
                binary_path: PathBuf::from("/Users/dev/.local/bin/codex"),
                email: "dev@example.com".to_owned(),
                plan: "Pro Lite".to_owned(),
                auth_method: "chatgpt".to_owned(),
                config_dir: "/Users/dev/.codex".to_owned(),
            },
            false,
        );
        let codex = prefs.codex.as_ref().unwrap();
        assert!(codex.connected);
        assert!(codex.binary_found);
        assert!(codex.uses_system_login);
        assert_eq!(codex.list_subtitle(), "dev@example.com · Pro Lite");
        assert_eq!(codex.test_state, ConnectionTestState::Works);

        prefs.apply_codex_details(CodexCliDetails {
            models: vec![
                ClaudeModelOption {
                    value: "gpt-6.2-sol".to_owned(),
                    resolved_model: "gpt-6.2-sol".to_owned(),
                    display_name: "GPT-6.2-Sol".to_owned(),
                    description: "Fast go-to".to_owned(),
                },
                ClaudeModelOption {
                    value: "gpt-6-luna".to_owned(),
                    resolved_model: "gpt-6-luna".to_owned(),
                    display_name: "GPT-6-Luna".to_owned(),
                    description: "Affordable".to_owned(),
                },
            ],
            usage: Some(ClaudeUsageSummary {
                rate_limits_available: true,
                windows: vec![ClaudeUsageWindow {
                    label: "Weekly (all models)".to_owned(),
                    used_percent: 10,
                    remaining_percent: 90,
                    resets_at: Some("2026-11-29T00:00:00+00:00".to_owned()),
                    severity: "normal".to_owned(),
                }],
                extra_usage_note: None,
            }),
            warning: None,
        });

        let codex = prefs.codex.as_ref().unwrap();
        assert_eq!(codex.available_model_families(), vec!["Sol", "Luna"]);
        assert_eq!(codex.visible_available_models().len(), 2);

        assert!(!prefs.toggle_codex_model_family("Luna"));
        let visible = prefs.codex.as_ref().unwrap().visible_available_models();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].value, "gpt-6.2-sol");

        assert!(prefs.toggle_codex_model_family("luna"));
        assert_eq!(
            prefs
                .codex
                .as_ref()
                .unwrap()
                .visible_available_models()
                .len(),
            2
        );

        prefs.set_codex_custom_path(Some("/opt/codex/bin/codex"));
        prefs.apply_codex_probe(
            &CodexCliProbe::BinaryNotFound {
                error: CodexBinaryError::CustomPathNotFound(PathBuf::from("/opt/codex/bin/codex")),
            },
            false,
        );
        let codex = prefs.codex.as_ref().unwrap();
        assert!(!codex.binary_found);
        assert!(!codex.connected);
        assert!(codex.available_models.is_empty());
        assert!(codex.usage.is_none());
    }

    #[test]
    fn font_preferences_default_to_atkinson_and_deserialize_legacy_rows() {
        let defaults = AppearanceSettings::default();
        assert_eq!(defaults.ui_font, FontPreference::Default);
        assert_eq!(defaults.mono_font, FontPreference::Default);
        assert_eq!(defaults.ui_font.resolve_ui(), Some(DEFAULT_UI_FONT_FAMILY));
        assert_eq!(
            defaults.mono_font.resolve_mono(),
            Some(DEFAULT_MONO_FONT_FAMILY)
        );

        assert_eq!(FontPreference::System.resolve_ui(), None);
        assert_eq!(FontPreference::System.resolve_mono(), None);
        assert_eq!(
            FontPreference::Custom("  Inter  ".to_owned()).resolve_ui(),
            Some("Inter")
        );
        assert_eq!(
            FontPreference::Custom("   ".to_owned()).resolve_mono(),
            Some(DEFAULT_MONO_FONT_FAMILY)
        );

        let legacy_json = r#"{"mode":"dark","compact_sidebar":true,"monospace_font_size":13}"#;
        let parsed: AppearanceSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.mode, AppearanceMode::Dark);
        assert!(parsed.compact_sidebar);
        assert_eq!(parsed.monospace_font_size, 13);
        assert_eq!(parsed.ui_font, FontPreference::Default);
        assert_eq!(parsed.mono_font, FontPreference::Default);
    }

    #[test]
    fn ssh_auth_sock_preference_is_added_to_agent_env_without_overriding_projects() {
        let legacy_json = r#"{"verbose_step_logs":true,"keep_worktrees_on_failure":false,"log_retention_days":14}"#;
        let parsed: AdvancedSettings = serde_json::from_str(legacy_json).unwrap();
        assert!(parsed.ssh_auth_sock.is_empty());
        assert_eq!(parsed.ssh_auth_sock_override(), None);

        let mut env = std::collections::BTreeMap::new();
        parsed.apply_agent_env(&mut env);
        assert!(
            env.is_empty(),
            "unset preference leaves the inherited socket alone"
        );

        let settings = AdvancedSettings {
            ssh_auth_sock: "  /tmp/agent.sock  ".to_owned(),
            ..AdvancedSettings::default()
        };
        settings.apply_agent_env(&mut env);
        assert_eq!(
            env.get(SSH_AUTH_SOCK_ENV).map(String::as_str),
            Some("/tmp/agent.sock")
        );

        let mut project_env = std::collections::BTreeMap::from([(
            SSH_AUTH_SOCK_ENV.to_owned(),
            "/project/agent.sock".to_owned(),
        )]);
        settings.apply_agent_env(&mut project_env);
        assert_eq!(
            project_env.get(SSH_AUTH_SOCK_ENV).map(String::as_str),
            Some("/project/agent.sock")
        );

        let tilde = AdvancedSettings {
            ssh_auth_sock: "~/.ssh/agent.sock".to_owned(),
            ..AdvancedSettings::default()
        };
        let expanded = tilde.ssh_auth_sock_override().unwrap();
        assert!(!expanded.starts_with('~'));
        assert!(expanded.ends_with("/.ssh/agent.sock"));
    }

    #[test]
    fn ssh_agent_presets_have_unique_ids_and_home_relative_paths() {
        let mut ids: Vec<_> = SSH_AGENT_PRESETS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SSH_AGENT_PRESETS.len());
        for preset in SSH_AGENT_PRESETS {
            assert!(preset.socket_path.starts_with("~/"), "{}", preset.id);
            let settings = AdvancedSettings {
                ssh_auth_sock: preset.socket_path.to_owned(),
                ..AdvancedSettings::default()
            };
            assert!(!settings.ssh_auth_sock_override().unwrap().starts_with('~'));
        }
    }
}
