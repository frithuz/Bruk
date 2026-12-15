//! Workflow Logs v1. Declarations describe a fixed event structure. Only
//! the host constructs a record, including its occurrence and provenance.
//! No variant here subscribes a module to a signal.
use super::{Failure, Outcome, SpanContext, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod declarations;
mod metadata;
pub use declarations::*;
pub use metadata::*;

pub const SCHEMA_VERSION: u16 = 1;
pub const METADATA_EVENT: &str = "run.metadata";
pub const SEVERITY_NUMBER: u8 = 9; // INFO
pub const MAX_BYTES: usize = 64 * 1024;

fn byte_limit(value: &impl Serialize) -> Result<(), &'static str> {
    if serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_BYTES) {
        Ok(())
    } else {
        Err("workflow event exceeds 64 KiB")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema_version: u16,
    pub event_id: String,
    pub run_id: String,
    pub occurred_ns: u64,
    pub observed_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<SpanContext>,
    pub data: Data,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Data {
    #[serde(rename = "run.metadata")]
    Metadata(Box<RunMetadata>),
    Event(Box<Occurrence>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Occurrence {
    pub name: String,
    pub kind: OccurrenceKind,
    pub provenance: Provenance,
    pub execution: Execution,
    pub fields: BTreeMap<String, Attribute>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceKind {
    Completion,
    Transition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    WorkflowAssertion,
    AgentClaim,
    OperatorChoice,
    HostObservation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribute {
    Category(String),
    Count(u32),
    Boolean(bool),
    /// A host-issued, run-scoped grouping key.
    Reference(String),
    /// A host-resolved version from the visible artifacts of this run.
    ArtifactVersion(String),
}

impl Attribute {
    pub fn valid(&self) -> bool {
        match self {
            Self::Category(s) => shared_id(s),
            Self::Reference(s) => valid_id(s, 32),
            Self::ArtifactVersion(s) => {
                crate::artifact::valid_uuid(s) && s.bytes().any(|b| !matches!(b, b'0' | b'-'))
            }
            Self::Count(_) | Self::Boolean(_) => true,
        }
    }
}

/// Actual observations are independent of the launch snapshot. Join to
/// accounting spans by run and step execution instead of copying usage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Execution {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_attempt: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub composite_path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<Environment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Conditions>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Local,
    Remote,
}

fn identity(s: &str) -> bool {
    shared_id(s) || valid_id(s, 32)
}

impl Execution {
    fn valid(&self) -> bool {
        self.workflow_id.as_deref().is_none_or(identity)
            && self
                .workflow_version
                .as_ref()
                .is_none_or(|s| valid_id(s, 32))
            && self.step_id.as_deref().is_none_or(identity)
            && self
                .step_execution_id
                .as_ref()
                .is_none_or(|s| valid_id(s, 16))
            && self.step_attempt != Some(0)
            && self.composite_path.len() <= 32
            && self.composite_path.iter().all(|id| identity(id))
            && [&self.lane_id, &self.gate_id]
                .into_iter()
                .flatten()
                .all(|id| valid_id(id, 32))
            && self.provider.as_deref().is_none_or(metadata::token)
            && self.reported_model.as_deref().is_none_or(metadata::model)
            && self.agent_sha256.as_ref().is_none_or(|s| valid_id(s, 64))
            && self.duration_ns.is_none_or(|n| n <= i64::MAX as u64)
            && self.conditions.as_ref().is_none_or(Conditions::valid)
    }
}

impl Record {
    pub fn event_name(&self) -> &str {
        match &self.data {
            Data::Metadata(_) => METADATA_EVENT,
            Data::Event(event) => &event.name,
        }
    }

    /// Structural validation also works on a recipient's narrowed copy.
    /// This never grants access or authenticates the source of an ID.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != SCHEMA_VERSION {
            return Err("unsupported workflow event schema version");
        }
        if !valid_id(&self.run_id, 32)
            || !valid_id(&self.event_id, 32)
            || self.occurred_ns == 0
            || self.observed_ns == 0
            || self
                .trace
                .as_ref()
                .is_some_and(|t| !t.valid() || t.trace_id != self.run_id)
        {
            return Err("invalid workflow event context");
        }
        match &self.data {
            Data::Metadata(snapshot) => snapshot.validate()?,
            Data::Event(event) => {
                if !event_name(&event.name)
                    || !event.execution.valid()
                    || event.fields.len() > MAX_FIELDS
                    || !event
                        .fields
                        .iter()
                        .all(|(key, value)| field_name(key) && value.valid())
                {
                    return Err("invalid workflow occurrence");
                }
            }
        }
        byte_limit(self)
    }

    /// Validate the frozen declaration and all values before filtering.
    pub fn validate_against(&self, declarations: &Declarations) -> Result<(), &'static str> {
        self.validate()?;
        if let Data::Event(event) = &self.data {
            declarations.validate()?;
            declarations
                .events
                .get(&event.name)
                .ok_or("undeclared workflow event")?
                .validate_fields(&event.fields)?;
        }
        Ok(())
    }
}
