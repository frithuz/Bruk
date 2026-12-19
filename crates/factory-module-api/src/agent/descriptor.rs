//! Who an agent is and what it supports.

use serde::{Deserialize, Serialize};

use super::McpServerTransport;
use crate::{AgentProviderId, settings::Notice};

/// An agent's icon, drawn by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum IconRef {
    /// One of Bruk's own icons, by name.
    Named { name: String },
    /// SVG markup drawn like a template image: `currentColor` takes the theme's colour.
    SvgTemplate { svg: String },
    /// One or two letters on a tinted badge.
    Monogram { text: String },
}

/// What a prompt may contain besides text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct PromptCapabilities {
    pub images: bool,
    pub audio: bool,
    pub embedded_resources: bool,
    /// Folders outside the working directory the agent may read
    /// ([`SessionStartRequest::additional_dirs`](super::SessionStartRequest::additional_dirs)).
    pub additional_directories: bool,
}

impl PromptCapabilities {
    pub fn new() -> Self {
        Self::default()
    }
}

setters!(PromptCapabilities {
    with_images(images): exact bool;
    with_audio(audio): exact bool;
    with_embedded_resources(embedded_resources): exact bool;
    with_additional_directories(additional_directories): exact bool;
});

/// What an agent supports. Bruk hides what an agent can't do and works around the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct AgentCapabilities {
    /// Sessions can be loaded again with
    /// [`SessionStartRequest::resume_session_id`](super::SessionStartRequest::resume_session_id).
    pub supports_session_load: bool,
    /// [`AgentSession::cancel`](super::AgentSession::cancel) stops a turn; otherwise Stop ends the
    /// process.
    pub supports_cancel: bool,
    /// [`AgentSession::steer`](super::AgentSession::steer) works during a turn.
    pub supports_steering: bool,
    /// Refusing a permission request ends the whole turn with
    /// [`StopReason::Cancelled`](super::StopReason::Cancelled), because the agent offers no way
    /// to refuse but cancelling (Codex). The host then tells a turn its policy ended from one the
    /// user stopped, and prompts again so the agent carries on without what was refused.
    pub refusal_cancels_turn: bool,
    /// [`UsageReport::cost_micros`](super::UsageReport::cost_micros) is filled in, so what a
    /// turn cost can be shown in money. Costs the agent works out at list prices rather than bills
    /// are marked with [`UsageReport::cost_is_estimate`](super::UsageReport::cost_is_estimate).
    /// Without it, the host shows the agent's tokens and no cost: it has no price list of its own.
    pub supports_cost_reporting: bool,
    /// [`UsageReport`](super::UsageReport)s carry the context window's size and use.
    pub supports_context_window: bool,
    pub supports_mcp_stdio: bool,
    pub supports_mcp_http: bool,
    pub supports_mcp_sse: bool,
    /// Can hold every project MCP call for a separate host decision before execution
    /// in read-only chats. Providers that cannot guarantee this get no project servers.
    pub supports_mcp_tool_approval: bool,
    /// The agent runs commands in a sandbox of its own. Without one, the host counts every
    /// command the agent asks to run as a sandbox escape
    /// ([`PermissionRequest::escapes_sandbox`](super::PermissionRequest::escapes_sandbox)), which
    /// the project's policy decides in a workspace-write session, and warns when a session starts
    /// under a policy that denies them.
    pub supports_command_sandbox: bool,
    /// The agent keeps a [`SandboxMode::ReadOnly`](super::SandboxMode::ReadOnly) session from
    /// changing files. When it doesn't, the host checks the workspace after a read-only step and
    /// reverts what changed.
    pub enforces_read_only: bool,
    /// Folders at the top of the working directory that the agent's own sandbox keeps it from
    /// writing, asking first instead (Codex's `.codex`, `.agents` and `.git`). The host doesn't
    /// approve an edit there as it would any other in the working directory: in every mode it asks
    /// when the project's Commands outside the sandbox setting is Ask me, and refuses otherwise.
    /// Since API 0.3.
    pub protected_folders: Vec<String>,
    pub supports_sign_out: bool,
    /// The agent keeps its login machine-wide (in the user's keychain or home folder), shared with
    /// other apps that run it, whatever its status says: signing out here signs them out too. The
    /// settings page says so before signing out, also while the module can't tell whether the
    /// agent is signed in ([`AuthStatus::Unknown`](super::AuthStatus::Unknown)), when there's no
    /// `shared_machine_wide` on [`AuthStatus::SignedIn`](super::AuthStatus::SignedIn) to say it.
    /// Since API 0.3.
    pub machine_wide_login: bool,
    pub supports_version_pinning: bool,
    /// [`InstallRequest::InstallVersion`](super::InstallRequest::InstallVersion) takes any version
    /// published, not only the latest or one already installed, and pins the agent to it. The
    /// settings page then has a box to type one in. Optional: a host that doesn't know it ignores
    /// it.
    pub supports_version_choice: bool,
    pub supports_rollback: bool,
    pub prompt: PromptCapabilities,
}

impl AgentCapabilities {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the agent can start an MCP server reached this way.
    pub fn supports_mcp(&self, transport: &McpServerTransport) -> bool {
        match transport {
            McpServerTransport::Stdio { .. } => self.supports_mcp_stdio,
            McpServerTransport::Http { .. } => self.supports_mcp_http,
            McpServerTransport::Sse { .. } => self.supports_mcp_sse,
        }
    }
}

setters!(AgentCapabilities {
    with_session_load(supports_session_load): exact bool;
    with_cancel(supports_cancel): exact bool;
    with_steering(supports_steering): exact bool;
    with_refusal_cancels_turn(refusal_cancels_turn): exact bool;
    with_cost_reporting(supports_cost_reporting): exact bool;
    with_context_window(supports_context_window): exact bool;
    with_mcp_stdio(supports_mcp_stdio): exact bool;
    with_mcp_http(supports_mcp_http): exact bool;
    with_mcp_sse(supports_mcp_sse): exact bool;
    with_mcp_tool_approval(supports_mcp_tool_approval): exact bool;
    with_command_sandbox(supports_command_sandbox): exact bool;
    with_enforced_read_only(enforces_read_only): exact bool;
    with_protected_folders(protected_folders): extend String;
    with_sign_out(supports_sign_out): exact bool;
    with_machine_wide_login(machine_wide_login): exact bool;
    with_version_pinning(supports_version_pinning): exact bool;
    with_version_choice(supports_version_choice): exact bool;
    with_rollback(supports_rollback): exact bool;
    with_prompt(prompt): exact PromptCapabilities;
});

/// What running the agent leaves in a workspace, so the host can prepare for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct WorkspaceSideEffects {
    /// Files the agent writes into the folder it works in, whether that's a worktree or the
    /// user's own checkout. Before the agent starts in a git working directory, the host adds
    /// each to git's exclude file under a comment giving its [`reason`](GitExcludePath::reason),
    /// and doesn't open the session when the repository tracks a file at one of them, which the
    /// agent would overwrite. In the user's own checkout, and in a folder without git, it deletes
    /// them once the last session that writes them there has closed.
    pub git_exclude_paths: Vec<GitExcludePath>,
}

impl WorkspaceSideEffects {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a file the agent writes where it works, with why ([`GitExcludePath`]).
    #[must_use]
    pub fn with_git_exclude_path(
        mut self,
        path: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        self.git_exclude_paths
            .push(GitExcludePath::new(path, reason));
        self
    }
}

/// A file the agent writes into the folder it works in
/// ([`WorkspaceSideEffects::git_exclude_paths`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "GitExcludePathForm")]
#[non_exhaustive]
pub struct GitExcludePath {
    /// Relative to the working directory, and inside it.
    pub path: String,
    /// Why the agent writes it, as a sentence that names the agent (`"Antigravity writes this
    /// skill file at the start of every session."`): the comment above its entry in git's
    /// exclude file, and the reason a session doesn't open where the repository tracks a file at
    /// that path. Since API 0.3; a module built before it sends a bare path, and the host then
    /// says only that the agent writes the file.
    pub reason: String,
}

impl GitExcludePath {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: reason.into(),
        }
    }
}

/// How a [`GitExcludePath`] arrives: a bare path, as modules built before API 0.3 send it, or a
/// path with its reason.
#[derive(Deserialize)]
#[serde(untagged)]
enum GitExcludePathForm {
    Path(String),
    WithReason {
        path: String,
        #[serde(default)]
        reason: String,
    },
}

impl From<GitExcludePathForm> for GitExcludePath {
    fn from(form: GitExcludePathForm) -> Self {
        match form {
            GitExcludePathForm::Path(path) => Self::new(path, String::new()),
            GitExcludePathForm::WithReason { path, reason } => Self::new(path, reason),
        }
    }
}

/// Who an agent is and what it supports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AgentDescriptor {
    pub id: AgentProviderId,
    /// Shown to people (`"Codex"`).
    pub name: String,
    /// One or two letters for tight spaces (`"Cx"`).
    pub short_badge: String,
    pub icon: IconRef,
    #[serde(default)]
    pub description: String,
    /// The agent's terms of use.
    #[serde(default)]
    pub terms_url: Option<String>,
    /// The agent's license, as an SPDX expression or a name (`"Apache-2.0"`).
    #[serde(default)]
    pub license_name: Option<String>,
    #[serde(default)]
    pub capabilities: AgentCapabilities,
    #[serde(default)]
    pub side_effects: WorkspaceSideEffects,
    /// Shown on the agent's settings page.
    #[serde(default)]
    pub caveats: Vec<Notice>,
    /// What removing the agent deletes ([`AgentProvider::forget_secrets`](super::AgentProvider::forget_secrets)),
    /// as sentences that name the agent (`"The API key Bruk keeps for Claude is deleted from the
    /// Keychain."`): Bruk shows them when it asks people to confirm removing the agent, and once
    /// they have reset Settings. Empty when the module keeps no secrets for it. Since API 0.3.
    #[serde(default)]
    pub removal_note: String,
    /// Since API 0.9. Empty for legacy single-account providers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_methods: Vec<super::AccountMethod>,
    /// Project variables or secrets that could redirect this provider's login.
    /// The host refuses a session when any are present, without exposing their values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_environment: Vec<String>,
}

impl AgentDescriptor {
    /// A descriptor whose icon is a monogram of `short_badge`.
    pub fn new(
        id: AgentProviderId,
        name: impl Into<String>,
        short_badge: impl Into<String>,
    ) -> Self {
        let short_badge = short_badge.into();
        Self {
            id,
            name: name.into(),
            icon: IconRef::Monogram {
                text: short_badge.clone(),
            },
            short_badge,
            description: String::new(),
            terms_url: None,
            license_name: None,
            capabilities: AgentCapabilities::default(),
            side_effects: WorkspaceSideEffects::default(),
            caveats: Vec::new(),
            removal_note: String::new(),
            account_methods: Vec::new(),
            login_environment: Vec::new(),
        }
    }
}

setters!(AgentDescriptor {
    with_login_environment(login_environment): extend String;
    with_account_method(account_methods): push super::AccountMethod;
    with_icon(icon): exact IconRef;
    with_description(description): into String;
    with_terms_url(terms_url): some String;
    with_license_name(license_name): some String;
    with_capabilities(capabilities): exact AgentCapabilities;
    with_side_effects(side_effects): exact WorkspaceSideEffects;
    with_caveat(caveats): push Notice;
    with_removal_note(removal_note): into String;
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_leave_the_turn_running_unless_the_agent_says_otherwise() {
        let unset: AgentCapabilities = serde_json::from_value(serde_json::json!({
            "supports_cancel": true,
        }))
        .unwrap();
        assert!(!unset.refusal_cancels_turn);

        let codex = AgentCapabilities::new()
            .with_cancel(true)
            .with_refusal_cancels_turn(true);
        let json = serde_json::to_value(&codex).unwrap();
        assert_eq!(json["refusal_cancels_turn"], true);
        assert_eq!(
            serde_json::from_value::<AgentCapabilities>(json).unwrap(),
            codex
        );
    }

    #[test]
    fn a_removal_note_is_kept_and_descriptors_from_older_modules_have_none() {
        let id = AgentProviderId::from_static("claude");
        let claude = AgentDescriptor::new(id.clone(), "Claude", "Cl")
            .with_removal_note("The API key Bruk keeps for Claude is deleted from the Keychain.");
        let json = serde_json::to_value(&claude).unwrap();
        assert_eq!(
            json["removal_note"],
            "The API key Bruk keeps for Claude is deleted from the Keychain."
        );
        assert_eq!(
            serde_json::from_value::<AgentDescriptor>(json).unwrap(),
            claude
        );

        // As API 0.2 sent it.
        let older: AgentDescriptor = serde_json::from_value(serde_json::json!({
            "id": "codex",
            "name": "Codex",
            "short_badge": "Cx",
            "icon": { "kind": "monogram", "text": "Cx" },
        }))
        .unwrap();
        assert!(older.removal_note.is_empty());
    }

    #[test]
    fn exclude_paths_carry_their_reason_and_bare_paths_from_older_modules_still_read() {
        let side_effects = WorkspaceSideEffects::new().with_git_exclude_path(
            "skills/system/run-workflow/SKILL.md",
            "Antigravity writes this skill file at the start of every session.",
        );
        let json = serde_json::to_value(&side_effects).unwrap();
        assert_eq!(
            json["git_exclude_paths"][0]["reason"],
            "Antigravity writes this skill file at the start of every session."
        );
        assert_eq!(
            serde_json::from_value::<WorkspaceSideEffects>(json).unwrap(),
            side_effects
        );

        // As API 0.2 sent it, with the warning nothing reads any more.
        let older: WorkspaceSideEffects = serde_json::from_value(serde_json::json!({
            "git_exclude_paths": [".echo/session.json"],
            "user_checkout_warning": "Echo writes .echo/session.json.",
        }))
        .unwrap();
        assert_eq!(
            older.git_exclude_paths,
            [GitExcludePath::new(".echo/session.json", "")]
        );
    }
}
