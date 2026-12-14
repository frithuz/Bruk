//! The verifier reports the original workflow result, including any declared
//! outputs. It must never infer a receipt ID from the lookup request.

use factory_module_api::{
    agent::UsageReport,
    steps::StepPort,
    verification::{Evidence, OperationId, Verification},
};
use serde_json::Value;

use crate::RpcError;

/// Check a step receipt against its declared output ports, or a comment
/// receipt with an empty slice. A lookup failure cannot prove an execution
/// error. Both peers validate independently before accepting evidence.
pub fn validate_evidence(
    receipt: &Evidence,
    expected: OperationId,
    ports: &[StepPort],
) -> Result<(), RpcError> {
    let valid = receipt.operation_id == expected
        && match &receipt.outcome {
            Verification::Completed(value) => {
                value
                    .as_object()
                    .is_some_and(|fields| fields.len() == 3 + ports.len())
                    && value["output"].is_string()
                    && value["status"].is_string()
                    && value["exit_code"].is_i64()
                    && ports.iter().all(|port| {
                        value
                            .get(&port.id)
                            .is_some_and(|v| port.value_type.accepts(v))
                    })
            }
            Verification::Failed(error) => {
                error["message"]
                    .as_str()
                    .is_some_and(|m| !m.trim().is_empty())
                    && error.get("code").is_none_or(Value::is_string)
                    && error.as_object().is_some_and(|fields| {
                        fields
                            .keys()
                            .all(|k| matches!(k.as_str(), "message" | "code"))
                    })
            }
            Verification::NeverExecuted => receipt.usage.is_none(),
            Verification::Unknown => true,
            _ => false,
        };
    if valid {
        Ok(())
    } else {
        Err(RpcError::protocol())
    }
}

/// Decode a nullable `step.verify` or `issues.verify` reply. Check the wire
/// shape before serde can discard unknown fields or accept positional arrays
/// and object spellings of the two unit variants.
pub fn decode_evidence(
    value: Value,
    expected: OperationId,
    ports: &[StepPort],
) -> Result<Option<Evidence>, RpcError> {
    if value.is_null() {
        return Ok(None);
    }
    let fields = value.as_object().ok_or_else(RpcError::protocol)?;
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "operation_id" | "outcome" | "usage"))
        || value["outcome"].as_object().is_some_and(|outcome| {
            !outcome.contains_key("Completed") && !outcome.contains_key("Failed")
        })
    {
        return Err(RpcError::protocol());
    }
    if let Some(raw) = fields.get("usage") {
        // The API serializes every usage field, including its defaults.
        let usage = raw.as_object().ok_or_else(RpcError::protocol)?;
        let known =
            serde_json::to_value(UsageReport::default()).map_err(|_| RpcError::protocol())?;
        if usage.keys().any(|k| known.get(k).is_none()) {
            return Err(RpcError::protocol());
        }
    }
    let receipt: Evidence = serde_json::from_value(value).map_err(|_| RpcError::protocol())?;
    validate_evidence(&receipt, expected, ports)?;
    Ok(Some(receipt))
}
