//! Optional artifact delivery. Bruk authorizes one immutable version for
//! one destination. Neither the manifest nor the reader accepts a path.
use crate::{CancelToken, ModuleContext, ModuleError, telemetry::valid_id};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

mod context;

pub const FEATURE: &str = "artifact.export.v1";
pub const VERSION: u16 = 1;
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_EXECUTIONS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub version: u16,
    /// Can handle a stream when separately authorized. Every exporter
    /// must also support an inventory-only delivery.
    pub contents: bool,
}

/// Change the stable, public ID whenever the recipient changes. Network
/// destinations include their public endpoint for host capability checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

fn token(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

impl Destination {
    pub fn valid(&self) -> bool {
        token(&self.id, 128)
            && !self.label.trim().is_empty()
            && self.label.len() <= 256
            && !self.label.contains(char::is_control)
            && self.endpoint.as_ref().is_none_or(|url| {
                !url.is_empty() && url.len() <= 2048 && !url.contains(['?', '#', '@', '\\'])
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Producer,
    Reviewer,
    Consumer,
}

/// The exact workflow step occurrence on this recipient's authorized trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Execution {
    pub role: Role,
    pub run_id: String,
    pub step_execution_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version_id: String,
    pub sha256: String,
    pub byte_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executions: Vec<Execution>,
}

pub fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || matches!(b, b'a'..=b'f')
            }
        })
}

impl Manifest {
    pub fn valid(&self) -> bool {
        valid_uuid(&self.version_id)
            && valid_id(&self.sha256, 64)
            && self.byte_count <= MAX_BYTES
            && self.media_type.as_deref().is_none_or(|mime| {
                mime.split_once('/').is_some_and(|(a, b)| {
                    [a, b].into_iter().all(|s| {
                        (1..=127).contains(&s.len())
                            && s.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
                    })
                })
            })
            && self.executions.len() <= MAX_EXECUTIONS
            && self
                .executions
                .iter()
                .all(|e| valid_id(&e.run_id, 32) && valid_id(&e.step_execution_id, 16))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub version: u16,
    /// Stable across retries of this delivery. Never reuse for another item.
    pub delivery_id: String,
    pub destination: Destination,
    pub manifest: Manifest,
}

impl Delivery {
    pub fn valid(&self) -> bool {
        self.version == VERSION
            && valid_uuid(&self.delivery_id)
            && self.destination.valid()
            && self.manifest.valid()
    }
}

/// A module-defined, non-secret identifier. No URLs, paths or free text.
/// Use a safe encoding for structured values and never encode credentials.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Receipt(pub String);

impl Receipt {
    pub fn valid(&self) -> bool {
        token(&self.0, 2048)
    }
}

impl fmt::Debug for Receipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receipt(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Confirmed {
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt: Option<Receipt>,
    },
    Retryable {},
    Rejected {},
    Partial {},
    Cancelled {},
    Unknown {},
}

/// Sequential, one-pass access. Empty means EOF. Reads after cancellation,
/// revocation or handler return fail, even if the module retained a clone.
pub trait Reader: Send + Sync {
    fn next_chunk(&self) -> Result<Vec<u8>, ModuleError>;
}

pub trait Exporter: Send + Sync {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError>;
    /// Without a reader, publish only the inventory. Honor cancellation on
    /// all network operations. A lost acknowledgement is Unknown.
    fn export(
        &self,
        ctx: &ModuleContext,
        delivery: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome;

    /// Recover an earlier confirmed content receipt without another upload.
    /// Only currently authorized metadata is supplied.
    fn restore(
        &self,
        _ctx: &ModuleContext,
        _delivery: &Delivery,
        _receipt: &Receipt,
    ) -> Result<(), ModuleError> {
        Ok(())
    }
}
