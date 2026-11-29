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
//! Approved commands run without a sandbox; the settings page says so (BRUK-62).

use factory_module_api::agent::SandboxMode;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_access_stops_asking() {
        assert_eq!(session_mode(SandboxMode::ReadOnly), "default");
        assert_eq!(session_mode(SandboxMode::WorkspaceWrite), "default");
        assert_eq!(session_mode(SandboxMode::FullAccess), "yolo");
    }
}
