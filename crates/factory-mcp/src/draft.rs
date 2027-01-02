use crate::operations::OFFLINE;
use crate::server::Help;
use factory_workflows::{
    DefinitionOrigin, WorkflowDef,
    chart::{Diagnostic, Document},
    frozen::Frozen,
    projection::Projection,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

// Allow room to edit the shipped Local feature workflow and its
// Story text within the help server's 256 KiB request limit.
pub(crate) const MAX_YAML_BYTES: usize = 128 * 1024;

pub fn register(help: &mut Help) {
    help.add(
        "explain_workflow",
        "Inspect possible statechart paths and effects without evaluating guards.",
        explain,
    );
    help.add(
        "validate_workflow",
        "Check YAML and preview synthetic workflow events with the editor and shipped compiler. Maximum 131072 UTF-8 bytes.",
        validate,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    #[schemars(length(max = MAX_YAML_BYTES))]
    pub yaml: String,
}

pub struct Analysis {
    pub doc: Option<Document>,
    pub graph: Projection,
    pub frozen: Option<Frozen>,
}

pub fn analyze(yaml: &str) -> Result<Analysis, &'static str> {
    if yaml.len() > MAX_YAML_BYTES {
        return Err("Workflow exceeds 131072 bytes.");
    }
    let doc = match Document::parse_draft(yaml) {
        Ok(d) => d,
        Err(error) => {
            let mut graph = Projection::default();
            graph.errors.push(error);
            return Ok(Analysis {
                doc: None,
                graph,
                frozen: None,
            });
        }
    };
    let mut graph = Projection::build(&doc, &OFFLINE.registry);
    let mut frozen = None;
    if graph.errors.is_empty() {
        let draft = WorkflowDef::from_chart(
            &doc,
            DefinitionOrigin::Project {
                file_path: Default::default(),
            },
        );
        match OFFLINE.freeze_document(&draft) {
            Ok(f) => frozen = Some(f),
            Err(message) => graph.errors.push(doc.diagnostic("", message)),
        }
    }
    Ok(Analysis {
        doc: Some(doc),
        graph,
        frozen,
    })
}

impl Analysis {
    pub fn report(&self) -> Value {
        let diagnostics = |items: &[Diagnostic]| {
            items
                .iter()
                .map(|d| {
                    json!({
                        "message": d.message,
                        "pointer": d.pointer,
                        "line": d.line,
                        "column": d.column
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut report = json!({
            "valid": self.frozen.is_some(),
            "parsed": self.doc.is_some(),
            "errors": diagnostics(&self.graph.errors),
            "warnings": diagnostics(&self.graph.warnings),
            "scope": "Offline syntax, graph and binding. Project-only sources may be unavailable. Runtime inputs, provider access, enabled modules and credentials remain unchecked."
        });
        if self.frozen.is_some()
            && let Some(doc) = &self.doc
            && doc.metadata().telemetry.is_some()
        {
            report["event_previews"] = json!(
                self.graph
                    .event_previews(doc)
                    .into_values()
                    .collect::<Vec<_>>()
            );
        }
        report
    }
}
fn validate(a: Draft) -> Result<Value, &'static str> {
    Ok(analyze(&a.yaml)?.report())
}

fn explain(a: Draft) -> Result<Value, &'static str> {
    use factory_workflows::registry::{Kind, sites};
    let analysis = analyze(&a.yaml)?;
    let mut result = analysis.report();
    result["partial"] = json!(analysis.frozen.is_none());
    let Some(doc) = analysis.doc else {
        return Ok(result);
    };
    let graph = analysis.graph;
    result["states"] = json!(
        graph
            .states
            .iter()
            .map(|s| json!({
                "path": s.path,
                "id": s.id,
                "kind": format!("{:?}",s.kind),
                "initial": s.initial,
                "entry": doc.machine().pointer(&s.pointer).and_then(|n|n.get("entry"))
            }))
            .collect::<Vec<_>>()
    );
    result["transitions"] = json!(
        graph
            .transitions
            .iter()
            .map(|t| json!({
                "from": t.from,
                "to": t.to,
                "trigger": t.trigger,
                "invoke_id": t.invoke_id,
                "guard": t.guard,
                "unguarded": t.guard.is_none(),
                "pointer": t.pointer
            }))
            .collect::<Vec<_>>()
    );
    result["delays"] = json!(doc.metadata().delays);
    let invocations = sites(doc.machine())
        .into_iter()
        .filter(|site| site.kind == Kind::Invoke)
        .map(|site| {
            let src = site.value["src"].as_str().unwrap_or_default();
            let effects = OFFLINE
                .registry
                .resolve(src)
                .map(crate::operations::effects)
                .unwrap_or_else(|_| json!("unknown"));
            json!({
                "path": site.state,
                "invoke_id": site.value["id"],
                "src": src,
                "timeout": site.value["timeout"],
                "effects": effects,
                "declared_writes": site.value["input"]["writes"]
            })
        })
        .collect();
    result["invocations"] = Value::Array(invocations);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_preview_uses_the_same_offline_validation_and_no_work() {
        let source = include_str!("../../../examples/workflow-events/document.yaml");
        let report = validate(Draft {
            yaml: source.into(),
        })
        .unwrap();
        assert_eq!(report["valid"], true, "{report}");
        let preview = &report["event_previews"][0];
        assert_eq!(preview["synthetic"], true);
        assert_eq!(preview["workflow_id"], "publishing.documents");
        assert_eq!(preview["step_id"], "publishing.check");
        assert_eq!(preview["fields"]["criterion"]["category"], "citations");
        assert!(!report.to_string().contains("references.txt"));
        let bad = explain(Draft {
            yaml: source.replacen("event.output.exit_code == 0", "steps.check.stdout", 1),
        })
        .unwrap();
        assert_eq!(bad["valid"], false);
        assert!(bad.get("event_previews").is_none());
        assert!(
            bad["errors"][0]["pointer"]
                .as_str()
                .unwrap()
                .ends_with("/publishing.quality_checked/passed")
        );
    }
}
