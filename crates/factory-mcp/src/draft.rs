use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "explain_workflow",
        "Inspect possible statechart paths and effects without evaluating guards.",
        explain,
    );
    help.add(
        "validate_workflow",
        "Check YAML with the editor and shipped compiler. Maximum 65536 UTF-8 bytes.",
        validate,
    );
}

use crate::operations::OFFLINE;
use factory_workflows::{
    DefinitionOrigin, WorkflowDef,
    chart::{Diagnostic, Document},
    frozen::Frozen,
    projection::Projection,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    #[schemars(length(max = 65536))]
    pub yaml: String,
}

pub struct Analysis {
    pub doc: Option<Document>,
    pub graph: Projection,
    pub frozen: Option<Frozen>,
}

pub fn analyze(yaml: &str) -> Result<Analysis, &'static str> {
    if yaml.len() > 65536 {
        return Err("Workflow exceeds 65536 bytes.");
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
                    "message":d.message,"pointer":d.pointer,"line":d.line,"column":d.column
                    })
                })
                .collect::<Vec<_>>()
        };
        json!({"valid":self.frozen.is_some(),"parsed":self.doc.is_some(),"errors":diagnostics(&self.graph.errors),"warnings":diagnostics(&self.graph.warnings),
 "scope":"Offline syntax, graph and binding. Project-only sources may be unavailable. Runtime inputs, provider access, enabled modules and credentials remain unchecked."})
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
            "path":s.path,"id":s.id,"kind":format!("{:?}",s.kind),"initial":s.initial,
            "entry":doc.machine().pointer(&s.pointer).and_then(|n|n.get("entry"))
            }))
            .collect::<Vec<_>>()
    );
    result["transitions"] = json!(
        graph
            .transitions
            .iter()
            .map(|t| json!({
            "from":t.from,"to":t.to,"trigger":t.trigger,"invoke_id":t.invoke_id,"guard":t.guard,
            "unguarded":t.guard.is_none(),"pointer":t.pointer
            }))
            .collect::<Vec<_>>()
    );
    result["delays"] = json!(doc.metadata().delays);
    result["invocations"]=json!(sites(doc.machine()).into_iter().filter(|s|s.kind==Kind::Invoke).map(|s|{
 let src=s.value["src"].as_str().unwrap_or_default();
 let effects=OFFLINE.registry.resolve(src).map(crate::operations::effects).unwrap_or(json!("unknown"));
 json!({"path":s.state,"invoke_id":s.value["id"],"src":src,"timeout":s.value["timeout"],"effects":effects,
 "declared_writes":s.value["input"]["writes"]})
 }).collect::<Vec<_>>());
    Ok(result)
}
