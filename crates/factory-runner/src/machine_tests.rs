//! Scheduler-independent conformance cases. Each fixture declares all
//! destinations. Only raw replies, clock ticks and recovery drive a session.
//! See machine_tests/coverage.md for the baseline behavior inventory.
use factory_module_api::definitions::DefinitionBundle;
use factory_workflow_runtime::{execution::VisitResult, session::Session};
use factory_workflows::{
    catalog::{Catalog, builtins},
    machine::{Event, Status, Work},
    registry::Registry,
};
use serde_json::{Value, json};

#[path = "machine_tests/adapter.rs"]
mod adapter;
#[path = "workflow_behavior.rs"]
mod behavior;

fn load(bundle: DefinitionBundle, id: &str, input: Value) -> Session {
    let registry = Registry::default();
    let catalog = Catalog::load(None, &bundle, &[], registry.clone());
    assert!(catalog.diagnostics.is_empty(), "{:?}", catalog.diagnostics);
    Session::start(catalog.freeze(id).unwrap(), &registry, "example", input, 0).unwrap()
}

fn start(source: &str) -> Session {
    load(
        DefinitionBundle::new().with_workflow("test", source),
        "test",
        json!({}),
    )
}

fn resume(run: &Session) -> Session {
    let bytes = serde_json::to_vec(&run.state()).unwrap();
    Session::resume(
        run.execution.frozen().clone(),
        &Registry::default(),
        &serde_json::from_slice(&bytes).unwrap(),
    )
    .unwrap()
}

fn job(run: &Session, id: &str) -> Work {
    run.execution
        .pending()
        .iter()
        .find(|w| w.invoke_id == id)
        .unwrap_or_else(|| panic!("No {id} in {:?}", run.execution.pending()))
        .clone()
}

fn finished(code: i32, output: &str) -> Value {
    json!({"status":"completed","exit_code":code,"output":output,"stdout":output,"stderr":if code==0{""}else{output}})
}

pub(crate) mod fixtures;

mod outcomes;

#[test]
fn project_workflow_runs_with_shared_agents_and_composite_when_builtin_workflows_are_off() {
    use factory_workflows::{BRUK_CONFIG_DIR, BrukCatalog, BrukManifest};
    use std::fs;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    BrukManifest::set_builtin_workflows(root, false).unwrap();
    let workflows = root.join(BRUK_CONFIG_DIR).join("workflows");
    fs::create_dir_all(&workflows).unwrap();
    let yaml = r#"id: custom
initial: plan
states:
  plan:
    invoke:
      id: plan
      src: bruk.agent
      input:
        agent: builtin/planner
        prompt: Plan a change
        artifacts:
          outputs:
            brief: {from: reply, media_type: application/json}
            diff: {path: diff.txt, media_type: text/plain}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: composite/builtin/review-local-change
      input:
        phase: implementation
        artifacts:
          inputs:
            ticket: {from: steps.plan.artifacts.brief, media_type: application/json}
            plan: {from: steps.plan.artifacts.brief, media_type: application/json}
            change: {from: steps.plan.artifacts.brief, media_type: application/json}
            diff: {from: steps.plan.artifacts.diff, media_type: text/plain}
            processes: {from: steps.plan.artifacts.brief, media_type: application/json}
            checks: {from: steps.plan.artifacts.brief, media_type: application/json}
            working: {from: steps.plan.artifacts.brief, media_type: application/json}
      onDone: {target: done}
  done: {type: final}
"#;
    fs::write(workflows.join("custom.yaml"), yaml).unwrap();
    let project = BrukCatalog::load_for_project(root);
    assert_eq!(project.validate(), []);
    let frozen = project.charts.freeze("custom").unwrap();
    let mut run =
        Session::start(frozen, &project.charts.registry, "example", json!({}), 0).unwrap();
    let planner = job(&run, "plan");
    assert_eq!(planner.input["agent"], "builtin/planner");
    project
        .resolve_agent(planner.input["agent"].as_str().unwrap())
        .unwrap();
    run.apply(Event::Completed(
        planner.id,
        json!({"artifacts":{"brief":"v1","diff":"v2"}}),
    ))
    .unwrap();
    assert_eq!(run.execution.pending().len(), 2);
    for id in ["review_design", "review_tests"] {
        let reviewer = job(&run, id);
        assert_eq!(reviewer.input["agent"], "builtin/reviewer");
        assert_eq!(reviewer.input["artifact_versions"]["plan"], "v1");
        project
            .resolve_agent(reviewer.input["agent"].as_str().unwrap())
            .unwrap();
        run.apply(Event::Completed(
            reviewer.id,
            json!({"artifacts":{"findings":id}}),
        ))
        .unwrap();
    }
    assert_eq!(run.execution.status(), Status::Done);
}
