//! Bruk's Google Antigravity provider runs the managed CLI through `agy acp`.
//! [`home`] holds its sign-in settings and saved chats. [`launch`] applies the
//! session's repository policy to the CLI and its workers for their lifetime.

mod adapter;
mod agent;
mod home;
mod launch;
mod login;
mod release;
mod session;
mod settings;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};

use factory_acp::registry::RegistryRefresher;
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

/// Google's release feed and the host serving the checked CLI archives.
pub const NETWORK_HOSTS: &[&str] = &[release::HOST, "storage.googleapis.com"];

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
