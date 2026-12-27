//! One activation owns the window state. A simulated remote post can survive
//! the peer and be verified by its replacement after restarting Bruk.
mod approval;
mod views;

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Peer, Rpc, append, read_json};

// One directory per temporary profile, outside the replaceable installation.
fn state(name: &str) -> PathBuf {
    Path::new("../..").join(name)
}

fn record(name: &str, value: &Value) -> Result<()> {
    append(state(name), &value.to_string())
}

pub(super) fn run(rpc: &mut Rpc, mode: Peer) -> Result<()> {
    if mode == Peer::Approval {
        // Even a launch that fails before negotiation is evidence of execution.
        append(state("launches"), "start")?;
    }
    let mut hello = read_json("module.json")?;
    let entry = hello
        .as_object_mut()
        .context("expected package")?
        .remove("entrypoint");
    ensure!(
        entry == Some(json!(mode.name())),
        "unexpected Notes entrypoint"
    );
    if mode == Peer::Approval {
        return approval::run(rpc, hello);
    }
    let storage = hello["manifest"]["capabilities"]
        .as_array()
        .is_some_and(|items| items.contains(&json!({"kind":"storage"})));
    if storage {
        let here = env::current_dir()?;
        record(
            "launches",
            &json!([here.file_name().and_then(|s| s.to_str()), process::id()]),
        )?;
    }
    let mut notes = Notes {
        hello,
        storage,
        provider: Value::Null,
        preview: "No preview".into(),
        views: views::Views::default(),
    };
    while let Some(frame) = rpc.receive()? {
        let Some(method) = frame["method"].as_str() else {
            // The refresh acknowledgement can precede or follow the next draw.
            ensure!(
                frame["id"] == 1 && frame.get("result") == Some(&Value::Null),
                "unexpected refresh reply"
            );
            continue;
        };
        if method == "$/cancelRequest" {
            continue;
        }
        if matches!(method, "module.init" | "settings.invoke_setting_action")
            && state("outage").exists()
        {
            append(state("dispatches"), method)?;
            eprintln!("private diagnostic 8096");
            process::exit(17);
        }
        let mut reply = notes.handle(method, &frame["params"], rpc)?;
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = frame["id"].clone();
        rpc.send(reply)?;
        if method == "module.shutdown" {
            break;
        }
    }
    Ok(())
}

struct Notes {
    hello: Value,
    storage: bool,
    provider: Value,
    preview: String,
    views: views::Views,
}

fn error(kind: &str, message: &str) -> Value {
    json!({"error":{"code":-32000,"message":"Raw RPC message","data":{"kind":kind,"message":message}}})
}

fn board() -> Value {
    json!([
        {"number":7,"author_trusted":true,"title":"Write a note","url":"https://example.invalid/7"},
        {"number":8,"title":"Untrusted note","url":"https://example.invalid/8"}
    ])
}

fn missing() -> Value {
    json!({"error":{"code":-32601,"message":"Method unavailable"}})
}

// Issue host requests during init, before handler registration. Exclusive
// creation catches stale state in the reset flow.
fn initialize_storage(rpc: &mut Rpc) -> Result<()> {
    for (id, method) in [(1, "host.storage.data_dir"), (2, "host.storage.cache_dir")] {
        let directory = rpc.call(id, method, json!({}))?;
        let owner = Path::new(directory.as_str().context("expected storage path")?).join("owner");
        writeln!(fs::File::create_new(owner)?, "{}", process::id())?;
    }
    ensure!(
        rpc.call(3, "host.secrets.get", json!({"name":"token"}))?
            .is_null(),
        "unexpected token from a previous activation"
    );
    rpc.call(
        4,
        "host.secrets.set",
        json!({"name":"token","label":"Notes","value":format!("fixture-{}",process::id())}),
    )?;
    Ok(())
}

fn dispatch(operation: &Value, output: Value) -> Result<()> {
    record("posts", operation)?;
    let receipt = json!({"operation_id":operation,"outcome":{"Completed":output}});
    fs::write(state("receipt"), receipt.to_string())?;
    if state("lose-reply").exists() {
        process::exit(1);
    }
    Ok(())
}

fn lookup(method: &str, params: &Value) -> Result<Value> {
    let id = if method == "step.verify" {
        "post"
    } else {
        "notes"
    };
    ensure!(
        params["id"] == id
            && params.get("operation_id").is_some()
            && params.as_object().is_some_and(|o| o.len() == 2),
        "unexpected operation lookup"
    );
    record("lookups", params)?;
    let receipt = read_json(state("receipt"))?;
    Ok(if receipt["operation_id"] == params["operation_id"] {
        receipt
    } else {
        Value::Null
    })
}

impl Notes {
    fn register(&mut self, params: &Value, rpc: &mut Rpc) -> Result<Value> {
        let contributions = &self.hello["manifest"]["contributions"];
        let mut result = if self.storage {
            initialize_storage(rpc)?;
            json!({"settings_pane":true})
        } else if contributions.get("agent_providers").is_some() {
            self.provider = read_json("agent.json")?;
            json!({"agent_providers":[self.provider["descriptor"]]})
        } else if contributions.get("step_types").is_some() {
            self.provider = read_json("step.json")?;
            json!({"step_types":[self.provider["descriptor"]]})
        } else if contributions.get("issue_sources").is_some() {
            json!({"issue_sources":[{"id":"notes","name":"Note board","badge":"NB"}]})
        } else if contributions.get("definitions").is_some() {
            json!({"definitions":read_json("definitions.json")?})
        } else {
            json!({"commands":true,"views":true,"settings_pane":true})
        };
        if params["features"]
            .as_array()
            .context("missing negotiated features")?
            .iter()
            .any(|item| item == "operation.verify")
        {
            let (kind, name) = if result.get("step_types").is_some() {
                ("step", "post")
            } else {
                ("comment", "notes")
            };
            result[format!("{kind}_verifiers")] = json!([name]);
            record("activations", &json!(kind))?;
        }
        Ok(result)
    }

    fn schema(&self) -> Value {
        let items = json!([
            {"item":"field","id":"note","label":"Note","kind":{"type":"text"}},
            {"item":"field","id":"token","label":"Token","kind":{"type":"secret_picker"}},
            {"item":"action","id":"preview","label":"Preview Note"},
            {"item":"info_row","id":"result","label":"Preview","value":self.preview}
        ]);
        json!({"sections":[{"id":"notes","title":"Notes","items":items}]})
    }

    fn handle(&mut self, method: &str, params: &Value, rpc: &mut Rpc) -> Result<Value> {
        let request = &params["request"];
        let result = match method {
            "module.hello" => self.hello.clone(),
            "module.init" => self.register(params, rpc)?,
            "module.shutdown" | "agent.forget_secrets" => Value::Null,
            "step.verify" | "issues.verify" => lookup(method, params)?,
            "agent.settings_schema" | "agent.status" => {
                ensure!(params["id"] == "scribe", "wrong provider");
                if method == "agent.status" {
                    self.provider["status"].clone()
                } else {
                    json!({"sections":[]})
                }
            }
            "step.settings_schema" => {
                ensure!(params["id"] == "post", "wrong step");
                self.provider["schema"].clone()
            }
            "step.execute" => {
                ensure!(
                    params["id"] == "post"
                        && params["log"].as_u64().is_some_and(|id| id > 0)
                        && request["project_name"] == "alpha"
                        && request["project_id"] == 1
                        && request["inputs"] == json!({"channel":"releases"}),
                    "wrong step request"
                );
                record("attempts", &request["attempt"])?;
                dispatch(
                    &request["operation_id"],
                    json!({"status":"completed","exit_code":0,"output":"Posted","reference":"r-1"}),
                )?;
                json!({"status":"succeeded","summary":"Posted","outputs":{"reference":"r-1"}})
            }
            name if name.starts_with("issues.") => {
                ensure!(params["id"] == "notes", "wrong issue source");
                match method {
                    "issues.comment_for_operation" => {
                        ensure!(
                            params["target"]["number"] == 7 && params["body"] == "Ready",
                            "wrong comment"
                        );
                        dispatch(
                            &params["operation_id"],
                            json!({"status":"completed","exit_code":0,"output":"Posted"}),
                        )?;
                        Value::Null
                    }
                    "issues.settings_schema" | "issues.settings_page" => json!({"sections":[]}),
                    "issues.filter_qualifiers" | "issues.validate_settings" => json!([]),
                    "issues.list_issues" | "issues.test_and_sync" => {
                        ensure!(
                            params["project"]["name"] == "alpha" && params["filters"] == json!([]),
                            "wrong issue request"
                        );
                        json!({"source_label":"Alpha board","issues":board()})
                    }
                    "issues.lookup_work" => {
                        ensure!(params["project"]["name"] == "alpha", "wrong issue request");
                        let issues = board();
                        let mut issues = issues.as_array().into_iter().flatten();
                        issues
                            .find(|issue| issue["number"] == params["target"]["number"])
                            .cloned()
                            .unwrap_or_default()
                    }
                    _ => return Ok(missing()),
                }
            }
            "settings.settings_schema" => self.schema(),
            "settings.validate_settings" => {
                if params["values"]["note"] == "draft" {
                    json!([{"field":"note","message":"is still a draft"}])
                } else {
                    json!([])
                }
            }
            "settings.invoke_setting_action" => {
                ensure!(params["action_id"] == "preview", "wrong settings action");
                let values = &params["values"];
                if values["token"].is_null() || values["token"] == "" {
                    return Ok(error("invalid_input", "Choose a token first"));
                }
                self.preview = format!(
                    "Ready to send: {}",
                    values["note"].as_str().context("missing note")?
                );
                json!("refresh_schema")
            }
            "command.run_command" => views::command(request)?,
            "view.render_view" => return self.views.render(request),
            "view.on_view_action" => self.views.act(request, rpc)?,
            _ => return Ok(missing()),
        };
        Ok(json!({"result":result}))
    }
}
