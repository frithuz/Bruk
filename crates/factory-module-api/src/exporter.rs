//! Optional OpenTelemetry consumer. The host grants access to one destination
//! and invokes the handler on an isolated worker. A callback never receives
//! credentials or records belonging to another module.
use crate::{CancelToken, ModuleContext, ModuleError, telemetry::*};
use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "telemetry.export.v1";
pub const MAX_RECORDS: usize = 64;
pub const MAX_BYTES: usize = 256 * 1024;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub version: u16,
    pub traces: bool,
    pub metrics: bool,
    #[serde(default)]
    pub links: bool,
}
impl Contribution {
    pub fn valid(self) -> bool {
        self.version == SCHEMA_VERSION
            && (self.traces || self.metrics)
            && (!self.links || self.traces)
    }
}

/// A module identifies the account and endpoint before the user approves
/// delivery. Never place credentials in either field.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub endpoint: String,
    pub project: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub version: u16,
    pub resource: Resource,
    pub scope: String,
    pub destination: Destination,
    pub records: Vec<Record>,
}
impl Batch {
    pub fn valid(&self, decl: Contribution) -> bool {
        decl.valid()
            && self.version == SCHEMA_VERSION
            && self.scope == SCOPE
            && (1..=MAX_RECORDS).contains(&self.records.len())
            && self.records.iter().all(|record| match record {
                Record::Trace(s) => {
                    decl.traces
                        && s.context.valid()
                        && s.parent_id
                            .as_ref()
                            .is_none_or(|p| valid_id(p, 16) && p != &s.context.span_id)
                        && s.start_ns <= s.end_ns
                        && s.events.len() <= 64
                }
                Record::Metric(m) => {
                    decl.metrics
                        && m.value.is_finite()
                        && m.start_ns <= m.end_ns
                        && !m.unit.is_empty()
                        && !m.name.is_empty()
                }
            })
            && serde_json::to_vec(self).is_ok_and(|v| v.len() <= MAX_BYTES)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ack {
    Delivered {},
    /// Only retry when the whole batch was refused.
    Retry {
        after_ms: Option<u64>,
    },
    Rejected {},
    Unauthorized {},
    Partial {
        rejected: u32,
    },
    /// Ask Bruk to POST JSON to the exact approved endpoint. No URL, headers
    /// or redirect control crosses back from the executable.
    Post {
        json: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub destination: Destination,
    pub trace_id: String,
    pub session_id: Option<String>,
}

/// A confirmed content receipt and one matching execution, made available
/// separately from the shared telemetry record. Only the originating module
/// can interpret it. Check revocation again just before sending.
pub struct ArtifactLink {
    pub delivery: crate::artifact::Delivery,
    pub receipt: crate::artifact::Receipt,
    pub execution: crate::artifact::Execution,
    pub end_ns: u64,
    pub revoked: CancelToken,
}

/// Optional in-process extension for modules exporting both signals.
/// No reader, private step identity or file data crosses this boundary.
pub trait ArtifactLinks: Send + Sync {
    fn export_linked(
        &self,
        ctx: &ModuleContext,
        batch: &Batch,
        links: &[&ArtifactLink],
        cancel: &CancelToken,
    ) -> Ack;

    /// Only for a previously acknowledged step. Never replay its span.
    fn attach(
        &self,
        ctx: &ModuleContext,
        destination: &Destination,
        resource: &Resource,
        link: &ArtifactLink,
        cancel: &CancelToken,
    ) -> Ack;
}

pub trait Exporter: Send + Sync {
    fn artifact_links(&self) -> Option<&dyn ArtifactLinks> {
        None
    }
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError>;
    fn export(&self, ctx: &ModuleContext, batch: &Batch, cancel: &CancelToken) -> Ack;
    fn link(&self, _ctx: &ModuleContext, _target: &Link) -> Option<String> {
        None
    }
    fn flush(&self, _cancel: &CancelToken) {}
    fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fail_closed_on_unsupported_version_signal_or_ack() {
        let traces = Contribution {
            version: 1,
            traces: true,
            metrics: false,
            links: true,
        };
        assert!(traces.valid());
        assert!(
            !Contribution {
                version: 2,
                ..traces
            }
            .valid()
        );
        assert!(
            !Contribution {
                traces: false,
                ..traces
            }
            .valid()
        );
        assert!(serde_json::from_str::<Ack>(r#"{"status":"delivered","url":"bad"}"#).is_err());
        assert!(serde_json::from_str::<Ack>(r#"{"status":"invented"}"#).is_err());
    }
}
