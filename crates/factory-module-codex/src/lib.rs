//! Codex over ACP, installed from the registry and run inside Bruk's private Codex home.
//!
//! Every folder a session works in is trusted, so Codex loads the repository's own `.codex`
//! config, hooks, rules and `AGENTS.md`, with Bruk's rules over them and the repository's MCP
//! servers turned off (`home`, [`factory_acp::sandbox::codex`]). A Bruk agent with
//! `include_repo_instructions: false` leaves the folders untrusted and turns hooks and
//! `AGENTS.md` off.
mod adapter;
mod agent;
mod home;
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

pub use agent::CodexAgent;

/// The module's id, which names its folder, settings and log category.
pub const MODULE_ID: &str = "bruk.codex";

/// The agent's id, which runs, chats and settings refer to it by.
pub const PROVIDER_ID: &str = "codex";

/// The adapter's entry in the ACP Registry.
pub const REGISTRY_ID: &str = "codex-acp";

/// Sources used by the ACP registry and the Node.js and pnpm installer.
pub const NETWORK_HOSTS: &[&str] = &[
    REGISTRY_HOST,
    factory_acp::toolchain::NODE_DIST_HOST,
    factory_acp::toolchain::NPM_REGISTRY_HOST,
];

/// The Codex module.
pub struct CodexModule {
    agent: Arc<CodexAgent>,
    refresher: Mutex<Option<RegistryRefresher>>,
}

impl CodexModule {
    pub fn new() -> Self {
        Self {
            agent: Arc::new(CodexAgent::new()),
            refresher: Mutex::new(None),
        }
    }
}

impl Default for CodexModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for CodexModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "Codex",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description("OpenAI's Codex, over the Agent Client Protocol.")
        .with_capability(Capability::process_with_login_shell_path())
        .with_capability(Capability::Storage)
        .with_capability(Capability::Settings)
        .with_capability(Capability::network(NETWORK_HOSTS.iter().copied()))
        .with_agent_provider(AgentProviderId::from_static(PROVIDER_ID))
    }

    /// Fetches the registry now, then every hour, so the agent's status shows updates.
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        if !ctx.host().provider_logins.allows_live() {
            return Ok(());
        }
        let refresher =
            RegistryRefresher::start(self.agent.installer.registry().clone(), ctx.clone());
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
