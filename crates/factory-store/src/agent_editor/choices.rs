//! What the selected project has for an agent to name, and the names people know those by.

use factory_types::AgentProviderId;
use factory_workflows::{BrukCatalog, agent_draft::short_reference, definitions::DefinitionOrigin};

use super::{agent_inherited, with_active_catalog, with_agent_editor};
use crate::{active_project_settings, provider_effort_options, provider_model_options};

/// Something an agent can name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// What goes in the agent's file. One of the project's own needs no namespace.
    pub reference: String,
    pub name: String,
    /// Where it's from, as its badge says.
    pub origin: String,
}

impl Reference {
    fn new(id: &str, name: &str, origin: &DefinitionOrigin) -> Self {
        Self {
            reference: if origin.is_read_only() {
                origin.canonical_id(id)
            } else {
                id.to_owned()
            },
            name: name.to_owned(),
            origin: origin.badge_label(),
        }
    }
}

/// The agents the one in the editor can be based on, or start as a subagent. One it's used in
/// place of is there too, itself isn't.
pub fn agent_choices() -> Vec<Reference> {
    let Some(draft) = with_agent_editor(|open| open.draft.agent.clone()) else {
        return Vec::new();
    };
    let own = draft.canonical_id();
    with_active_catalog(|catalog| {
        catalog
            .effective_agents()
            .into_iter()
            .filter_map(|agent| {
                if agent.canonical_id() == own {
                    catalog.shadowed_agent(agent)
                } else {
                    Some(agent)
                }
            })
            .map(|agent| Reference::new(&agent.id, &agent.name, &agent.origin))
            .collect()
    })
}

pub fn agent_skill_choices() -> Vec<Reference> {
    with_active_catalog(|catalog| {
        catalog
            .effective_skills()
            .into_iter()
            .map(|skill| Reference::new(&skill.id, &skill.name, &skill.origin))
            .collect()
    })
}

/// The names of the servers in the project's MCP file.
pub fn agent_mcp_choices() -> Vec<Reference> {
    with_active_catalog(|catalog| {
        catalog
            .project_mcp
            .config()
            .map_or_else(Vec::new, |config| {
                config
                    .servers
                    .iter()
                    .map(|server| Reference {
                        reference: server.name.clone(),
                        name: server.name.clone(),
                        origin: "MCP server".to_owned(),
                    })
                    .collect()
            })
    })
}

fn find_agent(catalog: &BrukCatalog, reference: &str) -> Option<Reference> {
    catalog
        .raw_agent(reference)
        .map(|agent| Reference::new(&agent.id, &agent.name, &agent.origin))
}

/// The agent `reference` names, while the project has it.
pub fn find_agent_reference(reference: &str) -> Option<Reference> {
    with_active_catalog(|catalog| find_agent(catalog, reference))
}

/// The skill `reference` names, while the project has it.
pub fn find_skill_reference(reference: &str) -> Option<Reference> {
    with_active_catalog(|catalog| {
        catalog
            .resolve_skill(reference)
            .map(|skill| Reference::new(&skill.id, &skill.name, &skill.origin))
    })
}

/// The name of the agent `reference`, or its id when the project doesn't have it.
pub fn agent_name(reference: &str) -> String {
    find_agent_reference(reference).map_or_else(|| short_reference(reference), |agent| agent.name)
}

/// The provider the agent in the editor runs with: a base's, its own, or the project's.
pub fn agent_provider() -> AgentProviderId {
    agent_inherited()
        .provider
        .map(|inherited| inherited.value)
        .or_else(|| with_agent_editor(|open| open.draft.agent.provider.clone()).flatten())
        .unwrap_or_else(|| active_project_settings().default_provider)
}

/// The models that provider listed, as `(value, name)`. None while it isn't set up.
pub fn agent_model_choices() -> Vec<(String, String)> {
    provider_model_options(&agent_provider())
}

pub fn agent_effort_choices() -> Vec<(String, String)> {
    provider_effort_options(&agent_provider())
}
