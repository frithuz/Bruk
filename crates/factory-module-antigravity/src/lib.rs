//! Bruk's Antigravity agent module (`bruk.antigravity`, agent `antigravity`).
//!
//! It runs the ACP Registry's `antigravity-acp` entry: Google's standalone ACP server
//! (`agy_acp_server.par` and its `localharness_external`), a different program from the `agy`
//! CLI. Everything it does goes through `factory-module-api` and the shared ACP client in
//! `factory-acp`, as a module from outside Bruk would. What the server does by default, and why
//! each workaround below is needed, is in the spike notes ("Antigravity ACP server: observed
//! behaviour and workarounds"); re-check them against a new version of the server.
//!
//! - **Isolation.** The server runs with `GEMINI_HOME` set to a private folder in the module's
//!   data folder ([`home`]), so the user's `~/.gemini` settings, global MCP servers, hooks and
//!   trust list stay out. Bruk writes `antigravity-acp/settings.json` (`auth.type` after
//!   signing in, and the Google Cloud project for Gemini Enterprise and Agent Platform).
//! - **The repository's own settings.** Every session's project counts as trusted: Bruk records
//!   every folder a session works in as trusted in `antigravity-acp/trusted_workspaces.json`, so
//!   the repository's own hooks run (outside the host's permission questions) and the server never
//!   stops a turn to ask whether to trust them. A Bruk agent with `include_repo_instructions:
//!   false` records them as untrusted instead, so the hooks don't run, and a read-only session
//!   records its working directory, where the server reads hooks from, as untrusted, so it runs
//!   none of them either (BRUK-155).
//!   A session's throwaway copy loses its entry once the session closes, and entries for folders
//!   that are gone go when the module starts ([`home::sweep_trust`]).
//! - **MCP servers.** The server never reads the repository's `.agents/mcp_config.json`, so the
//!   session's servers (with every `${VAR}` already filled in by the host) go in every
//!   `session/new` and `session/load`. The server starts them at the first prompt, not while the
//!   session opens, and one that fails to start fails every prompt, saying so only in the reply's
//!   text; the module reports it as
//!   [`AgentError::McpServerFailed`](factory_module_api::agent::AgentError) with
//!   `blocks_session`, so the host offers to start again without it ([`adapter`], [`session`]).
//! - **Sessions.** Bruk's instructions go in `_meta.antigravity.systemPrompt.append`; the model,
//!   thinking level and mode go through the session's config options (`model`,
//!   `thinking_level`, `mode`), the mode from [`factory_acp::sandbox::antigravity`]. It loads
//!   the repository's `GEMINI.md` and `AGENTS.md` by itself.
//! - **Workspaces.** Each session writes `skills/system/run-workflow/SKILL.md` where it works, in
//!   a worktree or the user's own checkout alike: the host hides it from git, saying why in the
//!   exclude file, doesn't open a session where the repository tracks a file at that path, and
//!   deletes it from the user's own checkout once the last session using the folder has closed.
//! - **Read-only.** It has no read-only mode and not every write asks, so the host refuses its
//!   edits and commands in read-only sessions, and runs those that share their folder with people
//!   or other sessions (a chat in the checkout, a step of a run without worktrees, a subagent) in
//!   a throwaway copy of it, removed once the session closes. One in a worktree of its own is
//!   checked afterwards instead, and what changed put back.
//! - **Commands.** It has no command sandbox, so every command it asks to run is a sandbox escape
//!   ([`factory_acp::sandbox::antigravity::refine_permission`]): in a workspace-write step the
//!   project's sandbox-escape policy refuses it or asks people about it, and the settings page
//!   says so.
//! - **Sign-in** is the client's default: `authenticate`, whose Google sign-in URL on stderr Bruk
//!   opens. The login lives in the login keychain, machine-wide, whatever `GEMINI_HOME` says, so
//!   another app that runs the server can sign it out. The server has no `auth/status` and nothing
//!   short of a prompt proves the login, so while `settings.json` names a method the status is
//!   signed in once a turn has worked since launch or the last sign-in, and unknown before; a
//!   session that finds the login gone (ACP's `-32000` for a reason signing in fixes, never an
//!   error's wording; a reply saying its model calls lost the login; or a Google sign-in the server
//!   starts by itself) forgets the method, unless it was signed in or out since the session opened,
//!   and says where to sign in again ([`login`]). Its other `-32000`s (a Gemini Enterprise
//!   licence, a settings problem) fail as errors.
//! - **No browser from a session.** A login the server can't refresh makes it start a Google
//!   sign-in by itself, in the browser, and wait 300 s. A session's server runs with `BROWSER` set
//!   to `/usr/bin/true`, which Python's `webbrowser` runs instead, and is stopped as soon as it
//!   prints its sign-in prompt ([`adapter`]), so the session finds the login gone at once.
//! - **Logs.** Its Python `SyntaxWarning`s at every start are left out.

mod adapter;
mod agent;
mod home;
mod login;
mod session;
mod settings;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};

use factory_acp::registry::{REGISTRY_HOST, RegistryRefresher};
use factory_module_api::{
    AgentProviderId, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::AgentProvider,
};

pub use agent::AntigravityAgent;
pub use settings::MODELS;

/// The module's id, which names its folder, settings and log category.
pub const MODULE_ID: &str = "bruk.antigravity";

/// The agent's id, which runs, chats and settings refer to it by.
pub const PROVIDER_ID: &str = "antigravity";

/// The server's entry in the ACP Registry.
pub const REGISTRY_ID: &str = "antigravity-acp";

/// Where the registry and the server's archive come from.
pub const NETWORK_HOSTS: &[&str] = &[REGISTRY_HOST, "dl.google.com"];

/// The Antigravity module.
pub struct AntigravityModule {
    agent: Arc<AntigravityAgent>,
    refresher: Mutex<Option<RegistryRefresher>>,
}

impl AntigravityModule {
    pub fn new() -> Self {
        Self {
            agent: Arc::new(AntigravityAgent::new()),
            refresher: Mutex::new(None),
        }
    }
}

impl Default for AntigravityModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for AntigravityModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "Antigravity",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description("Google's Antigravity, over the Agent Client Protocol.")
        .with_capability(Capability::process())
        .with_capability(Capability::Storage)
        .with_capability(Capability::Settings)
        .with_capability(Capability::network(NETWORK_HOSTS.iter().copied()))
        .with_agent_provider(AgentProviderId::from_static(PROVIDER_ID))
    }

    /// Fetches the registry now, then every hour, so the agent's status shows updates, and drops
    /// the trust entries of folders that are gone, such as throwaway copies Bruk didn't get to
    /// remove before it last quit (BRUK-150).
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        match home::sweep_trust(ctx) {
            Ok(0) => {}
            Ok(swept) => ctx.log().info(
                "trust",
                &format!("dropped the trust entries of {swept} folders that are gone"),
            ),
            Err(err) => ctx.log().warn(
                "trust",
                &format!("couldn't drop the trust entries of folders that are gone: {err}"),
            ),
        }
        let refresher = RegistryRefresher::start(self.agent.registry().clone(), ctx.clone());
        let previous = self
            .refresher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(refresher);
        if let Some(previous) = previous {
            previous.stop();
        }
        Ok(())
    }

    fn shutdown(&self) -> Result<(), ModuleError> {
        let refresher = self
            .refresher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(refresher) = refresher {
            refresher.stop();
        }
        Ok(())
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![self.agent.clone()]
    }
}
