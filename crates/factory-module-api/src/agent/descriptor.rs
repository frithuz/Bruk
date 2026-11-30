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
    /// [`UsageReport::cost_micros`](super::UsageReport::cost_micros) is filled in, so budgets
    /// can be shown in money. Costs worked out from list prices are marked with
    /// [`UsageReport::cost_is_estimate`](super::UsageReport::cost_is_estimate). Without it, the
    /// host estimates each turn's cost from its own price list when it knows the model's prices.
    pub supports_cost_reporting: bool,
    /// [`UsageReport`](super::UsageReport)s carry the context window's size and use.
    pub supports_context_window: bool,
    pub supports_mcp_stdio: bool,
    pub supports_mcp_http: bool,
    pub supports_mcp_sse: bool,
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
    pub supports_sign_out: bool,
    pub supports_version_pinning: bool,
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
    with_command_sandbox(supports_command_sandbox): exact bool;
    with_enforced_read_only(enforces_read_only): exact bool;
    with_sign_out(supports_sign_out): exact bool;
    with_version_pinning(supports_version_pinning): exact bool;
    with_rollback(supports_rollback): exact bool;
    with_prompt(prompt): exact PromptCapabilities;
});

/// What running the agent leaves in a workspace, so the host can prepare for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct WorkspaceSideEffects {
    /// Paths, relative to the working directory, the host adds to a worktree's
    /// `.git/info/exclude` before the agent starts.
    pub git_exclude_paths: Vec<String>,
    /// Shown before the agent runs in the user's own checkout rather than a worktree.
    pub user_checkout_warning: Option<String>,
}

impl WorkspaceSideEffects {
    pub fn new() -> Self {
        Self::default()
    }
}

setters!(WorkspaceSideEffects {
    with_git_exclude_path(git_exclude_paths): push String;
    with_user_checkout_warning(user_checkout_warning): some String;
});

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
        }
    }
}

setters!(AgentDescriptor {
    with_icon(icon): exact IconRef;
    with_description(description): into String;
    with_terms_url(terms_url): some String;
    with_license_name(license_name): some String;
    with_capabilities(capabilities): exact AgentCapabilities;
    with_side_effects(side_effects): exact WorkspaceSideEffects;
    with_caveat(caveats): push Notice;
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
}
