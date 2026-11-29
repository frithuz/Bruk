//! Which agents go through their agent module, for the runner and chats.

use std::{fmt, sync::Arc};

use factory_module_api::agent::SandboxMode;
use factory_types::{ProjectSandboxMode, ProviderKind};

use crate::ModuleHost;

/// Which agents' workflow steps and chat turns go through their agent module instead of their
/// CLI, and the module host that runs them. Only builds with the `agent_modules` flag fill it in;
/// without it, every agent step and chat turn starts its agent's CLI.
#[derive(Clone, Default)]
pub struct AgentModules {
    host: Option<Arc<ModuleHost>>,
    providers: Vec<ProviderKind>,
}

impl AgentModules {
    /// No agent goes through a module.
    pub fn none() -> Self {
        Self::default()
    }

    /// `providers` are the agents whose "Use the new agent module" switch is on, and `host` the
    /// module host, `None` when it hasn't started. A step or chat turn whose agent's switch is on
    /// runs through the module or fails saying why; it never falls back to the CLI.
    pub fn new(
        host: Option<Arc<ModuleHost>>,
        providers: impl IntoIterator<Item = ProviderKind>,
    ) -> Self {
        let mut list = Vec::new();
        for provider in providers {
            if !list.contains(&provider) {
                list.push(provider);
            }
        }
        Self {
            host,
            providers: list,
        }
    }

    /// The agents whose steps and chat turns go through their module.
    pub fn providers(&self) -> &[ProviderKind] {
        &self.providers
    }

    /// Whether `provider`'s steps and chat turns go through its module (its switch is on).
    pub fn uses_module(&self, provider: ProviderKind) -> bool {
        self.providers.contains(&provider)
    }

    /// Whether `provider`'s steps and chat turns can run through its module now: its switch is on
    /// and the host has loaded the module.
    pub fn is_available(&self, provider: ProviderKind) -> bool {
        self.host_for(provider).is_ok()
    }

    /// The host that runs `provider`'s sessions, or why there is none: the host hasn't started,
    /// or no loaded module provides the agent. The reason names the agent and the switch.
    pub fn host_for(&self, provider: ProviderKind) -> Result<&Arc<ModuleHost>, String> {
        let label = provider.label();
        let Some(host) = self.host.as_ref() else {
            return Err(format!(
                "{label}'s \u{201c}Use the new agent module\u{201d} switch is on, but Bruk's module host isn't running yet. Try again in a moment, or turn the switch off in Settings \u{203a} Providers to use the {label} CLI."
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
            return Err(format!(
                "{label}'s \u{201c}Use the new agent module\u{201d} switch is on, but no agent module for {label} is loaded{why}. Turn the switch off in Settings \u{203a} Providers to use the {label} CLI."
            ));
        }
        Ok(host)
    }
}

impl fmt::Debug for AgentModules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentModules")
            .field("host", &self.host.as_ref().map(|_| "running"))
            .field("providers", &self.providers)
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
    fn an_agent_whose_switch_is_on_needs_a_running_host_with_its_module() {
        let modules = AgentModules::new(None, [ProviderKind::Claude, ProviderKind::Claude]);
        assert_eq!(modules.providers(), [ProviderKind::Claude]);
        assert!(modules.uses_module(ProviderKind::Claude));
        assert!(!modules.uses_module(ProviderKind::Codex));
        assert!(!modules.is_available(ProviderKind::Claude));
        let Err(reason) = modules.host_for(ProviderKind::Claude) else {
            panic!("no host, so no module");
        };
        assert!(reason.contains("module host isn't running"), "{reason}");
        assert!(reason.contains("Claude CLI"), "{reason}");

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            crate::ModuleHostConfig::new(dir.path().join("modules")),
            Vec::new(),
        ));
        let modules = AgentModules::new(Some(host), [ProviderKind::Codex]);
        let Err(reason) = modules.host_for(ProviderKind::Codex) else {
            panic!("no module provides Codex");
        };
        assert!(
            reason.contains("no agent module for Codex is loaded"),
            "{reason}"
        );
        assert!(AgentModules::none().providers().is_empty());
    }
}
