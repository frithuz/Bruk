//! Data returned by module.init. Handlers stay in the executable and refer
//! to descriptors by their manifest-local ID throughout this connection.

use factory_module_api::{
    IssueSourceId, StepTypeId, agent::AgentDescriptor, definitions::DefinitionBundle,
    issues::IssueSourceDescriptor, steps::StepTypeDescriptor,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Registration {
    pub agent_providers: Vec<AgentDescriptor>,
    pub issue_sources: Vec<IssueSourceDescriptor>,
    pub step_types: Vec<StepTypeDescriptor>,
    pub settings_pane: bool,
    pub commands: bool,
    pub views: bool,
    pub definitions: Option<DefinitionBundle>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub step_verifiers: Vec<StepTypeId>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub comment_verifiers: Vec<IssueSourceId>,
}

impl Registration {
    /// The host checks this independently, regardless of how a peer was built.
    pub fn check(
        &self,
        manifest: &factory_module_api::ModuleManifest,
        selected: &crate::Offer,
    ) -> Result<(), crate::RpcError> {
        use factory_module_api::definitions::DefinitionKind;
        let c = &manifest.contributions;
        let definitions = self
            .definitions
            .as_ref()
            .map(DefinitionBundle::manifest)
            .unwrap_or_default();
        let verify = selected.features.iter().any(|f| f == crate::VERIFY);
        if self.settings_pane != c.settings_pane
            || self.views == c.views.is_empty()
            || self.commands == c.commands.is_empty()
            || !same(
                self.agent_providers.iter().map(|d| &d.id),
                &c.agent_providers,
            )
            || !same(self.issue_sources.iter().map(|d| &d.id), &c.issue_sources)
            || !same(self.step_types.iter().map(|d| &d.id), &c.step_types)
            || !DefinitionKind::ALL.into_iter().all(|kind| {
                same(
                    definitions.of_kind(kind).iter(),
                    c.definitions.of_kind(kind),
                )
            })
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
