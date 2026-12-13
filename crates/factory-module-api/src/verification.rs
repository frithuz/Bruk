//! Read-only recovery of one previously issued workflow operation.
//!
//! The host records the operation ID before dispatch. A provider with a durable receipt
//! store can look it up later on explicit recovery. Verifiers receive no execution
//! request, working directory, environment token, log sink or module context.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

use crate::{CancelToken, ModuleError, agent::UsageReport};

/// Opaque correlation key bound to the original run, attempt, operation and destination.
/// Pass its hexadecimal representation through to providers that support a request ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OperationId([u8; 32]);

impl OperationId {
    pub fn from_digest(digest: [u8; 32]) -> Self {
        Self(digest)
    }
}

impl fmt::Display for OperationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Evidence describes the original operation. A failed lookup is always inconclusive.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Verification {
    /// The complete original output, including negative answers and nonzero exits.
    Completed(Value),
    /// The original execution error with its message and optional error code.
    Failed(Value),
    /// Positive proof that the operation never ran. An empty search is insufficient.
    NeverExecuted,
    /// Missing, ambiguous, inaccessible or partial evidence.
    Unknown,
}

impl fmt::Debug for Verification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Completed(_) => "Completed",
            Self::Failed(_) => "Failed",
            Self::NeverExecuted => "NeverExecuted",
            Self::Unknown => "Unknown",
        })
    }
}

/// Bind the result to the ID on the original receipt. Never substitute the requested
/// ID for a missing receipt ID. The host checks both the identity and the result.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Evidence {
    pub operation_id: OperationId,
    pub outcome: Verification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageReport>,
}

impl Evidence {
    pub fn new(operation_id: OperationId, outcome: Verification) -> Self {
        Self {
            operation_id,
            outcome,
            usage: None,
        }
    }
}

setters!(Evidence {
    with_usage(usage): some_exact UsageReport;
});

impl fmt::Debug for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Evidence")
            .field("operation_id", &self.operation_id)
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// A separate, optional read interface. The provider may only read existing receipts.
/// Return `Ok(None)` when no exact proof is available. Neither missing evidence nor
/// a lookup error may authorize a retry.
pub trait OperationVerifier: Send + Sync {
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError>;
}
