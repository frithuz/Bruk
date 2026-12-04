//! The built-in agents' tool lists on each agent, as the agents' modules apply them (BRUK-132):
//! Codex starts their sessions without a warning about the lists, Claude is held to all of them,
//! and Claude's workspace-write sessions keep `acceptEdits` only for those that allow every command.

use factory_acp::{sandbox::claude::ClaudeSandbox, tools};
use factory_module_api::{
    agent::{SandboxMode, SessionStartRequest, ToolPolicy},
    services::SessionEnvToken,
};
use factory_workflows::definitions::BrukCatalog;

const MODES: [SandboxMode; 3] = [
    SandboxMode::ReadOnly,
    SandboxMode::WorkspaceWrite,
    SandboxMode::FullAccess,
];

/// Each built-in agent's id and tool lists.
fn built_in_agents() -> Vec<(String, ToolPolicy)> {
    BrukCatalog::builtin_only()
        .effective_agents()
        .into_iter()
        .map(|agent| (agent.id.clone(), ToolPolicy::from(&agent.tools)))
        .collect()
}

#[test]
fn the_built_in_agents_run_on_codex_and_claude_without_warnings() {
    let agents = built_in_agents();
    let ids: Vec<&str> = agents.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["implementer", "planner", "pr-author", "reviewer"]);
    for (id, lists) in &agents {
        assert!(!lists.allow.is_empty(), "{id} has an allow list");
        // In their own mode, and in any a chat's access puts over it.
        for mode in MODES {
            let request = SessionStartRequest::new("/w", mode, SessionEnvToken::new("t"))
                .with_tool_policy(lists.clone());
            assert_eq!(
                tools::codex_gaps(&request).warning("Codex"),
                None,
                "{id} {mode:?}"
            );
        }
        assert_eq!(tools::claude::gaps(lists).warning("Claude"), None, "{id}");
    }
}

#[test]
fn claude_keeps_accept_edits_only_for_the_built_in_agents_that_allow_every_command() {
    let claude = ClaudeSandbox::new(true);
    let modes: Vec<(String, &str)> = built_in_agents()
        .into_iter()
        .map(|(id, lists)| (id, claude.session_mode(SandboxMode::WorkspaceWrite, &lists)))
        .collect();
    assert_eq!(
        modes,
        [
            ("implementer".to_owned(), "acceptEdits"),
            ("planner".to_owned(), "default"),
            ("pr-author".to_owned(), "acceptEdits"),
            ("reviewer".to_owned(), "default"),
        ]
    );
}
