//! The chart-facing surface. No destination, free-form body or host context.
use super::{Attribute, SCHEMA_VERSION, byte_limit, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_EVENTS: usize = 64;
pub const MAX_FIELDS: usize = 16;
pub const MAX_CATEGORIES: usize = 32;
pub const MAX_STEPS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declarations {
    pub schema_version: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Local invocation paths are lookup keys only and never leave the host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub steps: BTreeMap<String, String>,
    pub events: BTreeMap<String, Declaration>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub fields: BTreeMap<String, Field>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(rename = "type")]
    pub kind: FieldType,
    #[serde(default)]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Category,
    Count,
    Boolean,
    Reference,
    ArtifactVersion,
}

fn segment(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A public category, never derived from a label or a local path.
pub fn shared_id(s: &str) -> bool {
    // A public ID must never pass a recipient's opaque-only filter.
    s.len() <= 64 && !valid_id(s, 32) && s.split('.').all(segment)
}

pub fn event_name(s: &str) -> bool {
    shared_id(s)
        && s.split_once('.').is_some_and(|(namespace, _)| {
            !matches!(
                namespace,
                "run"
                    | "bruk"
                    | "otel"
                    | "trace"
                    | "span"
                    | "resource"
                    | "service"
                    | "log"
                    | "audit"
                    | "error"
                    | "gen_ai"
                    | "workflow"
            )
        })
}

// Even within the author namespace, don't allow a field to masquerade as
// host provenance, execution state, trace context or a routing directive.
pub fn field_name(s: &str) -> bool {
    s.len() <= 32
        && segment(s)
        && !matches!(
            s,
            "event_id"
                | "event_name"
                | "schema_version"
                | "kind"
                | "run_id"
                | "metadata"
                | "trace"
                | "trace_id"
                | "span_id"
                | "trace_flags"
                | "traceparent"
                | "tracestate"
                | "workflow_id"
                | "workflow_version"
                | "step_id"
                | "step_execution_id"
                | "step_attempt"
                | "attempt"
                | "attempt_id"
                | "execution_id"
                | "composite_path"
                | "lane_id"
                | "gate_id"
                | "outcome"
                | "failure"
                | "error_type"
                | "provenance"
                | "source"
                | "confidence"
                | "verified"
                | "verification"
                | "independently_verified"
                | "severity"
                | "body"
                | "timestamp"
                | "observed_timestamp"
                | "occurred_ns"
                | "observed_ns"
                | "duration_ns"
                | "provider"
                | "reported_model"
                | "agent_sha256"
                | "environment"
                | "conditions"
                | "destination"
                | "endpoint"
                | "recipient"
                | "exporter"
                | "routing"
                | "payload"
        )
}

impl Declarations {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != SCHEMA_VERSION {
            return Err("unsupported workflow event schema version");
        }
        if self.steps.len() > MAX_STEPS || self.events.len() > MAX_EVENTS {
            return Err("too many shared steps or events");
        }
        if self.workflow_id.as_deref().is_some_and(|s| !shared_id(s))
            || self.steps.iter().any(|(path, id)| {
                path.len() > 256
                    || path.contains(char::is_control)
                    || path.split('/').any(str::is_empty)
                    || !shared_id(id)
            })
        {
            return Err("invalid shared workflow or step ID");
        }
        for (name, event) in &self.events {
            if !event_name(name) {
                return Err("invalid or reserved event name");
            }
            event.validate()?;
        }
        byte_limit(self)
    }
}

impl Declaration {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.fields.len() > MAX_FIELDS {
            return Err("too many event fields");
        }
        for (key, field) in &self.fields {
            if !field_name(key) {
                return Err("invalid or reserved event field");
            }
            field.validate()?;
        }
        Ok(())
    }

    /// Check the complete binding before any recipient filters are applied.
    pub fn validate_fields(
        &self,
        fields: &BTreeMap<String, Attribute>,
    ) -> Result<(), &'static str> {
        self.validate()?;
        if fields.keys().any(|key| !self.fields.contains_key(key)) {
            return Err("undeclared event field");
        }
        for (key, spec) in &self.fields {
            match fields.get(key) {
                Some(value) if !spec.accepts(value) => return Err("invalid event field value"),
                None if !spec.optional => return Err("missing required event field"),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Field {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.kind == FieldType::Category {
            let mut seen = BTreeSet::new();
            if !(1..=MAX_CATEGORIES).contains(&self.values.len())
                || !self.values.iter().all(|s| shared_id(s) && seen.insert(s))
            {
                return Err("expected 1 to 32 distinct category IDs");
            }
        } else if !self.values.is_empty() {
            return Err("only categories can declare values");
        }
        Ok(())
    }

    pub fn accepts(&self, value: &Attribute) -> bool {
        value.valid()
            && match (self.kind, value) {
                (FieldType::Category, Attribute::Category(s)) => self.values.contains(s),
                (FieldType::Count, Attribute::Count(_))
                | (FieldType::Boolean, Attribute::Boolean(_))
                | (FieldType::Reference, Attribute::Reference(_))
                | (FieldType::ArtifactVersion, Attribute::ArtifactVersion(_)) => true,
                _ => false,
            }
    }
}
