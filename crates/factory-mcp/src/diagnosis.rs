use crate::{checkout::Checkout, projects::ProjectId, server::Help, workflows::Definitions};
use factory_storage::storage::inspection::Saved;
use factory_workflows::registry::{Kind, Operation, sites};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn register(help: &mut Help, saved: Saved, root: Checkout) {
    help.add(
        "diagnose_project",
        "Check routing and workflow references with both grants and a matching project ID.",
        move |a: ProjectId| diagnose(&saved, &root, a.project_id),
    );
}

fn diagnose(saved: &Saved, root: &Checkout, id: i64) -> Result<Value, &'static str> {
    let (routing, disabled) = saved
        .for_checkout(id, |path| root.matches(path))
        .map_err(|_| "Saved project unavailable or checkout does not match.")?;
    let defs = Definitions::load(root);
    let c = &defs.catalog;
    let mut findings = BTreeMap::new();
    let mut add = |severity: &str, reference: String, cause: &str, action: &str, location: &str| {
        findings
            .entry((reference.clone(), cause.to_owned()))
            .or_insert_with(|| {
                json!({
                    "severity": severity,
                    "reference": reference,
                    "cause": cause,
                    "action": action,
                    "location": location
                })
            });
    };
    let author = "bruk://manual/workflows/statecharts";
    let intake = "Project Settings › Issues & intake";
    for issue in &defs.skipped {
        add(
            "skipped",
            "Definitions".into(),
            issue,
            "Review local pack paths and file sizes.",
            author,
        );
    }
    if disabled.is_none() {
        add(
            "skipped",
            "Modules".into(),
            "Saved enablement is unavailable.",
            "Check module switches.",
            "Settings › Modules",
        );
    }
    for entry in c.workflows().chain(c.composites()) {
        let key = entry.canonical_id();
        if entry.document.metadata().draft {
            continue;
        }
        for site in sites(entry.document.machine())
            .into_iter()
            .filter(|s| s.kind == Kind::Invoke)
        {
            let src = site.value["src"].as_str().unwrap_or_default();
            match c.registry.resolve(src) {
                Err(_) if src.starts_with("composite/") => add(
                    "error",
                    key.clone(),
                    "Missing or unavailable composite.",
                    "Check the composite reference and its definition.",
                    author,
                ),
                Err(_) if src.starts_with("module/") => add(
                    "skipped",
                    key.clone(),
                    "Module operation unavailable offline.",
                    "Check the module and operation ID.",
                    "Settings › Modules",
                ),
                Err(_) => add(
                    "error",
                    key.clone(),
                    "Unknown operation.",
                    "Choose a source from list_operations.",
                    author,
                ),
                Ok(d) => {
                    if let Operation::Module(module, _) = &d.operation
                        && disabled
                            .as_ref()
                            .is_some_and(|ds| ds.iter().any(|id| id == module.as_str()))
                    {
                        add(
                            "error",
                            key.clone(),
                            "Operation belongs to a disabled module.",
                            "Review the module switch.",
                            "Settings › Modules",
                        )
                    }
                }
            }
        }
    }
    for (i, rule) in routing
        .intakes
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
    {
        let Some(name) = rule.assignment() else {
            continue;
        };
        let reference = format!("Intake {}", i + 1);
        let target = c.workflow(name).or_else(|| {
            c.workflows()
                .find(|e| e.document.metadata().name.eq_ignore_ascii_case(name))
        });
        match target {
            None => {
                let skipped = !defs.skipped.is_empty()
                    || name.split_once('/').is_some_and(|(ns, _)| ns.contains('.'));
                add(
                    if skipped { "skipped" } else { "error" },
                    reference,
                    if skipped {
                        "Target may belong to an unavailable layer."
                    } else {
                        "Missing workflow."
                    },
                    "Review the assigned workflow.",
                    intake,
                )
            }
            Some(e) if e.document.metadata().draft => add(
                "error",
                reference,
                "Assigned workflow is a draft.",
                "Validate and finish the draft.",
                author,
            ),
            Some(e) => {
                let check = crate::intake::compatibility(&e.inputs(), rule.kind);
                if check["compatible"] == false {
                    add(
                        "error",
                        reference,
                        "Intake cannot fill the workflow inputs.",
                        check["suggestion"].as_str().unwrap_or_default(),
                        intake,
                    )
                }
            }
        }
    }
    let truncated = findings.len() > 100;
    Ok(json!({
        "findings": findings.into_values().take(100).collect::<Vec<_>>(),
        "truncated": truncated,
        "scope": "Saved switches, effective definitions and enabled intakes only. Installed module definitions and live services were not checked."
    }))
}
