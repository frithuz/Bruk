//! The modules compiled into Bruk.

use std::sync::Arc;

use factory_module_api::{Module, agent::AgentDescriptor};

/// Bruk's built-in modules, in load order: the agent modules (`factory-module-claude`,
/// `factory-module-codex`, `factory-module-antigravity`), the GitHub Issues and It's a Plan
/// sources (`factory-module-github`, `factory-module-itsaplan`), OpenRouter's model call step
/// (`factory-module-openrouter`) and the optional Langfuse exporter. Each is built against
/// `factory-module-api` exactly as a module from outside Bruk would be.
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

/// Known IDs for inspecting saved enablement without constructing modules.
pub const BUILTIN_MODULE_IDS: &[&str] = &[
    // Supplied at host startup, once the profile namespace is known.
    factory_secrets::KEYCHAIN_MODULE,
    factory_module_claude::MODULE_ID,
    factory_module_codex::MODULE_ID,
    factory_module_antigravity::MODULE_ID,
    factory_module_github::MODULE_ID,
    factory_module_itsaplan::MODULE_ID,
    factory_module_openrouter::MODULE_ID,
    #[cfg(feature = "langfuse")]
    factory_module_langfuse::MODULE_ID,
];

#[test]
fn shipped_ids_match_manifests() {
    assert_eq!(
        std::iter::once(factory_secrets::KEYCHAIN_MODULE.to_owned())
            .chain(
                builtin_modules()
                    .iter()
                    .map(|m| m.manifest().id.to_string())
            )
            .collect::<Vec<_>>(),
        BUILTIN_MODULE_IDS
    );
}

/// The built-in modules that reach nothing until Bruk asks them to (GitHub Issues and It's a Plan
/// sync only when a project does, and It's a Plan's pane asks its server only on Test Connection;
/// OpenRouter calls a model only when a step or Test Connection does, and Langfuse is off by
/// default). Isolated tests can load these modules without touching the network.
pub fn offline_builtin_modules() -> Vec<Arc<dyn Module>> {
    vec![
        Arc::new(factory_module_github::GitHubModule::new()),
        Arc::new(factory_module_itsaplan::ItsAPlanModule::new()),
        Arc::new(factory_module_openrouter::OpenRouterModule::new()),
        #[cfg(feature = "langfuse")]
        Arc::new(factory_module_langfuse::Langfuse),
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

    /// Offline modules include both built-in issue sources and the optional trace exporter.
    #[test]
    fn the_offline_built_in_modules_include_its_a_plan() {
        let modules = offline_builtin_modules();
        let ids: Vec<String> = modules
            .iter()
            .map(|module| module.manifest().id.as_str().to_owned())
            .collect();
        assert_eq!(
            ids,
            [
                "bruk.github",
                "bruk.itsaplan",
                "bruk.openrouter",
                #[cfg(feature = "langfuse")]
                "bruk.langfuse"
            ]
        );
        let sources: Vec<String> = modules
            .iter()
            .flat_map(|module| module.issue_sources())
            .map(|source| source.descriptor().id.as_str().to_owned())
            .collect();
        assert_eq!(
            sources,
            [
                factory_types::GITHUB_ISSUE_SOURCE,
                factory_types::ITS_A_PLAN_ISSUE_SOURCE
            ]
        );
    }
}
