//! Data returned by module.init. Handlers stay in the executable and refer
//! to descriptors by their manifest-local ID throughout this connection.

use factory_module_api::{
    IssueSourceId, StepTypeId,
    agent::{AgentDescriptor, IconRef},
    definitions::{DefinitionBundle, DefinitionKind},
    issues::IssueSourceDescriptor,
    steps::StepTypeDescriptor,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Registration {
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::provider::read_descriptor"
    )]
    pub secret_provider: Option<factory_module_api::secret_provider::ProviderDescriptor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_exporter: Option<factory_module_api::artifact::Contribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exporter: Option<factory_module_api::exporter::Contribution>,
    pub agent_providers: Vec<AgentDescriptor>,
    pub issue_sources: Vec<IssueSourceDescriptor>,
    pub step_types: Vec<StepTypeDescriptor>,
    pub settings_pane: bool,
    pub commands: bool,
    pub views: bool,
    #[serde(deserialize_with = "read_bundle")]
    pub definitions: Option<DefinitionBundle>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub step_verifiers: Vec<StepTypeId>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub comment_verifiers: Vec<IssueSourceId>,
}

/// Only declared kinds travel in a bundle. Serde normally accepts a struct
/// as an array and silently drops unknown fields. Doing that here could
/// turn a misspelled contribution into a successful empty registration.
pub(crate) fn definition_groups(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(|groups| {
        groups.keys().all(|name| {
            DefinitionKind::ALL
                .into_iter()
                .any(|kind| kind.folder() == name)
        })
    })
}

fn read_bundle<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<DefinitionBundle>, D::Error> {
    use serde::de::Error;
    let Some(raw) = Option::<serde_json::Value>::deserialize(input)? else {
        return Ok(None);
    };
    if !definition_groups(&raw)
        || !DefinitionKind::ALL.into_iter().all(|kind| {
            raw.get(kind.folder()).is_none_or(|list| {
                list.as_array()
                    .is_some_and(|sources| sources.iter().all(serde_json::Value::is_object))
            })
        })
    {
        return Err(D::Error::custom("invalid module definition bundle"));
    }
    serde_json::from_value(raw)
        .map(Some)
        .map_err(|_| D::Error::custom("invalid module definition source"))
}

fn valid_agent(agent: &AgentDescriptor) -> bool {
    let label = |text: &str| !text.trim().is_empty() && !text.contains(char::is_control);
    let badge = |text: &str| label(text) && text.chars().count() <= 2;
    let mut methods = std::collections::BTreeSet::new();
    label(&agent.name)
        && agent
            .account_methods
            .iter()
            .all(|m| label(&m.id) && methods.insert(&m.id))
        && badge(&agent.short_badge)
        && match &agent.icon {
            IconRef::Named { name } => label(name),
            IconRef::Monogram { text } => badge(text),
            IconRef::SvgTemplate { svg } => !svg.trim().is_empty(),
            _ => false,
        }
}

impl Registration {
    /// The host checks this independently, regardless of how a peer was built.
    pub fn check(
        &self,
        manifest: &factory_module_api::ModuleManifest,
        selected: &crate::Offer,
    ) -> Result<(), crate::RpcError> {
        let c = &manifest.contributions;
        let verify = selected.features.iter().any(|f| f == crate::VERIFY);
        if self.secret_provider != c.secret_provider
            || self.secret_provider.as_ref().is_some_and(|decl| {
                decl.validate().is_err()
                    || manifest.api_version < factory_module_api::ApiVersion::new(0, 11)
                    || selected.api_version < factory_module_api::ApiVersion::new(0, 11)
                    || !selected
                        .features
                        .iter()
                        .any(|f| f == crate::provider::FEATURE)
            })
            || self.artifact_exporter != c.artifact_exporter
            || self.artifact_exporter.is_some_and(|decl| {
                decl.version != factory_module_api::artifact::VERSION
                    || !manifest.grants(factory_module_api::CapabilityRequest::ArtifactExport)
                    || selected.api_version < factory_module_api::ApiVersion::new(0, 8)
                    || !selected
                        .features
                        .iter()
                        .any(|f| f == factory_module_api::artifact::FEATURE)
            })
            || self.exporter != c.exporter
            || self.exporter.is_some_and(|decl| {
                !decl.valid()
                    || decl.supports_logs()
                        && selected.api_version < factory_module_api::ApiVersion::new(0, 8)
                    || !selected.features.iter().any(|f| f == decl.feature())
            })
            || self.settings_pane != c.settings_pane
            || self.views == c.views.is_empty()
            || self.commands == c.commands.is_empty()
            || !self.agent_providers.iter().all(valid_agent)
            || (selected.api_version < factory_module_api::ApiVersion::new(0, 9)
                || manifest.api_version < factory_module_api::ApiVersion::new(0, 9))
                && self
                    .agent_providers
                    .iter()
                    .any(|agent| !agent.account_methods.is_empty())
            || !same(
                self.agent_providers.iter().map(|d| &d.id),
                &c.agent_providers,
            )
            || !same(self.issue_sources.iter().map(|d| &d.id), &c.issue_sources)
            || !same(self.step_types.iter().map(|d| &d.id), &c.step_types)
            || c.definitions
                .check(&manifest.id, self.definitions.as_ref())
                .is_err()
            || !subset(&self.comment_verifiers, &c.issue_sources)
            || !subset(&self.step_verifiers, &c.step_types)
            || !verify && (!self.comment_verifiers.is_empty() || !self.step_verifiers.is_empty())
        {
            return Err(crate::RpcError::new(
                -32602,
                "Handlers do not match the module declaration",
            ));
        }
        Ok(())
    }
}

fn same<'a, T: Ord + 'a>(received: impl ExactSizeIterator<Item = &'a T>, expected: &[T]) -> bool {
    use std::collections::BTreeSet;
    received.len() == expected.len()
        && received.collect::<BTreeSet<_>>() == expected.iter().collect()
}

fn subset<T: Ord>(received: &[T], expected: &[T]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    received
        .iter()
        .all(|id| expected.contains(id) && seen.insert(id))
}

#[test]
fn a_provider_needs_a_name_and_a_usable_badge_and_icon() {
    use factory_module_api::{AgentProviderId, ModuleId, ModuleManifest};
    let id = AgentProviderId::from_static("notes");
    let manifest = ModuleManifest::new(ModuleId::from_static("acme.notes"), "Notes", "1")
        .with_agent_provider(id.clone());
    let check = |agent| {
        Registration {
            agent_providers: vec![agent],
            ..Registration::default()
        }
        .check(&manifest, &crate::Offer::default())
    };
    let good = AgentDescriptor::new(id.clone(), "Notes", "No");
    assert!(check(good.clone()).is_ok());
    for (name, badge) in [
        (" ", "No"),
        ("Bad\nname", "X"),
        ("Notes", ""),
        ("Notes", "ABC"),
    ] {
        assert!(check(AgentDescriptor::new(id.clone(), name, badge)).is_err());
    }
    assert!(check(good.with_icon(IconRef::Monogram { text: "   ".into() })).is_err());
}
