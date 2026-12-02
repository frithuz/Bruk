//! The modules compiled into Bruk.

use std::sync::Arc;

use factory_module_api::{Module, agent::AgentDescriptor};

/// Bruk's built-in modules, in load order: the agent modules (`factory-module-claude`,
/// `factory-module-codex`, `factory-module-antigravity`), the GitHub Issues source
/// (`factory-module-github`) and OpenRouter's model call step (`factory-module-openrouter`), each
/// built against `factory-module-api` exactly as a module from outside Bruk would be.
///
/// Built-in modules are trusted: they may ask for network access to any host. Everything else
/// about them is checked the same way as for any module.
pub fn builtin_modules() -> Vec<Arc<dyn Module>> {
    let mut modules: Vec<Arc<dyn Module>> = vec![
        Arc::new(factory_module_claude::ClaudeModule::new()),
        Arc::new(factory_module_codex::CodexModule::new()),
        Arc::new(factory_module_antigravity::AntigravityModule::new()),
    ];
    modules.extend(offline_builtin_modules());
    modules
}

/// The built-in modules that reach nothing until Bruk asks them to (GitHub Issues syncs only when
/// a project does, OpenRouter calls a model only when a step or Test Connection does): the ones
/// isolated tests can load without touching the network.
pub fn offline_builtin_modules() -> Vec<Arc<dyn Module>> {
    vec![
        Arc::new(factory_module_github::GitHubModule::new()),
        Arc::new(factory_module_openrouter::OpenRouterModule::new()),
    ]
}

/// What the agents of Bruk's built-in modules say about themselves, read without loading the
/// modules: Bruk's own agents describe themselves as soon as they're made, so Bruk can show their
/// names and badges before the module host has started. Any other module's agent is described once
/// the host has loaded it.
pub fn builtin_agent_descriptors() -> Vec<AgentDescriptor> {
    builtin_modules()
        .iter()
        .flat_map(|module| module.agent_providers())
        .map(|agent| agent.descriptor())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_agents_describe_themselves_before_loading() {
        let named: Vec<(String, String, String)> = builtin_agent_descriptors()
            .into_iter()
            .map(|agent| (agent.id.into_string(), agent.name, agent.short_badge))
            .collect();
        let expected = [
            ("claude", "Claude", "Cl"),
            ("codex", "Codex", "Cx"),
            ("antigravity", "Antigravity", "Ag"),
        ]
        .map(|(id, name, badge)| (id.to_owned(), name.to_owned(), badge.to_owned()));
        assert_eq!(named, expected);
    }
}
