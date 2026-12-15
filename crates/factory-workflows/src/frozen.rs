//! A launch captures its transitive definition closure, never the catalog,
//! credentials, mutable provider settings or previous process handles.
use crate::{
    catalog::{Catalog, Entry},
    chart::Document,
    registry::{Kind, Operation, Registry, sites},
    step_context::is_untrusted_run_input,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

mod preflight;
pub use preflight::PlannedWork;

#[cfg(test)]
mod tests;

pub const COMPILER_FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub canonical_id: String,
    pub source: String,
    /// Used to detect edits to comments and layout as well as behavior.
    pub revision: String,
    pub execution_digest: String,
}

fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

impl Definition {
    fn capture(entry: &Entry) -> Self {
        let doc = &entry.document;
        Self {
            canonical_id: entry.canonical_id(),
            source: doc.source().to_owned(),
            revision: hash(doc.source()),
            execution_digest: doc.digest(),
        }
    }

    pub fn document(&self) -> Result<Document, String> {
        if hash(&self.source) != self.revision {
            return Err(format!("Damaged source for {}", self.canonical_id));
        }
        let doc = Document::parse(&self.source).map_err(|e| e.to_string())?;
        if self
            .canonical_id
            .split_once('/')
            .is_none_or(|(ns, id)| ns.is_empty() || id != doc.id())
            || doc.digest() != self.execution_digest
            || doc.metadata().draft
        {
            return Err(format!(
                "Invalid frozen definition for {}",
                self.canonical_id
            ));
        }
        Ok(doc)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frozen {
    pub format: u32,
    pub workflow: Definition,
    pub composites: BTreeMap<String, Definition>,
    // Exact authored source -> canonical implementation identity.
    pub bindings: BTreeMap<String, Operation>,
    pub digest: String,
}

impl Frozen {
    fn fingerprint(&self) -> String {
        let children: Vec<_> = self
            .composites
            .iter()
            .map(|(id, d)| (id, &d.execution_digest))
            .collect();
        hash(
            serde_json::to_vec(&(
                self.format,
                &self.workflow.canonical_id,
                &self.workflow.execution_digest,
                children,
                &self.bindings,
            ))
            .expect("definition identities serialize"),
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.format != COMPILER_FORMAT || self.digest != self.fingerprint() {
            return Err(
                "Unsupported workflow compiler format or mismatched execution digest".into(),
            );
        }
        self.workflow.document()?;
        for (id, child) in &self.composites {
            if id != &child.canonical_id {
                return Err(format!("Mismatched composite identity for {id}"));
            }
            child.document()?;
        }
        Ok(())
    }

    /// Take operations from the live host. Only frozen composites are
    /// registered, even if a different file now shadows the same id.
    pub fn registry(&self, live: &Registry) -> Result<Registry, String> {
        self.validate()?;
        let mut result = live.without_composites();
        for (src, operation) in &self.bindings {
            if let Operation::Composite(id) = operation {
                let child = self
                    .composites
                    .get(id)
                    .ok_or_else(|| format!("Missing frozen {id}"))?;
                let name = src
                    .strip_prefix("composite/")
                    .ok_or("Invalid composite source")?;
                result.composite(name, id, &child.document()?)?;
            }
            if &result.resolve(src)?.operation != operation {
                return Err(format!("The implementation for {src} changed"));
            }
        }
        Ok(result)
    }
}

impl Catalog {
    pub fn freeze(&self, reference: &str) -> Result<Frozen, String> {
        let entry = self
            .workflow(reference)
            .ok_or_else(|| format!("Missing workflow '{reference}'"))?;
        self.freeze_entry(entry)
    }

    /// Check the complete invocation tree of an edited workflow before publishing it.
    pub(crate) fn freeze_entry(&self, entry: &Entry) -> Result<Frozen, String> {
        let mut result = Frozen {
            format: COMPILER_FORMAT,
            workflow: Definition::capture(entry),
            composites: BTreeMap::new(),
            bindings: BTreeMap::new(),
            digest: String::new(),
        };
        let mut seen = BTreeMap::new();
        let trusted = entry
            .document
            .metadata()
            .inputs
            .iter()
            .filter(|(name, p)| p.r#type == "string" && !is_untrusted_run_input(name))
            .map(|(name, _)| name.clone())
            .collect();
        self.capture(
            entry,
            &mut result,
            &mut BTreeSet::new(),
            &mut seen,
            &trusted,
        )?;
        result.digest = result.fingerprint();
        Ok(result)
    }

    fn capture(
        &self,
        entry: &Entry,
        result: &mut Frozen,
        stack: &mut BTreeSet<String>,
        seen: &mut BTreeMap<String, BTreeSet<String>>,
        trusted: &BTreeSet<String>,
    ) -> Result<(), String> {
        let doc = &entry.document;
        if doc.metadata().draft {
            return Err(format!("{} is a draft", entry.canonical_id()));
        }
        self.registry
            .compile(doc)
            .map_err(|e| format!("{}: {e}", entry.canonical_id()))?;
        for site in sites(doc.machine())
            .into_iter()
            .filter(|s| s.kind == Kind::Invoke)
        {
            let src = site.value["src"]
                .as_str()
                .ok_or("Missing invocation source")?;
            let descriptor = self.registry.resolve(src)?;
            result
                .bindings
                .insert(src.into(), descriptor.operation.clone());
            let input = site
                .value
                .get("input")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            descriptor
                .validate(&input, trusted)
                .map_err(|e| format!("{} {}/input{e}", entry.canonical_id(), site.pointer))?;
            let Operation::Composite(id) = &descriptor.operation else {
                continue;
            };
            if stack.len() >= 64 || !stack.insert(id.clone()) {
                return Err(format!(
                    "Recursive or excessively nested composite '{id}' at {}",
                    site.pointer
                ));
            }
            let child = self
                .composite(id)
                .ok_or_else(|| format!("Missing composite '{id}'"))?;
            // A direct parameter reference can carry a trusted command
            // through a child. Constructed values and all step, context and
            // event data remain untrusted, at every nesting level.
            let mut child_trust: BTreeSet<String> = child
                .document
                .metadata()
                .inputs
                .iter()
                .filter_map(|(key, param)| {
                    if param.r#type != "string" || is_untrusted_run_input(key) {
                        return None;
                    }
                    let safe = match input.get(key) {
                        None => param.default.is_some(),
                        Some(value) => value.as_str().is_some_and(|s| {
                            !s.contains("{{")
                                || s.trim()
                                    .strip_prefix("{{")
                                    .and_then(|s| s.strip_suffix("}}"))
                                    .and_then(|s| s.trim().strip_prefix("inputs."))
                                    .is_some_and(|name| trusted.contains(name))
                        }),
                    };
                    safe.then(|| key.clone())
                })
                .collect();
            let mut visit = true;
            if let Some(prior) = seen.get(id) {
                child_trust.retain(|k| prior.contains(k));
                visit = prior != &child_trust;
            }
            if visit {
                seen.insert(id.clone(), child_trust.clone());
                result
                    .composites
                    .insert(id.clone(), Definition::capture(child));
                self.capture(child, result, stack, seen, &child_trust)?;
            }
            stack.remove(id);
        }
        Ok(())
    }
}
