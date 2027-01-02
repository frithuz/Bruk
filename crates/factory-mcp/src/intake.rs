use crate::server::Help;
use factory_types::WorkKind;
use factory_workflows::{DefinitionOrigin, WorkflowInputSpec, catalog::Entry, intake_problem};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "check_intake",
        "Check a draft input contract for issue or pull_request intake.",
        check,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Intake {
    #[schemars(length(max = crate::draft::MAX_YAML_BYTES))]
    yaml: String,
    /// issue or pull_request
    kind: String,
}

pub fn compatibility(inputs: &[WorkflowInputSpec], kind: WorkKind) -> Value {
    let target = inputs.iter().find(|i| i.work_kind == Some(kind));
    let blocker = target.and_then(|t| inputs.iter().find(|i| i.name != t.name && i.needs_value()));
    let reason = intake_problem(inputs, kind);
    let suggestion = if target.is_none() {
        Some("Add an input of the selected work type.")
    } else if blocker.is_some() {
        Some("Make the blocking input optional or give it a default.")
    } else {
        None
    };
    json!({
        "compatible": reason.is_none(),
        "fills": target.map(|i|&i.name),
        "blocking": blocker.map(|i|&i.name),
        "reason": reason,
        "suggestion": suggestion
    })
}

fn check(a: Intake) -> Result<Value, &'static str> {
    let kind = match a.kind.as_str() {
        "issue" => WorkKind::Issue,
        "pull_request" => WorkKind::PullRequest,
        _ => return Err("Expected issue or pull_request."),
    };
    let analysis = crate::draft::analyze(&a.yaml)?;
    let mut report = analysis.report();
    if let Some(document) = analysis.doc
        && !analysis
            .graph
            .errors
            .iter()
            .any(|d| d.pointer.starts_with("/meta/bruk"))
    {
        let inputs = Entry {
            origin: DefinitionOrigin::Project {
                file_path: Default::default(),
            },
            document,
        }
        .inputs();
        report["intake"] = compatibility(&inputs, kind);
    }
    Ok(report)
}
