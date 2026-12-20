//! The same installed process supplies all thirteen contribution points.
use std::io;

use serde_json::{Value, json};

const COMPOSITE: &str = r#"id: report
initial: Write
states:
  Write:
    invoke:
      id: write
      src: bruk.agent
      input: {agent: fixture.parity/writer, skills: [fixture.parity/brief], prompt: Write a report.}
      onDone: {target: done}
  done: {type: final}
"#;

const WORKFLOW: &str = r#"id: summary
meta: {bruk: {name: Run summary}}
initial: Report
states:
  Report:
    invoke: {id: report, src: composite/fixture.parity/report, onDone: {target: done}}
  done: {type: final}
"#;

fn registration() -> Value {
    json!({
        "agent_providers":[{"id":"parity","name":"Reporter","short_badge":"RP",
            "icon":{"kind":"monogram","text":"RP"}}],
        "issue_sources":[{"id":"board","name":"Offline board","badge":"OB"}],
        "step_types":[{"id":"check","title":"Check report","monogram":"CR","writes":false}],
        "commands":true, "views":true, "settings_pane":true,
        "definitions":{
            "agents":[{"id":"writer","source":"---\nname: Report writer\nprovider: parity\n---\nWrite a report."}],
            "skills":[{"id":"brief","source":"Keep it short."}],
            "composites":[{"id":"report","source":COMPOSITE}],
            "workflows":[{"id":"summary","source":WORKFLOW}]
        }
    })
}

pub(super) fn respond(
    method: &str,
    params: &Value,
    record: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<Value>> {
    let request = &params["request"];
    let invalid = io::ErrorKind::InvalidData;
    let reply = match method {
        "module.init" => {
            record("init")?;
            registration()
        }
        "settings.settings_schema" => json!({"sections":[{"id":"report","title":"Report","items":[
            {"item":"field","id":"title","label":"Title","kind":{"type":"text"}}]}]}),
        "settings.validate_settings" | "issues.validate_settings" | "issues.filter_qualifiers" => {
            json!([])
        }
        "agent.settings_schema"
        | "step.settings_schema"
        | "issues.settings_page"
        | "issues.settings_schema" => json!({"sections":[]}),
        "agent.status" => json!({
            "install":{"state":"installed","version":"4.2.0"}, "auth":{"state":"signed_in"},
            "available_models":[{"value":"local","label":"Local reporter"}]
        }),
        "step.execute" => {
            let project = request["project_name"].as_str().ok_or(invalid)?;
            record("step")?;
            json!({"status":"succeeded","summary":format!("Checked {project}")})
        }
        "issues.test_and_sync" | "issues.list_issues" => {
            if params["project"]["name"] != "fixture" {
                return Err(invalid.into());
            }
            json!({"source_label":"Offline board","issues":[
                {"number":7,"author_trusted":true,"title":"Write report","url":"https://example.invalid/7"}
            ]})
        }
        "command.run_command" => {
            let source = request["source"].as_str().ok_or(invalid)?;
            if request["command"] != "report"
                || !matches!(source, "menu" | "toolbar" | "status_bar" | "palette")
            {
                return Err(invalid.into());
            }
            record(source)?;
            json!({"message":format!("report from {source}")})
        }
        "view.render_view" => {
            let view = request["view"].as_str().ok_or(invalid)?;
            let context = &request["context"];
            let project = context["project"]["name"].as_str().ok_or(invalid)?;
            let mut text = format!("{view} for {project}");
            if view != "project" {
                let kind = context["step"]["kind"].as_str().ok_or(invalid)?;
                text.push_str(&format!(" on {kind}"));
            }
            json!({"nodes":[{"kind":"text","text":text}]})
        }
        _ => return Ok(None),
    };
    Ok(Some(reply))
}
