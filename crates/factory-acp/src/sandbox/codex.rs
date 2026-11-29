//! Codex (`codex-acp`).
//!
//! - New sessions start in `agent` ("Auto review"), where a reviewer model approves actions,
//!   writes outside the workspace included, without asking. Bruk never uses it: the adapter starts
//!   sessions in `read-only` ([`INITIAL_MODE_ENV`]), and the client sets the step's mode after every
//!   open, because a reopened session comes back in its starting mode.
//! - In `read-only` and `workspace-write` the sandbox stops what isn't allowed, and the model asks
//!   to escalate: an `execute` request that, approved, runs the command with no sandbox at all,
//!   not merely with the access it lacked. Every Codex `execute` request is one, so they all get
//!   [`escapes_sandbox`](PermissionRequest::escapes_sandbox) ([`refine_permission`]).
//! - Approving an edit in `read-only` writes the file; the host refuses every edit in a read-only
//!   step.
//! - Refusing (`cancel`, its only refuse option) ends the whole turn as cancelled. The module
//!   declares `refusal_cancels_turn`, so the host prompts the agent to carry on without it.

use factory_module_api::agent::{PermissionRequest, SandboxMode, ToolKind};

/// `read-only`: the sandbox blocks every write; edits and escalations ask first.
pub const MODE_READ_ONLY: &str = "read-only";
/// `workspace-write` ("Workspace access"): edits and shell writes in the workspace, `/tmp` and
/// `$TMPDIR` don't ask; anything else asks to escalate.
pub const MODE_WORKSPACE_WRITE: &str = "workspace-write";
/// `agent-full-access` ("Full access"): nothing asks, nothing is sandboxed.
pub const MODE_FULL_ACCESS: &str = "agent-full-access";
/// `agent` ("Auto review"), where Codex's reviewer model approves actions. Never used.
pub const MODE_AUTO_REVIEW: &str = "agent";

/// The variable that sets the mode new and reopened sessions start in, and the value Bruk gives
/// it, so a session is never in [`MODE_AUTO_REVIEW`] before its mode is set.
pub const INITIAL_MODE_ENV: (&str, &str) = ("INITIAL_AGENT_MODE", MODE_READ_ONLY);

/// The Codex mode for `mode`.
pub fn session_mode(mode: SandboxMode) -> &'static str {
    match mode {
        SandboxMode::ReadOnly => MODE_READ_ONLY,
        SandboxMode::WorkspaceWrite => MODE_WORKSPACE_WRITE,
        SandboxMode::FullAccess => MODE_FULL_ACCESS,
    }
}

/// Marks every command request as escaping the sandbox, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission): Codex only asks
/// about a command to run it outside its sandbox.
pub fn refine_permission(request: PermissionRequest) -> PermissionRequest {
    if request.kind == ToolKind::Execute {
        request.with_escapes_sandbox(true)
    } else {
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bruk_mode_has_its_own_codex_mode_and_none_is_auto_review() {
        let modes = [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ]
        .map(session_mode);
        assert_eq!(modes, ["read-only", "workspace-write", "agent-full-access"]);
        assert!(!modes.contains(&MODE_AUTO_REVIEW));
        assert_eq!(INITIAL_MODE_ENV, ("INITIAL_AGENT_MODE", "read-only"));
    }

    #[test]
    fn commands_are_escalations() {
        let command = PermissionRequest::new("t1", "curl example.com", ToolKind::Execute);
        assert!(refine_permission(command).escapes_sandbox);
        let edit = PermissionRequest::new("t2", "Edit a.rs", ToolKind::Edit);
        assert!(!refine_permission(edit).escapes_sandbox);
    }
}
