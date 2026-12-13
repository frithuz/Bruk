use super::*;
use crate::{catalog::Catalog, registry::Operation};
use factory_module_api::{
    ModuleId, StepTypeId,
    definitions::DefinitionBundle,
    steps::{StepPort, StepTypeDescriptor},
};

fn freeze(yaml: &str) -> Frozen {
    let bundle = DefinitionBundle::new().with_workflow("build", yaml);
    Catalog::load(None, &bundle, &[], Registry::default())
        .freeze("build")
        .unwrap()
}

#[test]
fn only_raw_results_and_authored_targets_decide_where_to_go() {
    let frozen = freeze(
        r#"
id: build
meta: {bruk: {inputs: {file: {required: true}}}}
initial: review
states:
  unavailable: {type: final}
  built: {type: final}
  review:
    invoke:
      id: frontend_review
      src: bruk.shell
      input: {command: 'test -f "$FILE"', env: {FILE: "{{ inputs.file }}"}}
      onDone: {target: built}
      onError: {target: unavailable}
"#,
    );
    let start = |name: &str, inputs: Value| {
        Execution::start(frozen.clone(), &Registry::default(), name, inputs, 0)
    };
    assert!(start("missing", json!({})).is_err());
    assert!(start("extra", json!({"file":"ok","unexpected":42})).is_err());
    let mut left = start("one", json!({"file":"a"})).unwrap();
    let mut right = start("two", json!({"file":"b"})).unwrap();
    let a = left.pending()[0].clone();
    let b = right.pending()[0].clone();
    assert_eq!(a.invoke_id, "frontend_review");
    assert_eq!(a.id.path.to_string(), "review/frontend_review");
    assert_eq!(left.descriptor(&a.id).unwrap().operation, Operation::Shell);
    assert!(left.descriptor(&b.id).is_err());
    assert_eq!(a.input["env"]["FILE"], "a");
    assert_eq!(b.input["env"]["FILE"], "b");
    let outcome = Event::Completed(a.id, json!({"exit_code":1}));
    left.apply(outcome.clone()).unwrap();
    assert_eq!(left.value(), "built");
    assert_eq!(right.status(), Status::Active);
    assert!(left.apply(outcome).is_err());
    assert_eq!(left.history().len(), 1);
    right
        .apply(Event::Failed(b.id, json!({"message":"cannot start"})))
        .unwrap();
    assert_eq!(right.value(), "unavailable");
    assert_eq!(right.status(), Status::Done);
}

#[test]
fn direct_module_binding_preserves_description_payload_only() {
    let mut registry = Registry::default();
    let module = ModuleId::new("tracker.one").unwrap();
    let step = StepTypeDescriptor::new(StepTypeId::new("post").unwrap(), "Post", "P")
        .with_input(StepPort::text("description", "Description").with_required(true));
    registry.module(module.clone(), &step, &[]).unwrap();
    let bundle = DefinitionBundle::new().with_workflow(
        "build",
        r#"
id: build
initial: send
states:
  send:
    invoke:
      id: report
      description: "{{ this is not an expression }}"
      src: module/tracker.one/post
      input: {description: for-provider}
      onDone: {target: sent}
  sent: {type: final}
"#,
    );
    let frozen = Catalog::load(None, &bundle, &[], registry.clone())
        .freeze("build")
        .unwrap();
    assert!(Execution::start(frozen.clone(), &Registry::default(), "a", json!({}), 0).is_err());
    let run = Execution::start(frozen, &registry, "a", json!({}), 0).unwrap();
    let work = &run.pending()[0];
    assert_eq!(work.src, "module/tracker.one/post");
    assert_eq!(work.input, json!({"description":"for-provider"}));
    assert_eq!(
        run.descriptor(&work.id).unwrap().operation,
        Operation::Module(module, step.id)
    );
}

#[test]
fn initial_final_is_done_without_work() {
    let frozen = freeze("id: build\ninitial: done\nstates: {done: {type: final}}\n");
    let run = Execution::start(frozen, &Registry::default(), "a", json!({}), 0).unwrap();
    assert_eq!(run.status(), Status::Done);
    assert!(run.pending().is_empty());
    assert!(run.history().is_empty());
}
