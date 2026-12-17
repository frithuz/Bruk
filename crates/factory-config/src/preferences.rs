//! Application preferences, provider account configuration, and validation logic.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_module_api::{
    agent::{AccountRef, LoginOwnership},
    settings::SelectChoice,
};
use factory_secrets::SecretsSettings;

use crate::bruk_home::BrukHome;

/// Built-in sections of the Preferences sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferencesTab {
    #[default]
    General,
    Appearance,
    Providers,
    Secrets,
    Machines,
    /// Was `extensions` before Extensions were renamed to Modules.
    #[serde(alias = "extensions")]
    Modules,
    Telemetry,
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
        Self::Telemetry,
        Self::Advanced,
    ];

    /// Whether this tab exists in the current build (see `factory_flags`).
    pub fn is_available(self) -> bool {
        match self {
            Self::Machines => factory_flags::machines(),
            _ => true,
        }
    }

    /// The sections to show, in sidebar order.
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
            Self::Telemetry => "Telemetry",
            Self::Advanced => "Advanced",
        }
    }
}

pub use factory_types::{
    AgentProviderId, AppearanceMode, AppearanceSettings, ClaudeModelOption,
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, FontPreference, ProviderLabel,
    SSH_AUTH_SOCK_ENV, format_dollars_cents, format_whole_or_cents,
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

/// One login for an installed agent. The id identifies the account within this profile.
/// Never derive a directory, a secret key or a saved reference from the editable display name.
///
/// Preferences saved while agents ran through their CLIs carry more about each one (its binary,
/// login and default model); those fields are no longer read, and go when preferences are next
/// saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAccount {
    pub id: String,
    pub provider: AgentProviderId,
    pub display_name: String,
    /// Last reported sign-in ownership. Unknown or stale checks never authorize automation.
    #[serde(default)]
    pub login_ownership: LoginOwnership,
    /// The models the agent's module listed at its last check, as the agent's sessions offer them,
    /// for the agent's pickers and Validate. Saved with the account, so they're there at launch
    /// before the module is asked again; each check replaces them (BRUK-138).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_models: Vec<ClaudeModelOption>,
    /// The reasoning effort levels the agent's module listed at its last check, as the agent's
    /// sessions write them, for the agent's pickers. Saved like the models.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_efforts: Vec<SelectChoice>,
    #[serde(default)]
    pub used_by_projects: Vec<String>,
}

impl AgentAccount {
    pub fn automatic_eligible(&self) -> bool {
        self.login_ownership == LoginOwnership::Managed
    }

    /// The original single account is also its provider's original settings and secret namespace.
    fn original(provider: AgentProviderId) -> Self {
        Self {
            id: provider.as_str().to_owned(),
            ..Self::new(provider)
        }
    }

    pub fn new(provider: AgentProviderId) -> Self {
        Self {
            id: format!("{}:{}", provider.as_str(), uuid::Uuid::new_v4().simple()),
            display_name: provider.label(),
            login_ownership: LoginOwnership::Unknown,
            provider,
            available_models: Vec::new(),
            available_efforts: Vec::new(),
            used_by_projects: Vec::new(),
        }
    }
}

/// Effort levels by value and name, for the sample agents.
fn sample_efforts(levels: &[(&str, &str)]) -> Vec<SelectChoice> {
    levels
        .iter()
        .map(|(value, label)| SelectChoice::new(*value, *label))
        .collect()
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
    /// How many subagents an agent step or a chat turn runs at once, unless its workflow or
    /// project says otherwise (see [`crate::subagents`]).
    #[serde(default = "default_subagents_at_once")]
    pub max_concurrent_subagents: u32,
    /// How many steps of a run run at once in its parallel blocks' lanes, unless its workflow or
    /// project says otherwise (see [`crate::parallel_steps`], BRUK-175).
    #[serde(default = "default_parallel_steps")]
    pub max_parallel_steps: u32,
}

fn default_subagents_at_once() -> u32 {
    crate::DEFAULT_SUBAGENTS_AT_ONCE
}

fn default_parallel_steps() -> u32 {
    crate::DEFAULT_PARALLEL_STEPS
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
            max_concurrent_subagents: crate::DEFAULT_SUBAGENTS_AT_ONCE,
            max_parallel_steps: crate::DEFAULT_PARALLEL_STEPS,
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

/// What Preferences kept under Modules before the module host took modules over.
///
/// Which modules are on, and their settings, live in `bruk.db` with the module host
/// (`factory-modules`), which lists the modules it loaded in Settings › Modules. Preferences
/// saved before that also hold a list of sample modules (`entries`), which is ignored, and those
/// saved before the repository's MCP file became the only MCP source an
/// `allow_project_mcp_servers` switch, which is ignored too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulesSettings {
    /// The MCP servers this user once added to every project, from before the repository's
    /// file became the only source. Never used, and never saved again: read only so the
    /// plaintext-secrets migration can drop any credential written in them.
    #[serde(default, rename = "mcp_servers", skip_serializing)]
    pub legacy_mcp_servers: Vec<crate::mcp::McpServerDef>,
}

impl ModulesSettings {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// What Bruk keeps about the agents' modules between launches.
///
/// Preferences saved while agents could still run through their CLIs also carry each agent's
/// "Use the new agent module" switch (`use_module`); it's no longer read, and goes when
/// preferences are next saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModuleSettings {
    /// What the last check of each agent's module found, by id, so the agent's row can say
    /// whether it's ready before its module has been asked again.
    pub last_checks: BTreeMap<String, AgentModuleCheck>,
    /// Set by the first launch after agents moved from their CLIs to their modules (preferences
    /// older than schema version 5), until the Inbox › Setup item that says what the move means
    /// is fixed or dismissed.
    pub move_notice_pending: bool,
    /// Sign-outs a session found that a check couldn't settle, by agent id: the check said signed
    /// in, but its module couldn't ask the agent's provider whether the login works (Claude
    /// through Amazon Bedrock or Google Vertex AI). The agent's last check stays signed out until
    /// people try the step or chat again, sign in again or a check finds the login changed, and
    /// each keeps what that check found, which comes back then.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub kept_sign_outs: BTreeMap<String, AgentModuleCheck>,
    /// Agents whose module is to delete the secrets it keeps for them (Claude's API key) as soon
    /// as it loads, by id: they were removed, or Settings were reset, while their module was
    /// turned off or hadn't loaded yet.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_forgets: BTreeSet<String>,
    /// Removed accounts can leave private logins behind until Reset Bruk.
    /// Retain just their opaque IDs, never the labels or login details.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub retired_accounts: BTreeSet<String>,
}

impl AgentModuleSettings {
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
        /// Why it needs signing in, when the module says more than that it isn't signed in
        /// (`"Claude signs in with Amazon Bedrock, but its AWS region isn't set: …"`), for the
        /// banners of the runs and chats it holds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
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

    /// The version the check found installed, when it says.
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::SignedOut { version, .. }
            | Self::SignInUnknown { version }
            | Self::Ready { version, .. } => Some(version),
            Self::NotInstalled
            | Self::Installing
            | Self::InstallFailed { .. }
            | Self::CheckFailed { .. } => None,
        }
    }

    /// The agent's subtitle in the account lists.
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

/// Age is measured in whole 24-hour periods from run completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRetention {
    pub days: u32,
    pub keep_forever: bool,
}

impl Default for ArtifactRetention {
    fn default() -> Self {
        Self {
            days: 90,
            keep_forever: false,
        }
    }
}

/// Advanced storage, logging, and diagnostic settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedSettings {
    pub keep_worktrees_on_failure: bool,
    pub log_retention_days: u32,
    #[serde(default)]
    pub artifact_retention: ArtifactRetention,
    /// SSH agent socket handed to every agent as `SSH_AUTH_SOCK`, for when the one Bruk
    /// inherits is missing or points at the wrong agent (1Password, Secretive, gpg-agent).
    /// Empty means agents inherit whatever Bruk detected.
    #[serde(default)]
    pub ssh_auth_sock: String,
}

impl Default for AdvancedSettings {
    fn default() -> Self {
        Self {
            keep_worktrees_on_failure: true,
            log_retention_days: 30,
            artifact_retention: ArtifactRetention::default(),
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
    #[error("provider account '{0}' was not found")]
    ProviderNotFound(String),
    #[error("Enter a name for this account.")]
    BlankAccountName,
    #[error("{0} already has an account with this name.")]
    DuplicateAccountName(String),
}

/// Current persisted preferences schema version.
///
/// - Version 2 separates real user preferences from Demo Mode fixtures; older
///   pre-Demo-Mode rows (`schema_version < 2`) were pre-seeded with mock provider
///   accounts and modules and are automatically cleaned on load.
/// - Version 3 makes Codex opt-in (`Option<AgentAccount>`); v2 rows that only carried the
///   default Codex placeholder are cleared automatically while preserving Claude and all other
///   settings.
/// - Version 4 moves the untouched old default projects folder into the Bruk folder.
/// - Version 5 runs every agent through its agent module instead of its CLI, and every agent,
///   Claude included, is added on request; older rows keep the agents they had and get the
///   Inbox › Setup item that says what that means ([`AgentModuleSettings::move_notice_pending`]).
/// - Version 6 keeps an explicit default account id per provider. Existing ids stay in place
///   so that sessions, Keychain items and agent directories continue to resolve.
pub const PREFERENCES_SCHEMA_VERSION: u32 = 6;

/// Complete persisted application preferences aggregate.
///
/// Loaded through [`SavedPreferences`], which also reads what older versions saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedPreferences")]
pub struct AppPreferences {
    pub schema_version: u32,
    pub demo_mode: bool,
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    /// Accounts in the order they were added.
    agents: Vec<AgentAccount>,
    /// Keep deleted default ids unresolved until the user chooses a replacement.
    agent_defaults: BTreeMap<AgentProviderId, String>,
    pub secrets: SecretsSettings,
    pub machines: MachinesSettings,
    pub modules: ModulesSettings,
    pub advanced: AdvancedSettings,
    /// What Bruk keeps about the agents' modules between launches.
    pub agent_modules: AgentModuleSettings,
}

/// [`AppPreferences`] as this version or an older one saved them.
///
/// Preferences saved before version 5 also carry the Claude and Codex CLIs' spawn settings
/// (`claude_spawn_settings`, `codex_spawn_settings`); they're no longer read, and go when
/// preferences are next saved.
#[derive(Deserialize)]
struct SavedPreferences {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    demo_mode: bool,
    general: GeneralSettings,
    appearance: AppearanceSettings,
    #[serde(default)]
    agents: Vec<AgentAccount>,
    #[serde(default)]
    agent_defaults: BTreeMap<AgentProviderId, String>,
    /// Where Claude, Codex and Antigravity were saved, each under a key of its own, before
    /// agents were listed by id. Read in that order, ahead of [`SavedPreferences::agents`], and
    /// saved in the list from then on. Preferences saved before agents were added on request
    /// always have Claude.
    #[serde(default)]
    claude: Option<AgentAccount>,
    #[serde(default)]
    codex: Option<AgentAccount>,
    #[serde(default)]
    antigravity: Option<AgentAccount>,
    #[serde(default)]
    secrets: SecretsSettings,
    machines: MachinesSettings,
    /// Saved as `extensions` before Extensions were renamed to Modules.
    #[serde(alias = "extensions")]
    modules: ModulesSettings,
    advanced: AdvancedSettings,
    #[serde(default)]
    agent_modules: AgentModuleSettings,
}

impl From<SavedPreferences> for AppPreferences {
    fn from(saved: SavedPreferences) -> Self {
        let mut prefs = Self {
            schema_version: saved.schema_version,
            demo_mode: saved.demo_mode,
            general: saved.general,
            appearance: saved.appearance,
            agents: Vec::new(),
            agent_defaults: saved.agent_defaults,
            secrets: saved.secrets,
            machines: saved.machines,
            modules: saved.modules,
            advanced: saved.advanced,
            agent_modules: saved.agent_modules,
        };
        let legacy = [saved.claude, saved.codex, saved.antigravity];
        let migrate = saved.schema_version < 6 || legacy.iter().any(Option::is_some);
        for account in legacy.into_iter().flatten().chain(saved.agents) {
            if prefs.agent_account(&account.id).is_some()
                || AccountRef::new(&account.provider, &account.id).is_err()
            {
                continue;
            }
            if migrate {
                prefs
                    .agent_defaults
                    .entry(account.provider.clone())
                    .or_insert_with(|| account.id.clone());
            }
            prefs.agents.push(account);
        }
        prefs
    }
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
            agents: Vec::new(),
            agent_defaults: BTreeMap::new(),
            secrets: SecretsSettings::default(),
            machines: MachinesSettings::default(),
            modules: ModulesSettings::empty(),
            advanced: AdvancedSettings::default(),
            agent_modules: AgentModuleSettings::default(),
        }
    }

    /// Sample preferences pre-populated to match the reference macOS Preferences design in Demo Mode.
    pub fn sample() -> Self {
        let ready = |account: Option<&str>, plan: Option<&str>| AgentModuleCheck::Ready {
            version: "1.0.0".to_owned(),
            account: account.map(str::to_owned),
            plan: plan.map(str::to_owned),
        };
        let agent_modules = AgentModuleSettings {
            last_checks: BTreeMap::from([
                (
                    "claude".to_owned(),
                    ready(Some("jonathan@garbee.me"), Some("Max")),
                ),
                (
                    "codex".to_owned(),
                    ready(Some("jonathan@garbee.me"), Some("Pro")),
                ),
                ("antigravity".to_owned(), ready(None, None)),
            ]),
            move_notice_pending: false,
            ..AgentModuleSettings::default()
        };
        Self {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            demo_mode: false,
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            agent_defaults: ["claude", "codex", "antigravity"]
                .into_iter()
                .map(|id| (AgentProviderId::from_static(id), id.to_owned()))
                .collect(),
            agents: vec![
                AgentAccount {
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
                    available_efforts: sample_efforts(&[
                        ("default", "Default"),
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("xhigh", "Extra high"),
                        ("max", "Max"),
                    ]),
                    used_by_projects: vec![
                        "api-gateway".to_owned(),
                        "marketing-site".to_owned(),
                        "mobile-app".to_owned(),
                    ],
                    ..AgentAccount::original(AgentProviderId::from_static("claude"))
                },
                AgentAccount {
                    available_models: vec![
                        ClaudeModelOption {
                            value: "gpt-6.2-sol".to_owned(),
                            resolved_model: "gpt-6.2-sol".to_owned(),
                            display_name: "GPT-6.2-Sol".to_owned(),
                            description: "Fast, go-to model for coding and everyday work."
                                .to_owned(),
                        },
                        ClaudeModelOption {
                            value: "gpt-6.2-astra".to_owned(),
                            resolved_model: "gpt-6.2-astra".to_owned(),
                            display_name: "GPT-6.2-Astra".to_owned(),
                            description:
                                "Most capable model for complex coding and professional work."
                                    .to_owned(),
                        },
                        ClaudeModelOption {
                            value: "gpt-6.1-terra".to_owned(),
                            resolved_model: "gpt-6.1-terra".to_owned(),
                            display_name: "GPT-6.1 Terra".to_owned(),
                            description:
                                "Efficient model for visual understanding and computer use."
                                    .to_owned(),
                        },
                        ClaudeModelOption {
                            value: "gpt-6-luna".to_owned(),
                            resolved_model: "gpt-6-luna".to_owned(),
                            display_name: "GPT-6-Luna".to_owned(),
                            description: "Fast and affordable model for easier tasks.".to_owned(),
                        },
                    ],
                    available_efforts: sample_efforts(&[
                        ("low", "low"),
                        ("medium", "medium"),
                        ("high", "high"),
                        ("xhigh", "xhigh"),
                        ("max", "max"),
                        ("ultra", "ultra"),
                    ]),
                    used_by_projects: vec!["api-gateway".to_owned(), "mobile-app".to_owned()],
                    ..AgentAccount::original(AgentProviderId::from_static("codex"))
                },
                AgentAccount {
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
                    available_efforts: sample_efforts(&[
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("extra_high", "Extra high"),
                    ]),
                    used_by_projects: vec!["marketing-site".to_owned()],
                    ..AgentAccount::original(AgentProviderId::from_static("antigravity"))
                },
            ],
            secrets: SecretsSettings::default(),
            machines: MachinesSettings::default(),
            modules: ModulesSettings::empty(),
            advanced: AdvancedSettings::default(),
            agent_modules,
        }
    }

    /// Migrates older persisted preferences schemas to [`PREFERENCES_SCHEMA_VERSION`].
    ///
    /// - `< 2`: clears legacy pre-Demo-Mode sample providers and modules while
    ///   preserving general/appearance settings.
    /// - `2`: clears the previously always-seeded Codex placeholder now that Codex is added on
    ///   request (a Codex account that projects use is kept).
    /// - `< 4`: the untouched old default projects folder moves into the Bruk folder.
    /// - `< 5`: agents ran through their CLIs, so the Inbox › Setup item about their modules is
    ///   due ([`AgentModuleSettings::move_notice_pending`]).
    ///
    /// Returns `true` if a migration was applied.
    pub fn migrate_legacy_sample_defaults(&mut self) -> bool {
        if self.schema_version >= PREFERENCES_SCHEMA_VERSION {
            return false;
        }
        if self.schema_version < 2 {
            // The sample Claude and Codex accounts those versions seeded go.
            self.agents
                .retain(|account| account.provider != "claude" && account.provider != "codex");
            self.modules = Self::empty().modules;
        } else if self.schema_version < 3 {
            self.agents.retain(|account| {
                account.provider != "codex" || !account.used_by_projects.is_empty()
            });
        }
        if self.schema_version < 4
            && self.general.default_projects_dir.trim() == LEGACY_DEFAULT_PROJECTS_DIR
        {
            // The untouched old default moves into the Bruk folder; a directory the user
            // picked themselves is kept.
            self.general.default_projects_dir.clear();
        }
        if self.schema_version < 5 {
            self.agent_modules.move_notice_pending = true;
        }
        // Older versions could remove and re-add an agent with its module off.
        // Keep deferred cleanup on the old namespace, away from the new login.
        for id in &self.agent_modules.pending_forgets {
            self.agent_modules.retired_accounts.insert(id.clone());
            if let Some(account) = self.agents.iter_mut().find(|a| &a.id == id) {
                self.agent_modules.last_checks.remove(id);
                self.agent_modules.kept_sign_outs.remove(id);
                *account = AgentAccount {
                    display_name: account.display_name.clone(),
                    used_by_projects: account.used_by_projects.clone(),
                    ..AgentAccount::new(account.provider.clone())
                };
            }
        }
        // Do this after clearing the historical sample accounts so they leave no defaults.
        self.agent_defaults = self
            .agents
            .iter()
            .map(|account| (account.provider.clone(), account.id.clone()))
            .collect();
        self.schema_version = PREFERENCES_SCHEMA_VERSION;
        true
    }

    /// `account`'s subtitle in the account lists: what its module's last check found.
    pub fn agent_list_subtitle(&self, account: &AgentAccount) -> String {
        self.agent_modules.last_check(&account.id).map_or_else(
            || "Not checked yet".to_owned(),
            AgentModuleCheck::list_subtitle,
        )
    }

    /// Puts the models an agent's module listed at a check in its pickers, which keep them until
    /// the next. Returns whether they changed, so they are saved.
    pub fn set_agent_module_models(
        &mut self,
        provider: &AgentProviderId,
        models: Vec<ClaudeModelOption>,
    ) -> bool {
        match self.agent_account_mut(provider) {
            Some(account) if account.available_models != models => {
                account.available_models = models;
                true
            }
            _ => false,
        }
    }

    /// Puts the effort levels an agent's module listed at a check in its pickers, which keep them
    /// until the next. Returns whether they changed, so they are saved.
    pub fn set_agent_module_efforts(
        &mut self,
        provider: &AgentProviderId,
        efforts: Vec<SelectChoice>,
    ) -> bool {
        match self.agent_account_mut(provider) {
            Some(account) if account.available_efforts != efforts => {
                account.available_efforts = efforts;
                true
            }
            _ => false,
        }
    }

    /// The agents the user has added, in the order they were added, which Settings lists them in.
    pub fn agent_accounts(&self) -> Vec<&AgentAccount> {
        self.agents.iter().collect()
    }

    /// Looks up an added agent by id (`"claude"`, `"codex"`, `"antigravity"`, ...).
    pub fn agent_account(&self, id: &str) -> Option<&AgentAccount> {
        self.agents.iter().find(|account| account.id == id)
    }

    /// Apply a check only to its original account. Deleted accounts discard late replies.
    pub fn update_account_catalog(
        &mut self,
        id: &str,
        ownership: LoginOwnership,
        models: Option<Vec<ClaudeModelOption>>,
        efforts: Option<Vec<SelectChoice>>,
    ) -> bool {
        let Some(account) = self.agents.iter_mut().find(|account| account.id == id) else {
            return false;
        };
        let mut changed = account.login_ownership != ownership;
        account.login_ownership = ownership;
        if let Some(models) = models {
            changed |= account.available_models != models;
            account.available_models = models;
        }
        if let Some(efforts) = efforts {
            changed |= account.available_efforts != efforts;
            account.available_efforts = efforts;
        }
        changed
    }

    /// Reset settings without recycling a retired namespace or forgetting a deferred cleanup.
    pub fn reset_for_new_accounts(&self) -> Self {
        let mut reset = Self::empty();
        reset
            .agent_modules
            .retired_accounts
            .clone_from(&self.agent_modules.retired_accounts);
        reset
            .agent_modules
            .retired_accounts
            .extend(self.agents.iter().map(|a| a.id.clone()));
        reset
            .agent_modules
            .pending_forgets
            .clone_from(&self.agent_modules.pending_forgets);
        reset
            .agent_modules
            .pending_forgets
            .extend(self.agents.iter().map(|a| a.id.clone()));
        reset
    }

    pub fn default_agent_account_id(&self, provider: &AgentProviderId) -> Option<&str> {
        self.agent_defaults.get(provider).map(String::as_str)
    }

    /// The provider default, only if the selected account still exists and belongs to it.
    pub fn agent_account_for(&self, provider: &AgentProviderId) -> Option<&AgentAccount> {
        self.agent_account(self.default_agent_account_id(provider)?)
            .filter(|a| a.provider == *provider)
    }

    fn agent_account_mut(&mut self, provider: &AgentProviderId) -> Option<&mut AgentAccount> {
        let id = self.agent_defaults.get(provider)?;
        self.agents
            .iter_mut()
            .find(|a| a.id == *id && a.provider == *provider)
    }

    pub fn set_default_agent_account(
        &mut self,
        provider: &AgentProviderId,
        id: &str,
    ) -> Result<(), PreferencesError> {
        self.agent_account(id)
            .filter(|a| a.provider == *provider)
            .ok_or_else(|| PreferencesError::ProviderNotFound(id.to_owned()))?;
        self.agent_defaults.insert(provider.clone(), id.to_owned());
        Ok(())
    }

    fn account_name(
        &self,
        provider: &AgentProviderId,
        name: &str,
        except: Option<&str>,
    ) -> Result<String, PreferencesError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(PreferencesError::BlankAccountName);
        }
        let folded = name.to_lowercase();
        if self.agents.iter().any(|a| {
            a.provider == *provider
                && Some(a.id.as_str()) != except
                && a.display_name.trim().to_lowercase() == folded
        }) {
            return Err(PreferencesError::DuplicateAccountName(provider.label()));
        }
        Ok(name.to_owned())
    }

    pub fn rename_agent_account(&mut self, id: &str, name: &str) -> Result<(), PreferencesError> {
        let index = self.account_index(id)?;
        let name = self.account_name(&self.agents[index].provider, name, Some(id))?;
        self.agents[index].display_name = name;
        Ok(())
    }

    pub fn add_named_agent_account(
        &mut self,
        provider: &AgentProviderId,
        name: &str,
    ) -> Result<String, PreferencesError> {
        let display_name = self.account_name(provider, name, None)?;
        Ok(self.insert_account(AgentAccount {
            display_name,
            ..AgentAccount::new(provider.clone())
        }))
    }

    fn insert_account(&mut self, account: AgentAccount) -> String {
        let id = account.id.clone();
        self.agent_defaults
            .entry(account.provider.clone())
            .or_insert_with(|| id.clone());
        self.agents.push(account);
        id
    }

    /// Single-account setup. Only the first installation can use the original namespace.
    /// A re-add must not revive a deleted account's references.
    pub fn add_agent_account(&mut self, provider: &AgentProviderId) -> String {
        if let Some(account) = self.agent_account_for(provider) {
            return account.id.clone();
        }
        if let Some(account) = self.agents.iter().find(|a| a.provider == *provider) {
            return account.id.clone();
        }
        if self.agent_defaults.contains_key(provider)
            || self
                .agent_modules
                .retired_accounts
                .contains(provider.as_str())
        {
            self.insert_account(AgentAccount::new(provider.clone()))
        } else {
            self.insert_account(AgentAccount::original(provider.clone()))
        }
    }

    fn account_index(&self, id: &str) -> Result<usize, PreferencesError> {
        self.agents
            .iter()
            .position(|a| a.id == id)
            .ok_or_else(|| PreferencesError::ProviderNotFound(id.to_owned()))
    }

    pub fn remove_agent_account_by_id(
        &mut self,
        id: &str,
    ) -> Result<Option<String>, PreferencesError> {
        let index = self.account_index(id)?;
        self.agents.remove(index);
        self.agent_modules.retired_accounts.insert(id.to_owned());
        self.agent_modules.last_checks.remove(id);
        self.agent_modules.kept_sign_outs.remove(id);
        Ok(self.agents.first().map(|a| a.id.clone()))
    }

    /// Compatibility with callers removing a single provider.
    pub fn remove_agent_account(
        &mut self,
        provider: &AgentProviderId,
    ) -> Result<Option<String>, PreferencesError> {
        let id = self
            .agent_account_for(provider)
            .ok_or_else(|| PreferencesError::ProviderNotFound(provider.as_str().to_owned()))?
            .id
            .clone();
        self.remove_agent_account_by_id(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrading_a_profile_preserves_paths_catalogs_and_disabled_accounts() {
        let sample = AppPreferences::sample();
        let mut saved = serde_json::to_value(&sample).unwrap();
        saved["schema_version"] = 5.into();
        saved.as_object_mut().unwrap().remove("agent_defaults");
        let mut loaded: AppPreferences = serde_json::from_value(saved).unwrap();
        assert!(loaded.migrate_legacy_sample_defaults());
        assert_eq!(loaded, sample);
        let mut again: AppPreferences =
            serde_json::from_value(serde_json::to_value(&loaded).unwrap()).unwrap();
        assert!(!again.migrate_legacy_sample_defaults());
        assert_eq!(again, sample);
    }

    #[test]
    fn names_are_local_to_the_provider_and_never_identify_an_account() {
        let mut prefs = AppPreferences::empty();
        let claude = AgentProviderId::from_static("claude");
        let codex = AgentProviderId::from_static("codex");
        let work = prefs.add_named_agent_account(&claude, "  Work ").unwrap();
        assert_eq!(prefs.agent_account(&work).unwrap().display_name, "Work");
        let home = prefs.add_named_agent_account(&claude, "Home").unwrap();
        let other = prefs.add_named_agent_account(&codex, "WORK").unwrap();
        assert!(prefs.add_named_agent_account(&claude, "work").is_err());
        assert!(prefs.rename_agent_account(&home, " WORK").is_err());
        assert!(prefs.rename_agent_account(&work, " ").is_err());
        assert!(prefs.set_default_agent_account(&claude, &other).is_err());
        prefs.rename_agent_account(&work, "Personal").unwrap();
        assert_eq!(prefs.agent_account_for(&claude).unwrap().id, work);
        prefs.remove_agent_account_by_id(&work).unwrap();
        let replacement = prefs.add_named_agent_account(&claude, "Personal").unwrap();
        assert_ne!(replacement, work);
        let mut prefs: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(prefs.agent_accounts().len(), 3);
        assert!(prefs.agent_account(&work).is_none());
        assert!(prefs.agent_account_for(&claude).is_none());
        assert_eq!(prefs.default_agent_account_id(&claude), Some(work.as_str()));
        prefs.set_default_agent_account(&claude, &home).unwrap();
        assert_eq!(prefs.agent_account_for(&claude).unwrap().id, home);
        assert_eq!(prefs.agent_account_for(&codex).unwrap().id, other);
        prefs.remove_agent_account(&codex).unwrap();
        assert_ne!(prefs.add_agent_account(&codex), other);
    }

    #[test]
    fn a_deferred_removal_on_upgrade_stays_separate_from_a_readded_account() {
        let provider = AgentProviderId::from_static("claude");
        let mut prefs = AppPreferences::sample();
        prefs.schema_version = 5;
        prefs.agent_modules.pending_forgets.insert("claude".into());
        assert!(prefs.migrate_legacy_sample_defaults());
        let added = prefs.agent_account_for(&provider).unwrap();
        assert_ne!(added.id, "claude");
        assert!(added.available_models.is_empty());
        assert!(prefs.agent_modules.pending_forgets.contains("claude"));
        assert!(prefs.agent_modules.last_check("claude").is_none());
        let mut reset = prefs.reset_for_new_accounts();
        assert!(reset.agent_modules.retired_accounts.contains(&added.id));
        assert!(reset.agent_modules.retired_accounts.contains("claude"));
        reset.agent_modules.pending_forgets.clear();
        let new = reset.add_agent_account(&provider);
        assert_ne!(new, "claude");
        assert_ne!(new, added.id);
        assert_eq!(reset.agent_account_for(&provider).unwrap().id, new);
    }

    #[test]
    fn kept_sign_outs_and_pending_forgets_survive_a_restart() {
        // Preferences saved before either was kept have neither, and save neither while empty.
        let json = serde_json::to_value(AppPreferences::sample()).unwrap();
        assert!(json["agent_modules"].get("kept_sign_outs").is_none());
        assert!(json["agent_modules"].get("pending_forgets").is_none());
        let mut prefs: AppPreferences = serde_json::from_value(json).unwrap();
        assert!(prefs.agent_modules.kept_sign_outs.is_empty());
        assert!(prefs.agent_modules.pending_forgets.is_empty());

        let ready = AgentModuleCheck::Ready {
            version: "1.2.0".to_owned(),
            account: Some("Amazon Bedrock".to_owned()),
            plan: None,
        };
        prefs
            .agent_modules
            .kept_sign_outs
            .insert("claude".to_owned(), ready.clone());
        prefs
            .agent_modules
            .pending_forgets
            .insert("claude".to_owned());
        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(
            saved.agent_modules.kept_sign_outs.get("claude"),
            Some(&ready)
        );
        assert!(saved.agent_modules.pending_forgets.contains("claude"));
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
                version: "1.2.0".to_owned(),
                reason: None,
            }
        ));
        assert!(!prefs.agent_modules.last_check("claude").unwrap().is_ready());

        // Why it needs signing in is kept with it, and an earlier check without one still reads.
        let lacking = AgentModuleCheck::SignedOut {
            version: "1.2.0".to_owned(),
            reason: Some(
                "Claude signs in with Amazon Bedrock, but its AWS region isn't set.".to_owned(),
            ),
        };
        assert!(prefs.agent_modules.record_check("claude", lacking.clone()));
        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(saved.agent_modules.last_check("claude"), Some(&lacking));
        assert_eq!(
            serde_json::from_value::<AgentModuleCheck>(
                serde_json::json!({ "state": "signed_out", "version": "1.2.0" })
            )
            .unwrap(),
            AgentModuleCheck::SignedOut {
                version: "1.2.0".to_owned(),
                reason: None,
            }
        );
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
                version: "1.2.0".to_owned(),
                reason: None,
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
    fn preferences_saved_while_agents_ran_through_their_clis_still_load() {
        // What version 4 saved: each agent's CLI account, the CLIs' spawn settings and each
        // agent's "Use the new agent module" switch.
        let mut json = serde_json::to_value(AppPreferences::sample()).unwrap();
        json["schema_version"] = 4.into();
        json.as_object_mut().unwrap().remove("agents");
        json["claude"] = serde_json::json!({
            "id": "claude",
            "provider": "claude",
            "display_name": "Claude",
            "email": "me@example.com",
            "plan": "Max",
            "connected": true,
            "cli_binary": "claude",
            "custom_cli_path": "/opt/bin/claude",
            "binary_found": true,
            "uses_system_login": true,
            "config_dir": "~/.claude",
            "default_model": "claude-sonnet-4-6",
            "hidden_model_families": ["Haiku"],
            "test_state": { "state": "works" },
            "used_by_projects": ["api-gateway"]
        });
        let object = json.as_object_mut().unwrap();
        object.insert(
            "claude_spawn_settings".to_owned(),
            serde_json::json!({ "values": { "cli.max-budget-usd": { "number": 5.0 } } }),
        );
        object.insert(
            "codex_spawn_settings".to_owned(),
            serde_json::json!({ "env_vars": { "NO_COLOR": "1" } }),
        );
        json["agent_modules"]["use_module"] = serde_json::json!(["claude", "codex"]);

        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        // Claude was always listed then, so it stays listed.
        let claude = loaded.agent_account("claude").expect("Claude is kept");
        assert_eq!(claude.id, "claude");
        assert_eq!(claude.provider, "claude");
        assert_eq!(loaded.agent_accounts().len(), 1);
        assert_eq!(claude.used_by_projects, ["api-gateway"]);
        assert!(claude.available_models.is_empty());
        assert_eq!(
            loaded.agent_modules.last_checks,
            AppPreferences::sample().agent_modules.last_checks,
            "what the modules' last checks found is kept"
        );

        // Saving drops what's no longer read.
        let saved = serde_json::to_value(&loaded).unwrap();
        for gone in ["claude_spawn_settings", "codex_spawn_settings"] {
            assert!(saved.get(gone).is_none(), "{gone} is still saved");
        }
        assert!(saved["agent_modules"].get("use_module").is_none());
        assert!(
            saved.get("claude").is_none(),
            "Claude is saved in the agent list"
        );
        assert_eq!(saved["agents"][0]["id"], "claude");
        assert!(saved["agents"][0].get("custom_cli_path").is_none());
    }

    #[test]
    fn agents_saved_under_keys_of_their_own_load_into_the_agent_list() {
        // Before agents were listed by id, Claude, Codex and Antigravity each had a key.
        let mut json = serde_json::to_value(AppPreferences::empty()).unwrap();
        let object = json.as_object_mut().unwrap();
        object.remove("agents");
        for provider in ["antigravity", "codex", "claude"] {
            let account = AgentAccount::original(AgentProviderId::new(provider).unwrap());
            object.insert(provider.to_owned(), serde_json::to_value(account).unwrap());
        }
        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        let ids: Vec<&str> = loaded
            .agent_accounts()
            .iter()
            .map(|account| account.id.as_str())
            .collect();
        assert_eq!(ids, ["claude", "codex", "antigravity"]);

        let saved = serde_json::to_value(&loaded).unwrap();
        for gone in ["claude", "codex", "antigravity"] {
            assert!(
                saved.get(gone).is_none(),
                "{gone} is still saved on its own"
            );
        }
        let again: AppPreferences = serde_json::from_value(saved).unwrap();
        assert_eq!(again, loaded);
    }

    #[test]
    fn an_agent_from_any_module_can_be_added_and_saved() {
        let gemini = AgentProviderId::from_static("gemini");
        let mut prefs = AppPreferences::empty();
        assert_eq!(prefs.add_agent_account(&gemini), "gemini");
        let account = prefs.agent_account_for(&gemini).unwrap();
        assert_eq!(account.display_name, "Gemini");

        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(saved.agent_account("gemini").unwrap().provider, gemini);
        assert_eq!(saved, prefs);
    }

    #[test]
    fn preferences_from_before_the_move_to_modules_get_the_notice_once() {
        let mut old = AppPreferences::empty();
        old.schema_version = 4;
        assert!(old.migrate_legacy_sample_defaults());
        assert_eq!(old.schema_version, PREFERENCES_SCHEMA_VERSION);
        assert!(old.agent_modules.move_notice_pending);

        // Dealt with, it stays dealt with.
        old.agent_modules.move_notice_pending = false;
        assert!(!old.migrate_legacy_sample_defaults());
        assert!(!old.agent_modules.move_notice_pending);

        // New preferences never ran an agent through its CLI.
        let mut fresh = AppPreferences::empty();
        assert!(!fresh.migrate_legacy_sample_defaults());
        assert!(!fresh.agent_modules.move_notice_pending);
    }

    #[test]
    fn agents_take_their_list_subtitle_from_their_module() {
        let mut prefs = AppPreferences::empty();
        prefs.add_agent_account(&AgentProviderId::from_static("claude"));
        let claude = prefs.agent_account("claude").cloned().unwrap();
        assert_eq!(prefs.agent_list_subtitle(&claude), "Not checked yet");
        prefs
            .agent_modules
            .record_check("claude", AgentModuleCheck::NotInstalled);
        assert_eq!(prefs.agent_list_subtitle(&claude), "Not installed");

        let sample = AppPreferences::sample();
        assert_eq!(
            sample.agent_list_subtitle(sample.agent_account("claude").unwrap()),
            "jonathan@garbee.me · Max"
        );
        assert_eq!(
            sample.agent_list_subtitle(sample.agent_account("codex").unwrap()),
            "jonathan@garbee.me · Pro"
        );
    }

    #[test]
    fn preferences_saved_before_the_modules_rename_still_load() {
        let prefs = AppPreferences::sample();
        let mut json = serde_json::to_value(&prefs).unwrap();
        let object = json.as_object_mut().unwrap();
        object.remove("modules").expect("saved under the new key");
        // As saved then: sample modules, and an MCP server added to every project.
        object.insert(
            "extensions".to_owned(),
            serde_json::json!({
                "entries": [{
                    "id": "github",
                    "name": "GitHub Issues & Pull Requests",
                    "description": "Sync issues.",
                    "version": "1.2.0",
                    "enabled": true
                }],
                "mcp_servers": [{
                    "name": "mine",
                    "transport": {"type": "stdio", "command": "npx"}
                }]
            }),
        );

        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.modules.legacy_mcp_servers.len(), 1);
        assert_eq!(
            serde_json::to_value(&loaded).unwrap()["modules"],
            serde_json::json!({}),
            "the sample modules aren't kept"
        );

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
    fn preferences_saved_before_subagents_ran_get_the_default_for_how_many_run_at_once() {
        let mut json = serde_json::to_value(AppPreferences::sample()).unwrap();
        json["general"]
            .as_object_mut()
            .unwrap()
            .remove("max_concurrent_subagents");
        let loaded: AppPreferences = serde_json::from_value(json).unwrap();
        assert_eq!(
            loaded.general.max_concurrent_subagents,
            crate::DEFAULT_SUBAGENTS_AT_ONCE
        );
        assert_eq!(GeneralSettings::default().max_concurrent_subagents, 4);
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
    fn every_agent_is_added_on_request_and_can_be_removed() {
        let [claude, codex, antigravity] =
            ["claude", "codex", "antigravity"].map(AgentProviderId::from_static);
        // New preferences list no agents, Claude included.
        let mut prefs = AppPreferences::empty();
        assert!(prefs.agent_accounts().is_empty());
        for provider in [&claude, &codex, &antigravity] {
            assert!(prefs.agent_account_for(provider).is_none(), "{provider}");
        }
        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert!(
            saved.agent_account_for(&claude).is_none(),
            "saved without Claude, loaded without it"
        );

        assert_eq!(prefs.add_agent_account(&codex), "codex");
        assert_eq!(prefs.add_agent_account(&claude), "claude");
        assert_eq!(prefs.add_agent_account(&antigravity), "antigravity");
        let ids: Vec<&str> = prefs
            .agent_accounts()
            .iter()
            .map(|account| account.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["codex", "claude", "antigravity"],
            "in the order they were added"
        );
        let account = prefs.agent_account("codex").unwrap();
        assert_eq!(account.provider, codex);
        assert_eq!(account.display_name, "Codex");

        // Adding again keeps what the account has.
        prefs.set_agent_module_models(
            &codex,
            vec![ClaudeModelOption {
                value: "gpt-6.2-sol".to_owned(),
                resolved_model: "gpt-6.2-sol".to_owned(),
                display_name: "GPT-6.2-Sol".to_owned(),
                description: String::new(),
            }],
        );
        prefs.set_agent_module_efforts(&codex, sample_efforts(&[("low", "low"), ("high", "high")]));
        prefs.add_agent_account(&codex);
        assert_eq!(prefs.agent_accounts().len(), 3);
        let account = prefs.agent_account_for(&codex).unwrap();
        assert_eq!(account.available_models.len(), 1);
        assert_eq!(account.available_efforts.len(), 2);
        // What the last check listed is saved with the account, for the pickers at launch.
        let saved: AppPreferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        let saved_account = saved.agent_account_for(&codex).unwrap();
        assert_eq!(saved_account.available_models, account.available_models);
        assert_eq!(saved_account.available_efforts, account.available_efforts);
        // Setting the same again changes nothing, so nothing needs saving.
        assert!(
            !prefs.set_agent_module_efforts(
                &codex,
                sample_efforts(&[("low", "low"), ("high", "high")])
            )
        );
        assert!(prefs.set_agent_module_efforts(&codex, sample_efforts(&[("low", "low")])));

        // Removing one selects the first agent left, and none once all are gone.
        assert_eq!(
            prefs.remove_agent_account(&claude),
            Ok(Some("codex".to_owned()))
        );
        assert!(prefs.agent_account_for(&claude).is_none());
        assert_eq!(
            prefs.remove_agent_account(&claude),
            Err(PreferencesError::ProviderNotFound("claude".to_owned()))
        );
        assert_eq!(
            prefs.remove_agent_account(&codex),
            Ok(Some("antigravity".to_owned()))
        );
        assert_eq!(prefs.remove_agent_account(&antigravity), Ok(None));
        assert!(prefs.agent_accounts().is_empty());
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
    fn older_preferences_drop_verbose_step_logs_and_keep_the_rest() {
        let mut prefs = AppPreferences::empty();
        prefs.advanced.keep_worktrees_on_failure = false;
        prefs.advanced.log_retention_days = 14;
        prefs.advanced.ssh_auth_sock = "/tmp/custom.sock".into();
        for enabled in [true, false] {
            let mut legacy = serde_json::to_value(&prefs).unwrap();
            legacy["advanced"]["verbose_step_logs"] = enabled.into();
            let loaded: AppPreferences = serde_json::from_value(legacy).unwrap();
            let saved = serde_json::to_value(loaded).unwrap();
            assert!(saved["advanced"].get("verbose_step_logs").is_none());
            assert_eq!(
                serde_json::from_value::<AppPreferences>(saved).unwrap(),
                prefs
            );
        }
    }

    #[test]
    fn ssh_auth_sock_preference_is_added_to_agent_env_without_overriding_projects() {
        let legacy_json = r#"{"verbose_step_logs":true,"keep_worktrees_on_failure":false,"log_retention_days":14}"#;
        let parsed: AdvancedSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.artifact_retention.days, 90);
        assert!(!parsed.artifact_retention.keep_forever);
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
