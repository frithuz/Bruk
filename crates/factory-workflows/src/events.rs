//! Build the definition portion of the host's launch snapshot directly
//! from the frozen machine and resolved catalog. No filesystem reads.
mod bindings;
use crate::{
    BrukCatalog, ResolvedAgent, SkillDef,
    frozen::{Definition, Frozen},
};
pub use bindings::*;
pub use factory_module_api::telemetry::workflow::*;
use serde::Serialize;
use sha2::{Digest, Sha256};

impl Frozen {
    /// The caller supplies approved IDs or profile-scoped opaque IDs. Never
    /// substitute a catalog key, source path or display name for a missing ID.
    pub fn launch_metadata(
        &self,
        mut identify: impl FnMut(&Definition) -> Option<String>,
    ) -> RunMetadata {
        let mut chart = |d: &Definition| Chart {
            id: identify(d),
            source_sha256: Some(d.revision.clone()),
            execution_sha256: Some(d.execution_digest.clone()),
        };
        RunMetadata {
            partial: self.composites.len() > MAX_ITEMS,
            workflow: Some(chart(&self.workflow)),
            composites: self
                .composites
                .values()
                .take(MAX_ITEMS)
                .map(chart)
                .collect(),
            frozen_execution_sha256: Some(self.digest.clone()),
            bruk_version: Some(factory_types::BRUK_APP_VERSION.into()),
            ..Default::default()
        }
    }
}

fn digest(definition: &impl Serialize) -> Option<String> {
    let bytes = serde_json::to_vec(definition).ok()?;
    Some(hex::encode(Sha256::digest(bytes)))
}

/// Include inherited definitions in root-to-leaf order, before rendering
/// instructions or mixing in any run inputs, live settings or secrets.
pub fn agent_sha256(catalog: &BrukCatalog, agent: &ResolvedAgent) -> Option<String> {
    let lineage = agent
        .lineage
        .iter()
        .map(|id| catalog.raw_agent(id))
        .collect::<Option<Vec<_>>>()?;
    if lineage.is_empty() {
        return None;
    }
    // Without files this is what it was before agents could include any.
    if agent.include_files.is_empty() {
        return digest(&lineage);
    }
    let files = agent
        .include_files
        .iter()
        .map(|file| catalog.included_files.text(&file.path).ok())
        .collect::<Option<Vec<_>>>()?;
    digest(&(lineage, files))
}

pub fn skill_sha256(skill: &SkillDef) -> Option<String> {
    digest(skill)
}

/// Scope a grouping key to a run and field, independent of the event or
/// attempt. Use the host's profile-specific opaque ID generator, even when
/// traces are disabled. A binding must first establish the key's source.
pub fn reference(
    run: &str,
    field: &str,
    key: &str,
    opaque: impl FnOnce(&str, &str) -> String,
) -> Option<Attribute> {
    if run.is_empty()
        || !field_name(field)
        || key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return None;
    }
    let scoped = serde_json::to_string(&(run, field, key)).ok()?;
    let value = Attribute::Reference(opaque("workflow.reference.v1", &scoped));
    value.valid().then_some(value)
}
