//! Bruk's Claude agent module (`bruk.claude`, agent `claude`).
//!
//! It runs the ACP Registry's `claude-acp` entry: the standalone `claude-agent-acp` adapter, which
//! ships its own `claude` beside it, so people don't need Claude Code installed. Everything it
//! does goes through `factory-module-api` and the shared ACP client in `factory-acp`, as a module
//! from outside Bruk would. What the adapter does by default, and why each setting below is
//! needed, is in the spike notes ("Claude ACP adapter: observed behaviour and workarounds",
//! BRUK-57).
//!
//! - **Isolation.** The adapter runs with `CLAUDE_CONFIG_DIR` set to a fixed, canonical folder in
//!   the module's data folder (its keychain item is named from that path), `CLAUDE_CODE_TMPDIR` in
//!   the module's scratch area, `CLAUDE_AGENT_ACP_PROTOCOL=v1` and a shorter `MCP_TIMEOUT` (5 s unless
//!   its settings page says otherwise), with
//!   `HOME` kept and `CLAUDE_CODE_EXECUTABLE` removed, so the user's `~/.claude` never loads.
//! - **The repository's own settings.** Every session's project counts as trusted: each
//!   `session/new`, `session/load` and `session/resume` passes `settingSources: ["project",
//!   "local"]`, so the repository's settings, hooks, skills, commands and `CLAUDE.md` load, and
//!   `strictMcpConfig: true`, so its `.mcp.json` doesn't; and turns auto memory off. Bruk's own
//!   settings win where the repository's would loosen the session: its allow rules become ask
//!   rules, a repository that adds working folders keeps the session out of `acceptEdits`, and a
//!   read-only session runs none of its hooks (`disableAllHooks`), while a session that can write
//!   warns about those that can approve tool calls or run commands
//!   ([`factory_acp::sandbox::claude`]). Its deny rules can't be undone, and Claude checks them
//!   first: a session whose repository denies Bruk's own tools starts without Bruk's own MCP
//!   server, so without its subagents, and says so. A Bruk agent with
//!   `include_repo_instructions: false` passes `settingSources: []` instead, so none of the
//!   repository's settings load.
//! - **Permissions.** `<config>/settings.json` turns off `auto` and `bypassPermissions`, and each
//!   session runs in the mode [`factory_acp::sandbox::claude`] maps its sandbox mode to, with the
//!   command sandbox on where it works. In a workspace-write session its commands can use local
//!   ports and write to the session's temporary folder, their `TMPDIR`, so a test suite runs.
//! - **Sign-in** runs the terminal command the adapter lists (`--cli auth login --claudeai` or
//!   `--console`), which opens the browser itself; the login is Bruk's own, apart from the
//!   user's Claude Code. Bruk also signs Claude in with an Anthropic API key (kept in the Keychain,
//!   as `ANTHROPIC_API_KEY`), Amazon Bedrock or Google Vertex AI (with the region, profile and
//!   project on its settings page), which the adapter has no methods for: the adapter starts with
//!   them in its environment, for sessions and status checks alike, and the status checks that
//!   Claude reports using them (`credentials.rs`). Signing out forgets those and sends ACP
//!   `logout`. Removing Claude, or resetting Settings, deletes only the key
//!   (`forget_secrets`): Claude's own login stays, as what's installed does.
//! - **Cost.** Claude reports the session's running cost; each turn gets the change, marked as an
//!   estimate unless the login is an Anthropic Console one or an API key, and the total is kept
//!   per session so a reopened session's first turn is counted too.

mod adapter;
mod agent;
mod costs;
mod credentials;
mod home;
mod login;
mod native;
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

pub use agent::ClaudeAgent;

/// The module's id, which names its folder, settings and log category.
pub const MODULE_ID: &str = "bruk.claude";

/// The agent's id, which runs, chats and settings refer to it by.
pub const PROVIDER_ID: &str = "claude";

/// The adapter's entry in the ACP Registry.
pub const REGISTRY_ID: &str = "claude-acp";

/// Where the registry and the adapter's archive come from: the registry itself, and the GitHub
/// release the archive is downloaded from (and redirects to).
pub const NETWORK_HOSTS: &[&str] = &[
    REGISTRY_HOST,
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// The Claude module.
pub struct ClaudeModule {
    agent: Arc<ClaudeAgent>,
    refresher: Mutex<Option<RegistryRefresher>>,
}

impl ClaudeModule {
    pub fn new() -> Self {
        Self {
            agent: Arc::new(ClaudeAgent::new()),
            refresher: Mutex::new(None),
        }
    }
}

impl Default for ClaudeModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for ClaudeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "Claude",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description("Anthropic's Claude, over the Agent Client Protocol.")
        .with_capability(Capability::process())
        .with_capability(Capability::Storage)
        .with_capability(Capability::Settings)
        .with_capability(Capability::Secrets)
        .with_capability(Capability::network(NETWORK_HOSTS.iter().copied()))
        .with_agent_provider(AgentProviderId::from_static(PROVIDER_ID))
    }

    /// Fetches the registry now, then every hour, so the agent's status shows updates.
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        if !ctx.host().provider_logins.allows_live() {
            return Ok(());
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
