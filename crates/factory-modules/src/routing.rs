//! The module host that runs the agents, for the runner and chats.

use std::{fmt, sync::Arc};

use factory_module_api::agent::SandboxMode;
use factory_types::{ProjectSandboxMode, ProviderKind};

use crate::ModuleHost;

/// The agents the user has added in Settings › Providers, and the module host that runs their
/// workflow steps and chat turns, for the runner and chats. The host is `None` until it has
/// started.
#[derive(Clone, Default)]
pub struct AgentModules {
    host: Option<Arc<ModuleHost>>,
    agents: Vec<ProviderKind>,
}

impl AgentModules {
    /// No agents and no host.
    pub fn none() -> Self {
        Self::default()
    }

    /// `agents` are the ones the user added; `host` runs their sessions (`None` when it hasn't
    /// started yet). An agent that isn't added doesn't run, even when its module is loaded.
    pub fn new(
        host: Option<Arc<ModuleHost>>,
        agents: impl IntoIterator<Item = ProviderKind>,
    ) -> Self {
        let mut list = Vec::new();
        for agent in agents {
            if !list.contains(&agent) {
                list.push(agent);
            }
        }
        Self { host, agents: list }
    }

    /// Whether `provider`'s steps and chat turns can run now: it's added and the host has
    /// loaded its module.
    pub fn is_available(&self, provider: ProviderKind) -> bool {
        self.host_for(provider).is_ok()
    }

    /// The host that runs `provider`'s sessions, or why there is none: the agent isn't added,
    /// the host hasn't started, or no loaded module provides the agent. The reason names the
    /// agent.
    pub fn host_for(&self, provider: ProviderKind) -> Result<&Arc<ModuleHost>, String> {
        let label = provider.label();
        if !self.agents.contains(&provider) {
            return Err(format!(
                "{label} isn't added. Add it in Settings \u{203a} Providers to use it."
            ));
        }
        let Some(host) = self.host.as_ref() else {
            return Err(format!(
                "{label} can't start yet: Bruk's module host isn't running. Try again in a moment."
            ));
        };
        if !host.provides(provider.slug()) {
            let why = host
                .failures()
                .iter()
                .map(|failure| failure.error.to_string())
                .next()
                .map(|error| format!(" (a module didn't load: {error})"))
                .unwrap_or_default();
            return Err(format!("No agent module for {label} is loaded{why}."));
        }
        Ok(host)
    }
}

impl fmt::Debug for AgentModules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentModules")
            .field("host", &self.host.as_ref().map(|_| "running"))
            .field("agents", &self.agents)
            .finish()
    }
}

/// Bruk's sandbox mode as the module API names it.
pub fn sandbox_mode(mode: ProjectSandboxMode) -> SandboxMode {
    match mode {
        ProjectSandboxMode::ReadOnly => SandboxMode::ReadOnly,
        ProjectSandboxMode::WorkspaceWrite => SandboxMode::WorkspaceWrite,
        ProjectSandboxMode::FullAccess => SandboxMode::FullAccess,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_needs_adding_and_a_running_host_with_its_module() {
        let modules = AgentModules::new(None, [ProviderKind::Claude, ProviderKind::Claude]);
        assert_eq!(modules.agents, [ProviderKind::Claude]);
        assert!(!modules.is_available(ProviderKind::Claude));
        let Err(reason) = modules.host_for(ProviderKind::Claude) else {
            panic!("no host, so no module");
        };
        assert!(reason.contains("module host isn't running"), "{reason}");
        assert!(!reason.contains("CLI"), "{reason}");
        let Err(reason) = modules.host_for(ProviderKind::Codex) else {
            panic!("Codex isn't added");
        };
        assert_eq!(
            reason,
            "Codex isn't added. Add it in Settings \u{203a} Providers to use it."
        );

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            crate::ModuleHostConfig::new(dir.path().join("modules")),
            Vec::new(),
        ));
        let modules = AgentModules::new(Some(host), [ProviderKind::Codex]);
        let Err(reason) = modules.host_for(ProviderKind::Codex) else {
            panic!("no module provides Codex");
        };
        assert_eq!(reason, "No agent module for Codex is loaded.");
        assert!(AgentModules::none().agents.is_empty());
    }
}
