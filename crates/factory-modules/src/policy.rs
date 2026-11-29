//! Bruk's permission policy: how the host answers an agent's permission requests from the step's
//! or chat's [`SandboxMode`] (BRUK-13).
//!
//! | Mode | Allowed | Refused |
//! |---|---|---|
//! | Read-only | reads, searches, fetches, other tools | edits, deletes, moves, commands, network access (`network_host`), sandbox escapes |
//! | Workspace write | the above, edits inside the working directory, sandboxed commands | edits elsewhere or to unnamed files, network access, sandbox escapes |
//! | Full access | everything | — |
//!
//! Every mode refuses [`ToolKind::SwitchMode`]: the step's mode decides what the agent may do,
//! so the agent can't switch itself into another one.
//!
//! The policy is the same for every agent. Each agent module runs its agent in the mode that
//! asks about what the policy decides, and fills in [`PermissionRequest::network_host`] and
//! [`PermissionRequest::escapes_sandbox`] from the agent's own input; `factory_acp::sandbox` has
//! that mapping for Claude, Codex and Antigravity. The policy reads only a request's
//! structured fields, never its `raw_input`, and never chooses an option that lasts beyond the
//! request: it allows with [`PermissionOptionKind::AllowOnce`] and refuses with
//! [`PermissionOptionKind::RejectOnce`] (or no answer, when the agent offers no such option).

use std::{
    io,
    path::{Component, Path, PathBuf},
};

use factory_module_api::agent::{
    PermissionDecision, PermissionOptionKind, PermissionRequest, SandboxMode, ToolKind,
};

/// What the policy needs to know about the session.
#[derive(Debug, Clone)]
pub struct PolicyContext {
    sandbox_mode: SandboxMode,
    /// Canonical when it exists.
    working_dir: PathBuf,
}

impl PolicyContext {
    pub fn new(sandbox_mode: SandboxMode, working_dir: impl Into<PathBuf>) -> Self {
        let working_dir = working_dir.into();
        let working_dir = working_dir.canonicalize().unwrap_or(working_dir);
        Self {
            sandbox_mode,
            working_dir,
        }
    }

    pub fn sandbox_mode(&self) -> SandboxMode {
        self.sandbox_mode
    }
}

/// The policy's verdict on a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Refused, with the reason, for the transcript and for the agent's follow-up prompt.
    Refuse(String),
}

fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "reading files",
        ToolKind::Edit => "editing files",
        ToolKind::Delete => "deleting files",
        ToolKind::Move => "moving files",
        ToolKind::Search => "searching",
        ToolKind::Execute => "running commands",
        ToolKind::Think => "thinking",
        ToolKind::Fetch => "fetching",
        ToolKind::SwitchMode => "switching modes",
        _ => "this tool",
    }
}

/// Decides `request` from the session's mode.
pub fn evaluate(request: &PermissionRequest, ctx: &PolicyContext) -> Verdict {
    if request.kind.always_refused() {
        return Verdict::Refuse(
            "the agent can't switch to another mode: the step's mode decides what it may do"
                .to_owned(),
        );
    }
    let mode = ctx.sandbox_mode;
    match mode {
        SandboxMode::FullAccess => Verdict::Allow,
        SandboxMode::ReadOnly => {
            if request.kind.changes_things() {
                return Verdict::Refuse(format!(
                    "{} isn't allowed in a read-only step",
                    capitalized(kind_label(request.kind))
                ));
            }
            refuse_network_and_escapes(request, mode).unwrap_or(Verdict::Allow)
        }
        SandboxMode::WorkspaceWrite => {
            if let Some(refused) = refuse_network_and_escapes(request, mode) {
                return refused;
            }
            if matches!(
                request.kind,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move
            ) {
                let paths: Vec<&Path> = request
                    .locations
                    .iter()
                    .map(|location| location.path.as_path())
                    .chain(request.diffs.iter().map(|diff| diff.path.as_path()))
                    .collect();
                if paths.is_empty() {
                    return Verdict::Refuse(format!(
                        "{} without saying which files isn't allowed in a workspace-write step",
                        capitalized(kind_label(request.kind))
                    ));
                }
                if let Some(outside) = paths.iter().find(|path| !is_inside(&ctx.working_dir, path))
                {
                    return Verdict::Refuse(format!(
                        "{} is outside the working directory, and a workspace-write step only changes files inside it",
                        outside.display()
                    ));
                }
            }
            Verdict::Allow
        }
    }
}

/// Network requests and sandbox escapes, refused in every mode but full access. Until Bruk can
/// ask people about them (BRUK-89), they fail closed.
fn refuse_network_and_escapes(request: &PermissionRequest, mode: SandboxMode) -> Option<Verdict> {
    let mode = mode.label().to_ascii_lowercase();
    if let Some(host) = &request.network_host {
        return Some(Verdict::Refuse(format!(
            "network access to {host} isn't allowed in a {mode} step"
        )));
    }
    if request.escapes_sandbox {
        return Some(Verdict::Refuse(format!(
            "running outside the agent's sandbox isn't allowed in a {mode} step"
        )));
    }
    None
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The answer for `request`, and the reason when it is a refusal.
pub fn decide(
    request: &PermissionRequest,
    ctx: &PolicyContext,
) -> (PermissionDecision, Option<String>) {
    match evaluate(request, ctx) {
        Verdict::Allow => match request.option(PermissionOptionKind::AllowOnce) {
            Some(option) => (PermissionDecision::selected(&option.id), None),
            None => (
                request.choose(&[PermissionOptionKind::RejectOnce]),
                Some(
                    "the agent only offered to allow this from now on, which Bruk never chooses on its own"
                        .to_owned(),
                ),
            ),
        },
        Verdict::Refuse(reason) => (
            request.choose(&[PermissionOptionKind::RejectOnce]),
            Some(reason),
        ),
    }
}

/// Whether `path` (relative paths are taken from `root`) is inside `root`, following symlinks as
/// far as the path exists. `root` must be canonical.
pub(crate) fn is_inside(root: &Path, path: &Path) -> bool {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let Some(normalized) = normalize(&joined) else {
        return false;
    };
    match canonicalize_existing(&normalized) {
        Ok(resolved) => resolved.starts_with(root),
        Err(_) => false,
    }
}

/// Removes `.` and resolves `..` lexically; `None` if `..` climbs past the root.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// The path with its longest existing prefix canonicalized.
fn canonicalize_existing(path: &Path) -> io::Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        match existing.canonicalize() {
            Ok(canonical) => {
                return Ok(rest
                    .into_iter()
                    .rev()
                    .fold(canonical, |path, name: std::ffi::OsString| path.join(name)));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name().map(ToOwned::to_owned) else {
                    return Err(err);
                };
                rest.push(name);
                if !existing.pop() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::{FileDiff, FileLocation, PermissionOption};

    use super::*;

    fn request(kind: ToolKind) -> PermissionRequest {
        PermissionRequest::new("call-1", "Do it", kind)
            .with_option(PermissionOption::new(
                "always",
                "Always allow",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "once",
                "Allow",
                PermissionOptionKind::AllowOnce,
            ))
            .with_option(PermissionOption::new(
                "reject",
                "Reject",
                PermissionOptionKind::RejectOnce,
            ))
            .with_option(PermissionOption::new(
                "never",
                "Never",
                PermissionOptionKind::RejectAlways,
            ))
    }

    fn ctx(mode: SandboxMode, dir: &Path) -> PolicyContext {
        PolicyContext::new(mode, dir)
    }

    fn allowed(decision: &PermissionDecision) -> bool {
        *decision == PermissionDecision::selected("once")
    }

    fn refused(decision: &PermissionDecision) -> bool {
        *decision == PermissionDecision::selected("reject")
    }

    #[test]
    fn switching_modes_is_refused_in_every_mode() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let (decision, reason) = decide(&request(ToolKind::SwitchMode), &ctx(mode, dir.path()));
            assert!(refused(&decision), "{mode:?}");
            assert!(reason.is_some());
        }
    }

    #[test]
    fn read_only_refuses_changes_network_and_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::ReadOnly, dir.path());
        for kind in [
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Execute,
        ] {
            assert!(refused(&decide(&request(kind), &ctx).0), "{kind:?}");
        }
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Think,
            ToolKind::Fetch,
            ToolKind::Other,
        ] {
            assert!(allowed(&decide(&request(kind), &ctx).0), "{kind:?}");
        }
        let network = request(ToolKind::Other).with_network_host("api.example.com");
        assert!(refused(&decide(&network, &ctx).0));
        let escape = request(ToolKind::Read).with_escapes_sandbox(true);
        assert!(refused(&decide(&escape, &ctx).0));
    }

    #[test]
    fn workspace_write_allows_edits_inside_the_working_directory_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path());

        let inside =
            request(ToolKind::Edit).with_location(FileLocation::new(dir.path().join("src/new.rs")));
        assert!(allowed(&decide(&inside, &ctx).0));
        let relative =
            request(ToolKind::Edit).with_diff(FileDiff::new("src/lib.rs", "fn main() {}"));
        assert!(allowed(&decide(&relative, &ctx).0));

        let outside = request(ToolKind::Edit).with_location(FileLocation::new("/etc/hosts"));
        let (decision, reason) = decide(&outside, &ctx);
        assert!(refused(&decision));
        assert!(reason.unwrap().contains("/etc/hosts"));
        let climbing = request(ToolKind::Delete).with_location(FileLocation::new("src/../../x"));
        assert!(refused(&decide(&climbing, &ctx).0));
        let unnamed = request(ToolKind::Edit);
        assert!(refused(&decide(&unnamed, &ctx).0));

        assert!(allowed(&decide(&request(ToolKind::Execute), &ctx).0));
        let escalation = request(ToolKind::Execute).with_escapes_sandbox(true);
        assert!(refused(&decide(&escalation, &ctx).0));
        let network = request(ToolKind::Other).with_network_host("registry.npmjs.org");
        assert!(refused(&decide(&network, &ctx).0));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_workspace_counts_as_outside() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path());
        let edit = request(ToolKind::Edit).with_location(FileLocation::new("link/file"));
        assert!(refused(&decide(&edit, &ctx).0));
    }

    #[test]
    fn full_access_allows_everything_but_mode_switches() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::FullAccess, dir.path());
        let anything = request(ToolKind::Execute)
            .with_escapes_sandbox(true)
            .with_network_host("example.com");
        assert!(allowed(&decide(&anything, &ctx).0));
    }

    #[test]
    fn persistent_options_are_never_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::FullAccess, dir.path());
        let only_always = PermissionRequest::new("c", "t", ToolKind::Execute)
            .with_option(PermissionOption::new(
                "always",
                "Always",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "never",
                "Never",
                PermissionOptionKind::RejectAlways,
            ));
        let (decision, reason) = decide(&only_always, &ctx);
        assert_eq!(decision, PermissionDecision::Cancelled);
        assert!(reason.is_some());
    }
}
