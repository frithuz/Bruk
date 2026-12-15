//! A binding can only read sources approved by the projection. It cannot
//! request a recipient, set host attributes or supply a raw reference.
use super::*;
use crate::{
    NodePath,
    chart::{Diagnostic, Document, child},
    expressions::Expression,
    machine::WorkId,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DECLARATIONS: &str = "/meta/bruk/telemetry";

/// Retain source locations even for malformed types. Never include a rejected
/// value (possibly private text or credentials) in a diagnostic.
pub(crate) fn declarations(doc: &Document, raw: Value) -> Result<Declarations, Diagnostic> {
    let error = |at: &str, message| doc.diagnostic(at, message);
    // Serde also decodes structs from positional arrays. The authoring
    // format requires mappings so every field has a stable editor path.
    if !raw.is_object() {
        return Err(error(
            DECLARATIONS,
            "expected a workflow event declaration mapping",
        ));
    }
    if let Some(steps) = raw["steps"].as_object() {
        for (path, id) in steps {
            if !id.as_str().is_some_and(shared_id) {
                return Err(error(
                    &child(&format!("{DECLARATIONS}/steps"), path),
                    "invalid shared step ID",
                ));
            }
        }
    }
    if raw
        .get("workflow_id")
        .is_some_and(|v| !v.as_str().is_some_and(shared_id))
    {
        return Err(error(
            &child(DECLARATIONS, "workflow_id"),
            "invalid shared workflow ID",
        ));
    }
    if let Some(events) = raw["events"].as_object() {
        for (name, spec) in events {
            let at = child(&format!("{DECLARATIONS}/events"), name);
            if !event_name(name) {
                return Err(error(&at, "invalid or reserved event name"));
            }
            if !spec.is_object() {
                return Err(error(&at, "expected a fields mapping"));
            }
            if let Some(fields) = spec["fields"].as_object() {
                for (key, value) in fields {
                    let field_at = child(&child(&at, "fields"), key);
                    if !field_name(key) {
                        return Err(error(&field_at, "invalid or reserved event field"));
                    }
                    if serde_json::from_value::<FieldType>(value["type"].clone()).is_err() {
                        return Err(error(
                            &child(&field_at, "type"),
                            "unsupported event field type",
                        ));
                    }
                    let field: Field = serde_json::from_value(value.clone())
                        .map_err(|_| error(&field_at, "expected only type, optional and values"))?;
                    field
                        .validate()
                        .map_err(|message| error(&field_at, message))?;
                }
            }
            let event: Declaration = serde_json::from_value(spec.clone())
                .map_err(|_| error(&at, "expected only a fields mapping"))?;
            event.validate().map_err(|message| error(&at, message))?;
        }
    }
    let schema: Declarations = serde_json::from_value(raw).map_err(|_| {
        error(
            DECLARATIONS,
            "expected schema_version, optional workflow_id and steps, and events only",
        )
    })?;
    schema
        .validate()
        .map_err(|message| error(DECLARATIONS, message))?;
    Ok(schema)
}

/// Local host opt-in. Implementations must be pure and cheap. The host
/// independently verifies the version belongs to the run. Scope and source
/// checks in the compiler still apply. No methods here deliver an event.
pub trait BindingPolicy: std::fmt::Debug + Send + Sync {
    fn allows(&self, name: &str) -> bool;
    fn opaque(&self, namespace: &str, key: &str) -> String;
    fn artifact_version(&self, _run: &str, _version: &str) -> bool {
        false
    }
}

/// Local context for correlation only. Never serialize the pointer, state,
/// composite path or work ID into a log. Failure omits all bound values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub parent: NodePath,
    pub state: NodePath,
    pub pointer: String,
    pub work: Option<WorkId>,
    pub lane_id: Option<String>,
    pub name: String,
    pub kind: OccurrenceKind,
    pub provenance: Provenance,
    pub fields: Result<BTreeMap<String, Attribute>, &'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attachment {
    pub state: NodePath,
    pub pointer: String,
    pub target: String,
    pub invoke: Option<String>,
    pub name: String,
    pub kind: OccurrenceKind,
    pub provenance: Provenance,
    pub declaration: Declaration,
    pub bindings: BTreeMap<String, Expression>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub synthetic: bool,
    pub name: String,
    pub kind: OccurrenceKind,
    pub workflow_id: Option<String>,
    pub step_id: Option<String>,
    pub fields: BTreeMap<String, Attribute>,
}

const SAMPLE: &str = "11111111111111111111111111111111";

fn attribute(
    spec: &Field,
    value: &Value,
    opaque: impl FnOnce(&str) -> Option<Attribute>,
) -> Option<Attribute> {
    let result = match spec.kind {
        FieldType::Count => Attribute::Count(value.as_u64()?.try_into().ok()?),
        FieldType::Boolean => Attribute::Boolean(value.as_bool()?),
        FieldType::Category => Attribute::Category(value.as_str()?.to_owned()),
        FieldType::Reference => match value.as_u64() {
            Some(n) => opaque(&n.to_string())?,
            None => opaque(value.as_str()?)?,
        },
        FieldType::ArtifactVersion => Attribute::ArtifactVersion(value.as_str()?.to_owned()),
    };
    spec.accepts(&result).then_some(result)
}

pub(crate) fn sample(spec: &Field, value: &Value) -> Option<Attribute> {
    attribute(spec, value, |key| {
        reference("sample", "item", key, |_, _| SAMPLE.into())
    })
}

impl Attachment {
    pub(crate) fn preview(&self, schema: &Declarations) -> Preview {
        let fields = self
            .bindings
            .iter()
            .map(|(key, expression)| {
                let spec = &self.declaration.fields[key];
                let value = if expression.references().is_empty() {
                    expression
                        .evaluate(&Value::Null)
                        .ok()
                        .and_then(|v| sample(spec, &v))
                } else {
                    None
                };
                let value = value.unwrap_or_else(|| match spec.kind {
                    FieldType::Count => Attribute::Count(1),
                    FieldType::Boolean => Attribute::Boolean(true),
                    FieldType::Category => Attribute::Category(spec.values[0].clone()),
                    FieldType::Reference => Attribute::Reference(SAMPLE.into()),
                    FieldType::ArtifactVersion => {
                        Attribute::ArtifactVersion("11111111-1111-4111-8111-111111111111".into())
                    }
                });
                (key.clone(), value)
            })
            .collect();
        Preview {
            synthetic: true,
            name: self.name.clone(),
            kind: self.kind,
            fields,
            workflow_id: schema.workflow_id.clone(),
            step_id: self
                .invoke
                .as_ref()
                .and_then(|id| schema.steps.get(&self.state.child(id).to_string()))
                .cloned(),
        }
    }

    /// A private, transient interpreter emission. Only bounded values are
    /// admitted. Even valid local grouping keys must be made opaque before
    /// leaving the adapter. This data never enters context or checkpoints.
    pub(crate) fn evaluate(&self, scope: &Value) -> Option<Value> {
        let mut fields = json!({});
        for (key, expression) in &self.bindings {
            let spec = &self.declaration.fields[key];
            let value = expression
                .evaluate_optional(scope)
                .ok()?
                .unwrap_or(Value::Null);
            if spec.optional && value.is_null() {
                continue;
            }
            sample(spec, &value)?;
            fields[key] = value;
        }
        Some(fields)
    }

    pub(crate) fn bind(
        &self,
        values: &Value,
        run: &str,
        policy: &dyn BindingPolicy,
    ) -> Result<BTreeMap<String, Attribute>, &'static str> {
        let mut fields = BTreeMap::new();
        for (key, value) in values.as_object().ok_or("workflow event binding failed")? {
            let spec = self
                .declaration
                .fields
                .get(key)
                .ok_or("undeclared workflow event field")?;
            let attr = attribute(spec, value, |local| {
                reference(run, key, local, |ns, k| policy.opaque(ns, k))
            })
            .ok_or("invalid workflow event value")?;
            if let Attribute::ArtifactVersion(version) = &attr
                && !policy.artifact_version(run, version)
            {
                return Err("unavailable workflow event version");
            }
            fields.insert(key.clone(), attr);
        }
        self.declaration.validate_fields(&fields)?;
        Ok(fields)
    }
}
