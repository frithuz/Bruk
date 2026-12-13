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
