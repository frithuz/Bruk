//! The approval fixture offers only the basic Notes settings contract.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Rpc, missing};

enum Phase {
    Hello,
    Init { host_api: Value },
    Ready,
}

fn invalid(message: &str) -> Value {
    json!({"error":{"code":-32602,"message":message}})
}

fn request_id(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|id| (1..1 << 53).contains(id))
        .context("invalid request id")
}

pub(super) fn run(rpc: &mut Rpc, hello: Value) -> Result<()> {
    let mut phase = Phase::Hello;
    let mut last_id = 0;
    let required = &hello["manifest"]["api_version"];
    while let Some(frame) = rpc.receive()? {
        let method = frame["method"].as_str().context("expected method")?;
        let params = &frame["params"];
        ensure!(
            params.is_object()
                && frame.as_object().is_some_and(|fields| fields
                    .keys()
                    .all(|key| matches!(key.as_str(), "jsonrpc" | "method" | "params" | "id"))),
            "invalid request"
        );
        if method == "$/cancelRequest" {
            ensure!(frame.get("id").is_none(), "expected notification");
            request_id(&params["id"])?;
            continue;
        }
        let id = request_id(&frame["id"])?;
        ensure!(id > last_id, "request ids must increase");
        last_id = id;

        let mut reply = match (method, &phase) {
            ("module.hello", Phase::Hello) => {
                let api = &params["api_version"];
                if params["protocol"]["major"] != hello["protocol"]["major"]
                    || api["major"] != required["major"]
                    || !matches!(
                        (api["minor"].as_u64(), required["minor"].as_u64()),
                        (Some(host), Some(module)) if host >= module
                    )
                {
                    invalid("Incompatible protocol or module API")
                } else {
                    phase = Phase::Init {
                        host_api: api.clone(),
                    };
                    json!({"result": hello})
                }
            }
            ("module.init", Phase::Init { host_api }) => {
                if params["protocol"] != hello["protocol"]
                    || params["features"] != json!([])
                    || params["host"]["api_version"] != *host_api
                    || params["api_version"] != *required
                {
                    invalid("Unexpected selection")
                } else {
                    phase = Phase::Ready;
                    json!({"result":{"settings_pane":true}})
                }
            }
            ("module.hello" | "module.init", _) => invalid("Out of order handshake"),
            ("settings.settings_schema", Phase::Ready) => {
                let field = json!({"item":"field","id":"note","label":"Note",
                    "kind":{"type":"text","multiline":true}});
                json!({"result":{"sections":[{"id":"notes","title":"Notes","items":[field]}]}})
            }
            ("settings.validate_settings", Phase::Ready) => json!({"result":[]}),
            ("module.shutdown", _) => json!({"result":null}),
            _ => missing(),
        };
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = json!(id);
        rpc.send(reply)?;
        if method == "module.shutdown" {
            break;
        }
    }
    Ok(())
}
