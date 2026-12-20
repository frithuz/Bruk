//! Uncooperative native modules exercised through the installed peer's pipes.
//! Progress and effects survive disconnects, even if no reply reaches the host.
use std::{
    env, fs,
    path::Path,
    process, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{Peer, Rpc, append, read_json};

const STALL: Duration = Duration::from_secs(30);

fn stall() -> Result<()> {
    // The host must retire the peer much earlier. Bound a broken host's leak.
    thread::park_timeout(STALL);
    bail!("host left the stalled peer running")
}

fn declaration() -> Result<Value> {
    append("pids", &process::id().to_string())?;
    let mut hello = read_json("module.json")?;
    hello
        .as_object_mut()
        .context("expected package")?
        .remove("entrypoint");
    Ok(hello)
}

fn expect(rpc: &mut Rpc, method: &str) -> Result<Value> {
    let request = rpc.receive()?.context("missing host request")?;
    ensure!(request["method"] == method, "expected {method}");
    fs::write(method, [])?;
    Ok(request)
}

fn early_settings(rpc: &mut Rpc) -> Result<()> {
    for key in [
        "GH_TOKEN",
        "OP_SERVICE_ACCOUNT_TOKEN",
        "SESSION_SECRET",
        "BRUK_NATIVE_TEST_CHILD",
    ] {
        ensure!(env::var_os(key).is_none(), "inherited host environment");
    }
    rpc.request(1, "host.settings.load", json!({"scope":{"scope":"global"}}))?;
    let reply = rpc.receive()?.context("missing settings denial")?;
    ensure!(
        reply["id"] == 1 && reply["error"]["code"] == -32005,
        "expected access denial"
    );
    append("callbacks", "host.settings.load -32005")
}

pub(super) fn handshake(rpc: &mut Rpc, mode: Peer) -> Result<()> {
    let hello = declaration()?;
    let request = expect(rpc, "module.hello")?;
    match mode {
        Peer::ErrorHello => {
            rpc.send(json!({"jsonrpc":"2.0","id":request["id"],
                "error":{"code":-32603,"message":"secret-value"}}))?;
            return stall();
        }
        Peer::MalformedHello => {
            // A JSON-RPC reply must have a result or an error.
            rpc.send(json!({"jsonrpc":"2.0","id":request["id"],"unexpected":"secret-value"}))?;
            return stall();
        }
        Peer::SilentHello => return stall(),
        Peer::EarlySettings => early_settings(rpc)?,
        _ => {}
    }
    let live = if Path::new("live.json").exists() {
        read_json("live.json")?
    } else {
        hello.clone()
    };
    rpc.respond(&request, live)?;
    let init = expect(rpc, "module.init")?;
    let params = &init["params"];
    ensure!(
        params["protocol"] == json!({"major":1,"minor":0})
            && params["features"] == json!(["operation.verify"])
            && params["api_version"] == hello["manifest"]["api_version"]
            && params["host"]["app_version"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        "unexpected module.init selection"
    );
    rpc.respond(&init, json!({"settings_pane":true}))?;
    if matches!(mode, Peer::HungCall | Peer::CancelCall) {
        let call = expect(rpc, "settings.settings_schema")?;
        if mode == Peer::HungCall {
            return stall();
        }
        let cancel = rpc.receive()?.context("missing cancellation")?;
        ensure!(
            cancel["method"] == "$/cancelRequest"
                && cancel.get("id").is_none()
                && cancel["params"]["id"] == call["id"],
            "wrong cancellation"
        );
        append("callbacks", "$/cancelRequest")?;
        rpc.send(json!({"jsonrpc":"2.0","id":call["id"],
            "error":{"code":-32800,"message":"cancelled"}}))?;
    }
    let shutdown = expect(rpc, "module.shutdown")?;
    if mode == Peer::SilentShutdown {
        return stall();
    }
    rpc.respond(&shutdown, Value::Null)
}

pub(super) fn lifecycle(rpc: &mut Rpc) -> Result<()> {
    append("started", "start")?;
    let mut hello = declaration()?;
    while let Some(req) = rpc.receive()? {
        let method = req["method"].as_str().context("missing method")?;
        let result = match method {
            "module.hello" => {
                if Path::new("mismatch").exists() {
                    hello["manifest"]["version"] = json!("unreviewed");
                }
                hello.clone()
            }
            "module.init" => read_json("handlers.json")?,
            "settings.settings_schema" => {
                fs::write("reading", [])?;
                let deadline = Instant::now() + STALL;
                while Path::new("hold").exists() {
                    ensure!(Instant::now() < deadline, "settings never released");
                    thread::park_timeout(Duration::from_millis(10));
                }
                json!({"sections":[{"id":"updated","title":"Updated notes"}]})
            }
            "settings.invoke_setting_action" => {
                // The action succeeded but its reply was lost.
                append(
                    "effects",
                    req["params"]["action_id"]
                        .as_str()
                        .context("missing action")?,
                )?;
                process::exit(23)
            }
            "module.shutdown" => {
                if Path::new(".").exists() {
                    fs::write("stopped", [])?;
                }
                Value::Null
            }
            _ => bail!("unexpected lifecycle method"),
        };
        rpc.respond(&req, result)?;
        if method == "module.shutdown" {
            break;
        }
    }
    Ok(())
}

pub(super) fn export(rpc: &mut Rpc) -> Result<()> {
    let hello = declaration()?;
    while let Some(req) = rpc.receive()? {
        let method = req["method"].as_str().context("missing method")?;
        append("calls", method)?;
        let result = match method {
            "module.hello" => hello.clone(),
            "module.init" => hello["manifest"]["contributions"].clone(),
            "telemetry.destination" => {
                json!({"endpoint":"http://127.0.0.1:1/records","project":"fixture"})
            }
            "telemetry.export" if Path::new("seen").exists() => {
                fs::write("silent", [])?;
                continue;
            }
            "telemetry.export" => {
                fs::write("seen", [])?;
                json!({"status":"delivered","unexpected":"invalid"})
            }
            "$/cancelRequest" => continue,
            "module.shutdown" => Value::Null,
            _ => bail!("unexpected export method"),
        };
        rpc.respond(&req, result)?;
        if method == "module.shutdown" {
            break;
        }
    }
    Ok(())
}
