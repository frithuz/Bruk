//! Optional OpenTelemetry consumer. The host grants access to one destination
//! and invokes the handler on an isolated worker. A callback never receives
//! credentials or records belonging to another module.
use crate::{CancelToken, ModuleContext, ModuleError, telemetry::*};
use serde::{Deserialize, Serialize};
mod logs;

pub const FEATURE: &str = "telemetry.export.v1";
pub const LOGS_FEATURE: &str = "telemetry.export.v2";
pub const LOGS_VERSION: u16 = 2;
pub const MAX_RECORDS: usize = 64;
pub const MAX_BYTES: usize = 256 * 1024;

/// Keep version 1 struct literals and serialized grants stable. Version 2
/// explicitly adds workflow Logs, optionally alongside v1 traces and metrics.
#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "Signals", into = "Signals")]
pub struct Contribution {
    pub version: u16,
    pub traces: bool,
    pub metrics: bool,
    pub links: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signals {
    version: u16,
    traces: bool,
    metrics: bool,
    #[serde(default)]
    links: bool,
    #[serde(
        default,
        deserialize_with = "logs_flag",
        skip_serializing_if = "Option::is_none"
    )]
    logs: Option<bool>,
}

// If present the flag must be a boolean, including in a v1 declaration.
fn logs_flag<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(input).map(Some)
}

impl From<Contribution> for Signals {
    fn from(c: Contribution) -> Self {
        Self {
            version: c.version,
            traces: c.traces,
            metrics: c.metrics,
            links: c.links,
            logs: c.supports_logs().then_some(true),
        }
    }
}

impl TryFrom<Signals> for Contribution {
    type Error = &'static str;

    fn try_from(wire: Signals) -> Result<Self, Self::Error> {
        let decl = Self {
            version: wire.version,
            traces: wire.traces,
            metrics: wire.metrics,
            links: wire.links,
        };
        if wire.logs != decl.supports_logs().then_some(true) || !decl.valid() {
            return Err("invalid exporter signal declaration");
        }
        Ok(decl)
    }
}

impl Contribution {
    pub const fn logs() -> Self {
        Self {
            version: LOGS_VERSION,
            traces: false,
            metrics: false,
            links: false,
        }
    }

    pub fn supports_logs(self) -> bool {
        self.version == LOGS_VERSION
    }

    pub fn feature(self) -> &'static str {
        if self.supports_logs() {
            LOGS_FEATURE
        } else {
            FEATURE
        }
    }

    pub fn valid(self) -> bool {
        (self.supports_logs() || self.version == SCHEMA_VERSION && (self.traces || self.metrics))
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
/// Version 2 has a separate callback and queue. Records retain their own
/// schema version. Host software and machine details require metadata grants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LogBatch {
    pub version: u16,
    pub scope: String,
    pub destination: Destination,
    pub records: Vec<workflow::Record>,
}

impl LogBatch {
    pub fn valid(&self, decl: Contribution) -> bool {
        decl.valid()
            && decl.supports_logs()
            && self.version == LOGS_VERSION
            && self.scope == SCOPE
            && (1..=MAX_RECORDS).contains(&self.records.len())
            && self.records.iter().all(|r| r.validate().is_ok())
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
    fn export(&self, _ctx: &ModuleContext, _batch: &Batch, _cancel: &CancelToken) -> Ack {
        Ack::Rejected {}
    }
    /// Only called with a version 2 declaration and an independent grant.
    /// The handler can run concurrently with trace and metric delivery.
    /// Return an error if delivery cannot be confirmed. The host never
    /// interprets a missing acknowledgement as a refusal or retries it.
    fn export_logs(
        &self,
        _ctx: &ModuleContext,
        _batch: &LogBatch,
        _cancel: &CancelToken,
    ) -> Result<Ack, ModuleError> {
        Ok(Ack::Rejected {})
    }
    fn flush_logs(&self, _cancel: &CancelToken) {}
    fn shutdown_logs(&self) {}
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
        let mut wire = serde_json::json!(traces);
        assert_eq!(
            wire,
            serde_json::json!({"version":1,"traces":true,"metrics":false,"links":true})
        );
        wire["logs"] = true.into();
        assert!(serde_json::from_value::<Contribution>(wire.clone()).is_err());
        wire["version"] = 2.into();
        assert!(
            serde_json::from_value::<Contribution>(wire.clone())
                .unwrap()
                .supports_logs()
        );
        wire.as_object_mut().unwrap().remove("logs");
        assert!(serde_json::from_value::<Contribution>(wire).is_err());
        assert!(Contribution::logs().valid());
        assert!(
            !Contribution {
                version: 3,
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
