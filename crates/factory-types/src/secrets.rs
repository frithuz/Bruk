//! Secret and MCP problem/identifier value types shared across crates.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::model::ProjectId;

/// Immutable UUID v4 identifying a secret record. Used in Keychain account keys.
pub type SecretId = String;

/// Immutable identifier for a configured external secret manager (a command manager).
pub type ManagerId = String;

/// The project's MCP file, relative to the repository root. Antigravity reads it on its own.
pub const AGENTS_MCP_CONFIG_PATH: &str = ".agents/mcp_config.json";
/// The fallback project MCP file, used when [`AGENTS_MCP_CONFIG_PATH`] doesn't exist.
pub const ROOT_MCP_JSON_PATH: &str = ".mcp.json";

/// Type-safe split between `${NAME}` Env secrets and sealed Internal Bruk credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SecretKind {
    /// An environment variable for the agent and workflow shell steps, which also answers
    /// `${NAME}` in the project's MCP servers (filled in from the agent's environment).
    Env { scope: EnvScope, exposure: Exposure },
    /// Sealed Bruk credential. Reached only by [`SecretId`]; never participates in `${NAME}` lookup
    /// and never placed in an agent's or workflow shell step's environment.
    Internal { purpose: InternalPurpose },
}

/// Scope of an `Env` secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", content = "data", rename_all = "snake_case")]
pub enum EnvScope {
    /// Shared across projects according to `shared_with` (defaults to `AllProjects` on creation).
    App { shared_with: Sharing },
    /// Project-specific secret (overrides any App secret of the same name).
    Project(ProjectId),
}

/// Which projects an App-scoped Env secret is shared with.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "projects", rename_all = "snake_case")]
pub enum Sharing {
    #[default]
    AllProjects,
    Projects(BTreeSet<ProjectId>),
    NoProjects,
}

impl Sharing {
    pub fn includes_project(&self, project_id: ProjectId) -> bool {
        match self {
            Self::AllProjects => true,
            Self::Projects(set) => set.contains(&project_id),
            Self::NoProjects => false,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::AllProjects => "All projects".to_owned(),
            Self::Projects(set) if set.is_empty() => "No projects".to_owned(),
            Self::Projects(set) if set.len() == 1 => "1 project".to_owned(),
            Self::Projects(set) => format!("{} projects", set.len()),
            Self::NoProjects => "No projects".to_owned(),
        }
    }
}

/// Who gets an `Env` secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exposure {
    /// The agent's environment (and so its MCP servers' `${VAR}`s) and workflow shell steps.
    /// Every new `Env` secret gets it.
    #[default]
    AgentAndSteps,
    /// Saved as "MCP servers only" before Bruk stopped handling secrets for MCP servers. Such a
    /// secret stays stored but reaches no agent, step or server until it's switched to
    /// [`Self::AgentAndSteps`]; it's kept so those secrets still load.
    #[serde(rename = "mcp_only")]
    RemovedMcpOnly,
}

impl Exposure {
    pub fn label(self) -> &'static str {
        match self {
            Self::AgentAndSteps => "Agent and steps",
            Self::RemovedMcpOnly => "Not delivered (was MCP servers only)",
        }
    }

    /// Whether the secret reaches the agent and workflow shell steps.
    pub fn is_delivered(self) -> bool {
        self == Self::AgentAndSteps
    }
}

/// Purpose of a sealed `Internal` credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "purpose", rename_all = "snake_case")]
pub enum InternalPurpose {
    /// A credential people add in Settings › Secrets, of the kind they say: a GitHub token a
    /// project can sign in with, or one a module's secret picker can offer. Saved as
    /// `git_hub_pat` before credentials had kinds; schema version 9 made those GitHub tokens.
    Credential { credential: CredentialKind },
    /// Auth token for a Command Manager (MUST be Keychain-backed).
    ManagerAuth { manager: ManagerId },
    /// Secret that backed a Claude or Codex CLI spawn-settings env var. Nothing reads these any
    /// more (the spawn settings went with the CLI drivers); kept so records saved before still
    /// load.
    ProviderSpawnEnv,
}

/// The kind of a credential: what its row is badged, what its Keychain item is called and the
/// group it's listed under in secret pickers. A project's GitHub sign-in offers only GitHub tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    #[serde(rename = "github_token")]
    GitHubToken,
    ApiKey,
    Other,
}

impl CredentialKind {
    /// Every kind, in the order they're offered and listed.
    pub const ALL: [Self; 3] = [Self::GitHubToken, Self::ApiKey, Self::Other];

    /// One credential of this kind: its row's badge and its Keychain item's name.
    pub fn label(self) -> &'static str {
        match self {
            Self::GitHubToken => "GitHub token",
            Self::ApiKey => "API key",
            Self::Other => "Other",
        }
    }

    /// The heading secret pickers list credentials of this kind under.
    pub fn group_label(self) -> &'static str {
        match self {
            Self::GitHubToken => "GitHub tokens",
            Self::ApiKey => "API keys",
            Self::Other => "Other credentials",
        }
    }

    /// The kind's id in test ids and saved records (`github_token`, `api_key`, `other`).
    pub fn id(self) -> &'static str {
        match self {
            Self::GitHubToken => "github_token",
            Self::ApiKey => "api_key",
            Self::Other => "other",
        }
    }
}

/// Where a secret's value lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum SecretSource {
    Keychain,
    Manager {
        manager: ManagerId,
        reference: String,
    },
}

impl SecretSource {
    pub fn badge_label(&self) -> String {
        match self {
            Self::Keychain => "Keychain".to_owned(),
            Self::Manager { manager, .. } => manager.clone(),
        }
    }
}

/// Availability state of a secret's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretState {
    Ready,
    NeedsValue,
}

/// A failure to resolve an existing secret record or its backing store/manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SecretFailure {
    NeedsValue {
        secret_id: SecretId,
        name: String,
    },
    ReferenceNotFound {
        secret_id: SecretId,
        name: String,
        manager: ManagerId,
        detail: String,
    },
    ManagerLocked {
        manager: ManagerId,
        detail: String,
    },
    ManagerAuthFailed {
        manager: ManagerId,
        detail: String,
    },
    ManagerNotInstalled {
        manager: ManagerId,
        binary: String,
    },
    StoreUnavailable {
        detail: String,
    },
    TimedOut {
        manager: ManagerId,
        timeout_secs: u64,
    },
    Cancelled,
}

impl SecretFailure {
    pub fn short_message(&self) -> String {
        match self {
            Self::NeedsValue { name, .. } => format!("{name} has no value"),
            Self::ReferenceNotFound { name, detail, .. } => {
                if detail.is_empty() {
                    format!("{name} was not found in the secret manager")
                } else {
                    format!("{name}: {detail}")
                }
            }
            Self::ManagerLocked { manager, detail } => {
                if detail.is_empty() {
                    format!("{manager} is locked")
                } else {
                    format!("{manager} is locked: {detail}")
                }
            }
            Self::ManagerAuthFailed { manager, detail } => {
                if detail.is_empty() {
                    format!("{manager} authentication failed")
                } else {
                    format!("{manager} authentication failed: {detail}")
                }
            }
            Self::ManagerNotInstalled { binary, .. } => format!("{binary} wasn't found"),
            Self::StoreUnavailable { detail } => {
                if detail.is_empty() {
                    "Keychain unavailable".to_owned()
                } else {
                    format!("Keychain unavailable: {detail}")
                }
            }
            Self::TimedOut {
                manager,
                timeout_secs,
            } => format!("{manager} timed out after {timeout_secs}s"),
            Self::Cancelled => "Secret resolution was cancelled".to_owned(),
        }
    }

    pub fn fix(&self) -> SecretFix {
        match self {
            Self::NeedsValue { secret_id, .. } | Self::ReferenceNotFound { secret_id, .. } => {
                SecretFix::EditSecret(secret_id.clone())
            }
            Self::ManagerLocked { manager, .. } | Self::TimedOut { manager, .. } => {
                SecretFix::UnlockManager(manager.clone())
            }
            Self::ManagerNotInstalled { manager, .. } | Self::ManagerAuthFailed { manager, .. } => {
                SecretFix::OpenManagerSettings(manager.clone())
            }
            Self::StoreUnavailable { .. } => SecretFix::OpenSecretsSettings,
            Self::Cancelled => SecretFix::None,
        }
    }

    /// Converts this failure into a blocking [`SecretProblem`].
    pub fn to_problem(&self, project_id: Option<ProjectId>) -> SecretProblem {
        let secret_name = match self {
            Self::NeedsValue { name, .. } | Self::ReferenceNotFound { name, .. } => {
                Some(name.clone())
            }
            _ => None,
        };
        let secret_id = match self {
            Self::NeedsValue { secret_id, .. } | Self::ReferenceNotFound { secret_id, .. } => {
                Some(secret_id.clone())
            }
            _ => None,
        };
        let manager_id = match self {
            Self::ReferenceNotFound { manager, .. }
            | Self::ManagerLocked { manager, .. }
            | Self::ManagerAuthFailed { manager, .. }
            | Self::ManagerNotInstalled { manager, .. }
            | Self::TimedOut { manager, .. } => Some(manager.clone()),
            _ => None,
        };
        SecretProblem {
            secret_name,
            secret_id,
            manager_id,
            project_id,
            reason: self.short_message(),
            fix: self.fix(),
            blocking: true,
        }
    }
}

/// Dedicated secret problem surfaced in banners, Inbox *Setup*, and notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretProblem {
    #[serde(default)]
    pub secret_name: Option<String>,
    #[serde(default)]
    pub secret_id: Option<SecretId>,
    #[serde(default)]
    pub manager_id: Option<ManagerId>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub reason: String,
    #[serde(deserialize_with = "saved_secret_fix")]
    pub fix: SecretFix,
    /// True whenever an existing secret record failed to resolve or a required secret is missing.
    pub blocking: bool,
}

impl SecretProblem {
    pub fn title(&self) -> String {
        match self.secret_name.as_deref() {
            Some(name) => {
                if self.reason.starts_with(name) {
                    self.reason.clone()
                } else {
                    format!("{name}: {}", self.reason)
                }
            }
            None => self.reason.clone(),
        }
    }

    pub fn dedupe_key(&self) -> String {
        format!(
            "secret:{}:{}:{}:{}",
            self.secret_id.as_deref().unwrap_or(""),
            self.secret_name.as_deref().unwrap_or(""),
            self.manager_id.as_deref().unwrap_or(""),
            self.reason,
        )
    }
}

/// Direct action offered to resolve a [`SecretProblem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", content = "data", rename_all = "snake_case")]
pub enum SecretFix {
    #[serde(alias = "set_env_var")]
    AddSecret {
        name: String,
        #[serde(default)]
        project_id: Option<ProjectId>,
    },
    EditSecret(SecretId),
    UnlockManager(ManagerId),
    OpenManagerSettings(ManagerId),
    OpenSecretsSettings,
    ResumeQueuedWork {
        project_id: ProjectId,
    },
    None,
}

impl SecretFix {
    pub fn button_label(&self) -> Option<&'static str> {
        match self {
            Self::AddSecret { .. } => Some("Add Secret…"),
            Self::EditSecret(_) => Some("Edit Secret…"),
            Self::UnlockManager(_) => Some("Unlock & Retry"),
            Self::OpenManagerSettings(_) => Some("Open Manager Settings"),
            Self::OpenSecretsSettings => Some("Open Secrets Settings"),
            Self::ResumeQueuedWork { .. } => Some("Resume Queued Work"),
            Self::None => None,
        }
    }
}

/// Reads back the fix of a saved [`SecretProblem`]. One that no longer exists loads as
/// [`SecretFix::None`], so what the problem was saved with still loads.
fn saved_secret_fix<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<SecretFix, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SavedSecretFix {
        Known(SecretFix),
        Removed(serde::de::IgnoredAny),
    }

    Ok(match SavedSecretFix::deserialize(deserializer)? {
        SavedSecretFix::Known(fix) => fix,
        SavedSecretFix::Removed(_) => SecretFix::None,
    })
}

/// Which tracked file a project's MCP servers came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectMcpFile {
    /// `.agents/mcp_config.json`
    AgentsMcpConfig,
    /// `.mcp.json`, used only when `.agents/mcp_config.json` doesn't exist.
    RootMcpJson,
}

impl ProjectMcpFile {
    /// Lookup order: the first file that exists is the project's.
    pub const LOOKUP_ORDER: &'static [Self] = &[Self::AgentsMcpConfig, Self::RootMcpJson];

    pub fn relative_path(self) -> &'static str {
        match self {
            Self::AgentsMcpConfig => AGENTS_MCP_CONFIG_PATH,
            Self::RootMcpJson => ROOT_MCP_JSON_PATH,
        }
    }
}

/// Where an MCP server came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "file", rename_all = "snake_case")]
pub enum McpOrigin {
    /// The repository's MCP file, the only place servers come from.
    Project(ProjectMcpFile),
    /// One of Bruk's own server lists (for one project or for all of them), which no longer
    /// exist. Only problems saved in chats, runs and the Inbox before they were removed name
    /// it; it's kept so those still load.
    #[serde(other)]
    RemovedBrukList,
}

impl McpOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::Project(file) => file.relative_path(),
            Self::RemovedBrukList => "a server list Bruk no longer keeps",
        }
    }

    pub fn is_project(self) -> bool {
        matches!(self, Self::Project(_))
    }
}

/// What the notification's button does to fix an MCP problem.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "action",
    content = "target",
    rename_all = "snake_case",
    from = "SavedMcpFix"
)]
pub enum McpFix {
    /// Open Project Settings › Environment to add this variable.
    SetEnvVar(String),
    /// The project file needs fixing (in the repository).
    EditProjectFile(ProjectMcpFile),
    /// Use another provider for this step or chat.
    ChangeProvider,
    None,
}

/// How an [`McpFix`] is read back. Problems saved in chats, runs and the Inbox can name fixes
/// that no longer exist (approving the project's file, turning project servers on, editing one
/// of Bruk's own servers, installing a command); they load as [`McpFix::None`].
#[derive(Deserialize)]
#[serde(tag = "action", content = "target", rename_all = "snake_case")]
enum SavedMcpFix {
    SetEnvVar(String),
    EditProjectFile(ProjectMcpFile),
    ChangeProvider,
    None,
    ApproveProjectServers,
    AllowProjectServers,
    EditExtra(serde::de::IgnoredAny),
    InstallCommand(serde::de::IgnoredAny),
    #[serde(other)]
    Unknown,
}

impl From<SavedMcpFix> for McpFix {
    fn from(saved: SavedMcpFix) -> Self {
        match saved {
            SavedMcpFix::SetEnvVar(key) => Self::SetEnvVar(key),
            SavedMcpFix::EditProjectFile(file) => Self::EditProjectFile(file),
            SavedMcpFix::ChangeProvider => Self::ChangeProvider,
            SavedMcpFix::None
            | SavedMcpFix::ApproveProjectServers
            | SavedMcpFix::AllowProjectServers
            | SavedMcpFix::EditExtra(_)
            | SavedMcpFix::InstallCommand(_)
            | SavedMcpFix::Unknown => Self::None,
        }
    }
}

impl McpFix {
    pub fn button_label(&self) -> Option<&'static str> {
        match self {
            Self::SetEnvVar(_) => Some("Set Variable…"),
            Self::EditProjectFile(_) => Some("Open MCP Servers…"),
            Self::ChangeProvider | Self::None => None,
        }
    }
}

/// Something that keeps an MCP server from reaching the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProblem {
    /// The server, when the problem is about one.
    pub server: Option<String>,
    pub origin: Option<McpOrigin>,
    /// What went wrong, as a sentence fragment that reads after the server name
    /// (`needs LINEAR_TOKEN, which isn't set`).
    pub reason: String,
    pub fix: McpFix,
    /// Whether the step or chat turn can't run (or has to stop) because of it: a project
    /// server in a project-only workflow, or a server an agent or step names.
    pub blocking: bool,
}

impl McpProblem {
    /// One line for notifications: `MCP server 'linear' (.agents/mcp_config.json) needs …`.
    pub fn title(&self) -> String {
        match (&self.server, self.origin) {
            (Some(server), Some(origin)) => {
                format!("MCP server '{server}' ({}) {}", origin.label(), self.reason)
            }
            (Some(server), None) => format!("MCP server '{server}' {}", self.reason),
            (None, _) => self.reason.clone(),
        }
    }

    /// Identifies repeats of the same problem so they collapse into one notification.
    pub fn dedupe_key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.server.as_deref().unwrap_or("*"),
            self.origin.map(|o| o.label()).unwrap_or("*"),
            self.reason
        )
    }
}

/// The `${VAR}` (or `${VAR:-default}`) names referenced in `text`.
pub fn env_references(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        let inner = &after[..end];
        let name = inner.split(":-").next().unwrap_or("").trim();
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_only_secrets_still_load_but_are_not_delivered() {
        let saved: Exposure = serde_json::from_str(r#""mcp_only""#).unwrap();
        assert_eq!(saved, Exposure::RemovedMcpOnly);
        assert!(!saved.is_delivered());
        assert_eq!(serde_json::to_string(&saved).unwrap(), r#""mcp_only""#);

        let agent: Exposure = serde_json::from_str(r#""agent_and_steps""#).unwrap();
        assert_eq!(agent, Exposure::AgentAndSteps);
        assert!(agent.is_delivered());
        assert_eq!(Exposure::default(), Exposure::AgentAndSteps);
    }

    #[test]
    fn secret_problems_saved_with_a_removed_fix_still_load() {
        let saved = r#"{"reason":"r","fix":{"action":"delete_legacy_databases","data":{"paths":["/tmp/old.db"]}},"blocking":false}"#;
        let problem: SecretProblem = serde_json::from_str(saved).unwrap();
        assert_eq!(problem.reason, "r");
        assert_eq!(problem.fix, SecretFix::None);

        let current = SecretProblem {
            fix: SecretFix::ResumeQueuedWork { project_id: 3 },
            ..problem
        };
        let json = serde_json::to_string(&current).unwrap();
        assert_eq!(
            serde_json::from_str::<SecretProblem>(&json).unwrap(),
            current
        );
    }

    #[test]
    fn mcp_problems_saved_with_removed_fixes_and_origins_still_load() {
        let saved = [
            r#"{"server":null,"origin":{"kind":"project","file":"agents_mcp_config"},"reason":"r","fix":{"action":"approve_project_servers"},"blocking":false}"#,
            r#"{"server":null,"origin":null,"reason":"r","fix":{"action":"allow_project_servers"},"blocking":true}"#,
            r#"{"server":"x","origin":{"kind":"user_extra"},"reason":"r","fix":{"action":"edit_extra","target":{"origin":{"kind":"project_extra"},"name":"x"}},"blocking":false}"#,
            r#"{"server":"x","origin":{"kind":"project_extra"},"reason":"r","fix":{"action":"install_command","target":"npx"},"blocking":false}"#,
        ];
        for raw in saved {
            let problem: McpProblem =
                serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(problem.fix, McpFix::None, "{raw}");
            assert!(problem.fix.button_label().is_none());
        }
        let extra: McpProblem = serde_json::from_str(saved[2]).unwrap();
        assert_eq!(extra.origin, Some(McpOrigin::RemovedBrukList));
        assert!(extra.title().contains("a server list Bruk no longer keeps"));

        let current = McpProblem {
            server: Some("x".into()),
            origin: Some(McpOrigin::Project(ProjectMcpFile::RootMcpJson)),
            reason: "r".into(),
            fix: McpFix::EditProjectFile(ProjectMcpFile::RootMcpJson),
            blocking: true,
        };
        let json = serde_json::to_string(&current).unwrap();
        assert_eq!(serde_json::from_str::<McpProblem>(&json).unwrap(), current);
        let env = McpFix::SetEnvVar("TOKEN".into());
        let json = serde_json::to_string(&env).unwrap();
        assert_eq!(serde_json::from_str::<McpFix>(&json).unwrap(), env);
    }
}
