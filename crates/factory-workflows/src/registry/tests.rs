use super::*;
use crate::chart::Document;
use serde_json::json;

#[test]
fn local_names_do_not_control_routing() {
    let mut registry = Registry::default();
    let step = StepTypeDescriptor::new(StepTypeId::new("post").unwrap(), "Post", "P")
        .with_input(StepPort::new("priority", "Priority", Type::Integer).with_required(true))
        .with_output(StepPort::text("url", "Link"))
        .with_writes(false);
    for id in ["one.tracker", "two.tracker"] {
        let module = ModuleId::new(id).unwrap();
        registry
            .module(module.clone(), &step, &[Capability::Settings])
            .unwrap();
        let descriptor = registry.resolve(&format!("module/{id}/post")).unwrap();
        assert_eq!(
            descriptor.operation,
            Operation::Module(module.clone(), step.id.clone())
        );
        assert!(!descriptor.writes);
        assert_eq!(descriptor.capabilities, [Capability::Settings]);
        assert_eq!(descriptor.outputs["url"].value_type, Type::Text);
        assert!(descriptor.bind(json!({"priority":5})).is_ok());
        assert!(descriptor.bind(json!({"priority":"high"})).is_err());
        assert!(descriptor.bind(json!({"with":{"priority":5}})).is_err());
        assert!(
            registry
                .module(module, &step, &[])
                .unwrap_err()
                .contains("Duplicate")
        );
    }
    assert!(registry.resolve("post").is_err());
    assert!(registry.resolve("module/bruk.shell").is_err());
    assert_eq!(
        registry.resolve("bruk.shell").unwrap().operation,
        Operation::Shell
    );
}

#[test]
fn shell_rejects_computed_commands_and_invalid_names_before_dispatch() {
    let registry = Registry::default();
    let shell = registry.resolve("bruk.shell").unwrap();
    let trusted = BTreeSet::from(["test_command".into()]);
    for command in [
        "{{ steps.build.output }}",
        "echo {{ inputs.test_command }}",
        "{{ inputs.issue }}",
        "{{ inputs.test_command }}{{ event.output }}",
    ] {
        assert!(
            shell
                .validate(&json!({"command":command}), &trusted)
                .is_err()
        );
    }
    assert!(
        shell
            .validate(&json!({"command":"true","env":{"1BAD":"x"}}), &trusted)
            .is_err()
    );
    shell.validate(&json!({"command":"{{ inputs.test_command }}","env":{"TEXT":"{{ inputs.issue.title }}"}}), &trusted).unwrap();
    assert_eq!(shell.outputs["exit_code"].value_type, Type::Integer);
    assert_eq!(
        registry.resolve("bruk.gate").unwrap().outputs["choice"].value_type,
        Type::Text
    );
}

#[test]
fn a_composite_exposes_only_its_declared_contract() {
    let doc = Document::parse(
        r#"
id: post
meta:
  bruk:
    inputs:
      visible: {type: boolean, default: true}
      title: {required: true}
    outputs:
      url: {type: string}
initial: done
states:
  done: {type: final}
output: {url: example}
"#,
    )
    .unwrap();
    let mut registry = Registry::default();
    registry.composite("post", "project/post", &doc).unwrap();
    let post = registry.resolve("composite/post").unwrap();
    assert_eq!(post.operation, Operation::Composite("project/post".into()));
    assert_eq!(
        post.bind(json!({"title":"Post"})).unwrap(),
        json!({"title":"Post","visible":true})
    );
    assert!(post.bind(json!({})).is_err());
    assert!(
        post.bind(json!({"title":"Post","private":"value"}))
            .is_err()
    );
    assert_eq!(post.outputs.len(), 1);
    assert!(post.outputs.contains_key("url"));
}

#[test]
fn inspection_binds_names_without_sampling_or_dispatch() {
    use crate::machine::{Event, Status};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let yaml = r#"
id: run
meta:
  bruk:
    inputs:
      filename: {required: true}
    delays:
      backoff: {type: bruk.backoff, params: {field: attempt, base_ms: 20, max_ms: 1000}}
context: {attempt: 0}
initial: test
states:
  test:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: check
      src: bruk.shell
      input:
        command: 'test -f "$FILE"'
        env: {FILE: "{{ inputs.filename }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 3}}
          target: wait
        - target: done
      onError: {target: done}
  wait:
    after:
      backoff: {target: test}
  done: {type: final}
output: {count: "{{ context.attempt }}"}
"#;
    let doc = Document::parse(yaml).unwrap();
    let registry = Registry::default();
    let sampled = Arc::new(AtomicUsize::new(0));
    let count = sampled.clone();
    let machine = registry
        .compile_with_sample(&doc, move || {
            count.fetch_add(1, Ordering::SeqCst);
            0.5
        })
        .unwrap();
    assert_eq!(sampled.load(Ordering::SeqCst), 0);
    let mut run = machine.start("id", json!({"filename":"a"}), 0).unwrap();
    let job = &run.pending()[0];
    assert_eq!(job.input["env"]["FILE"], "a");
    run.apply(Event::Completed(job.id.clone(), json!({"exit_code":1})))
        .unwrap();
    assert_eq!(run.next_deadline(), Some(20));
    assert_eq!(sampled.load(Ordering::SeqCst), 1);
    run.apply(Event::Time(20)).unwrap();
    run.apply(Event::Completed(
        run.pending()[0].id.clone(),
        json!({"exit_code":0}),
    ))
    .unwrap();
    assert_eq!(run.status(), Status::Done);
    assert_eq!(run.output().unwrap()["count"], 2);
    for (from, to, at) in [
        ("bruk.shell", "not.available", "/states/test/invoke/src"),
        (
            "bruk.when",
            "execute",
            "/states/test/invoke/onDone/0/guard/type",
        ),
        (
            "limit: 3",
            "limit: -1",
            "/states/test/invoke/onDone/1/guard",
        ),
        (
            "test -f",
            "{{ inputs.issue }}",
            "/states/test/invoke/input/command",
        ),
    ] {
        let bad = Document::parse(&yaml.replace(from, to)).unwrap();
        let diagnostic = registry.compile(&bad).err().unwrap();
        assert_eq!(diagnostic.pointer, at, "{diagnostic}");
        assert!(diagnostic.line > 1);
    }
}

#[test]
fn process_environment_binds_typed_results_once() {
    let registry = Registry::default();
    let shell = registry.resolve("bruk.shell").unwrap();
    let input=shell.bind(json!({"command":"echo $N","env":{"N":7,"EMPTY":null,"TEXT":"{{ inputs.password }}","META":{"x":1}}})).unwrap();
    assert_eq!(
        input["env"],
        json!({"N":"7","EMPTY":"","TEXT":"{{ inputs.password }}","META":r#"{"x":1}"#})
    );
}

#[test]
fn shell_artifact_paths_are_bounded_literal_file_names() {
    let registry = Registry::default();
    let shell = registry.resolve("bruk.shell").unwrap();
    let mut input = json!({"command":"true","artifacts":{"outputs":{"report":{
        "path":"report.xml","media_type":"application/xml"
    }}}});
    shell.validate(&input, &BTreeSet::new()).unwrap();
    for path in [
        "",
        ".",
        "..",
        "../private",
        "/private",
        "x/y",
        r"x\y",
        "x/",
        "{{ inputs.file }}",
    ] {
        input["artifacts"]["outputs"]["report"]["path"] = json!(path);
        let err = shell.validate(&input, &BTreeSet::new()).unwrap_err();
        assert!(!err.contains("private"));
    }
    input["artifacts"]["outputs"]["report"]["path"] = json!("report.xml");
    for limit in [0, crate::artifacts::MAX_BYTES + 1] {
        input["artifacts"]["outputs"]["report"]["max_bytes"] = json!(limit);
        assert!(shell.validate(&input, &BTreeSet::new()).is_err());
    }
}

#[test]
fn only_the_declared_composite_file_ports_cross_scope() {
    let child = r#"
id: review
meta:
  bruk:
    artifacts:
      inputs: {plan: {media_type: text/plain}}
      outputs: {summary: {from: steps.read.artifacts.report, media_type: text/plain}}
initial: read
states:
  read:
    invoke:
      id: read
      src: bruk.agent
      input:
        prompt: Review
        artifacts:
          inputs: {plan: {from: inputs.artifacts.plan, path: plan, media_type: text/plain}}
          outputs:
            report: {from: reply, media_type: text/plain}
            internal: {path: private, media_type: text/plain}
      onDone: {target: done}
  done: {type: final}
"#;
    let parent = r#"
id: parent
initial: plan
states:
  plan:
    invoke:
      id: plan
      src: bruk.agent
      input:
        prompt: Draft
        artifacts: {outputs: {plan: {from: reply, media_type: text/plain}}}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: composite/review
      input:
        artifacts:
          inputs: {plan: {from: steps.plan.artifacts.plan, media_type: text/plain}}
      onDone: {target: use}
  use:
    invoke:
      id: consume
      src: bruk.shell
      input:
        command: echo
        artifacts: {inputs: {result: {path: copy, from: steps.review.artifacts.summary, media_type: text/plain}}}
"#;
    let mut registry = Registry::default();
    registry
        .composite("review", "project/review", &Document::parse(child).unwrap())
        .unwrap();
    let compile = |source: &str| registry.compile(&Document::parse(source).unwrap());
    compile(parent).unwrap();
    compile(child).unwrap();
    for invalid in [
        parent.replace(
            "steps.review.artifacts.summary",
            "steps.review.artifacts.internal",
        ),
        parent.replace(
            "steps.review.artifacts.summary",
            "steps.read.artifacts.report",
        ),
        parent.replace("steps.plan.artifacts.plan", "context.untrusted"),
        parent.replace("inputs: {plan:", "inputs: {extra:"),
        parent.replace(
            "from: steps.plan.artifacts.plan",
            "from: steps.plan.artifacts.plan, version: inputs.id",
        ),
        child.replace("inputs.artifacts.plan", "steps.plan.artifacts.plan"),
        child.replace("inputs.artifacts.plan", "inputs.artifacts.hidden"),
        child.replace("steps.read.artifacts.report", "steps.read.artifacts.hidden"),
        child.replace("path: private", "from: reply"),
    ] {
        assert!(compile(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn module_file_binding_requires_environment_access_and_leaves_existing_ports_alone() {
    let id = ModuleId::from_static("local.check");
    let step = StepTypeDescriptor::new(StepTypeId::from_static("check"), "Check", "C");
    let bind = |step: &StepTypeDescriptor, caps: &[Capability], args| {
        let mut registry = Registry::default();
        registry.module(id.clone(), step, caps).unwrap();
        registry
            .resolve("module/local.check/check")
            .unwrap()
            .bind(args)
    };
    let files = json!({"artifacts":{"outputs":{"plan":{"path":"p","media_type":"text/plain"}}}});
    assert!(bind(&step, &[], files.clone()).is_err());
    let caps = &[Capability::AgentEnvironment];
    assert!(bind(&step, caps, files.clone()).is_ok());
    assert!(
        bind(
            &step,
            caps,
            json!({"artifacts":{"outputs":{"plan":{"from":"reply","media_type":"text/plain"}}}})
        )
        .is_err()
    );
    let legacy = step.with_input(StepPort::text("artifacts", "Legacy"));
    let existing = json!({"artifacts":"legacy"});
    assert_eq!(bind(&legacy, caps, existing.clone()).unwrap(), existing);
    assert!(bind(&legacy, caps, files).is_err());
}

#[test]
fn review_gates_accept_only_declared_pathless_inputs() {
    let registry = Registry::default();
    let gate = registry.resolve("bruk.gate").unwrap();
    let mut input = json!({"artifacts":{"inputs":{"plan":{
        "from":"steps.plan.artifacts.report","media_type":"text/plain"
    }}}});
    gate.validate(&input, &BTreeSet::new()).unwrap();
    input["artifacts"]["inputs"]["plan"]["path"] = json!("plan.md");
    assert!(gate.validate(&input, &BTreeSet::new()).is_err());
    let output = json!({"artifacts":{"outputs":{"plan":{"media_type":"text/plain"}}}});
    assert!(gate.validate(&output, &BTreeSet::new()).is_err());
}
