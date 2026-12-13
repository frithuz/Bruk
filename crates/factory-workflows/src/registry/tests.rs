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
