//! Antigravity (`antigravity-acp`).
//!
//! Its modes are `default` (edits and commands ask first), `auto_edit` (edits don't) and `yolo`
//! (nothing does). It has no read-only mode and no command sandbox, and not every write asks first
//! (after a refused `create_file`, it wrote the file with `edit_file`, which didn't ask). So its
//! module leaves `enforces_read_only` off, and the host checks the workspace after each read-only
//! turn, puts back what changed and fails the step.
//!
//! Workspace-write sessions run in `default` rather than `auto_edit`: the host allows edits inside
//! the working directory and refuses the rest, which it can only do for edits that ask first.
//!
//! With no command sandbox, every command it asks to run would run with the user's full access,
//! so each one counts as escaping the sandbox ([`refine_permission`]), as Claude's do on a machine
//! where its sandbox doesn't work. In a workspace-write step the project's sandbox-escape policy
//! decides them (BRUK-89): refused under the default, asked about when the project says so
//! (BRUK-93). The settings page says so.

use factory_module_api::agent::{PermissionRequest, SandboxMode, ToolKind};

/// `default`: edits and commands ask first.
pub const MODE_DEFAULT: &str = "default";
/// `auto_edit`: edits don't ask, wherever they are. Not used.
pub const MODE_AUTO_EDIT: &str = "auto_edit";
/// `yolo`: nothing asks.
pub const MODE_YOLO: &str = "yolo";

/// The Antigravity mode for `mode`.
pub fn session_mode(mode: SandboxMode) -> &'static str {
    match mode {
        SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite => MODE_DEFAULT,
        SandboxMode::FullAccess => MODE_YOLO,
    }
}

/// Marks every command request as escaping the sandbox, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission): Antigravity
/// has no command sandbox, so an approved command runs with no sandbox at all.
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
    fn only_full_access_stops_asking() {
        assert_eq!(session_mode(SandboxMode::ReadOnly), "default");
        assert_eq!(session_mode(SandboxMode::WorkspaceWrite), "default");
        assert_eq!(session_mode(SandboxMode::FullAccess), "yolo");
    }

    #[test]
    fn every_command_leaves_the_sandbox() {
        let command = PermissionRequest::new("t1", "npm test", ToolKind::Execute);
        assert!(refine_permission(command).escapes_sandbox);
        for kind in [ToolKind::Edit, ToolKind::Read, ToolKind::Other] {
            let request = PermissionRequest::new("t2", "Something else", kind);
            assert!(!refine_permission(request).escapes_sandbox, "{kind:?}");
        }
    }
}
