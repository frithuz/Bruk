use super::*;
use crate::registry::Operation;
use factory_module_api::ModuleId;
use tempfile::tempdir;

fn child(name: &str) -> String {
    format!(
        "id: child\nmeta:\n  bruk:\n    name: {name}\n    inputs:\n      summary: {{default: fallback}}\n    outputs:\n      url: {{type: string}}\ninitial: end\nstates:\n  end: {{type: final}}\noutput: {{url: here}}\n"
    )
}

const CALL: &str = r#"
id: call
meta:
  bruk:
    name: Call
    inputs:
      issue: {type: issue, required: true, description: Report}
      focus: {default: bugs}
    max_parallel_steps: 3
initial: send
states:
  send:
    invoke:
      id: post
      src: composite/child
      onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn each_layer_replaces_only_the_effective_entry() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join(BRUK_CONFIG_DIR);
    fs::create_dir_all(dir.join("composites")).unwrap();
    let builtins = DefinitionBundle::new()
        .with_workflow("call", CALL)
        .with_composite("child", child("built-in"));
    let modules = [ModuleDefinitions::new(
        ModuleId::new("team.tools").unwrap(),
        "Tools",
        DefinitionBundle::new().with_composite("child", child("installed")),
    )];
    let load = |modules: &[ModuleDefinitions]| {
        Catalog::load(Some(tmp.path()), &builtins, modules, Registry::default())
    };
    let check = |catalog: &Catalog, ns: &str| {
        assert!(catalog.diagnostics.is_empty(), "{:?}", catalog.diagnostics);
        let entry = catalog.composite("child").unwrap();
        let descriptor = catalog.registry.resolve("composite/child").unwrap();
        assert_eq!(entry.origin.namespace(), ns);
        assert_eq!(
            descriptor.operation,
            Operation::Composite(entry.canonical_id())
        );
        assert_eq!(descriptor.title, entry.document.metadata().name);
        assert_eq!(
            descriptor.inputs["summary"].default.as_ref().unwrap(),
            "fallback"
        );
        assert!(descriptor.outputs.contains_key("url"));
    };
    check(&load(&[]), "builtin");
    check(&load(&modules), "team.tools");
    fs::write(
        dir.join("bruk.yaml"),
        "modules:\n  - {name: pack, source: {path: defs}}\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("defs/composites")).unwrap();
    fs::write(tmp.path().join("defs/composites/child.yml"), child("pack")).unwrap();
    check(&load(&modules), "pack");
    let file = dir.join("composites/override.yaml");
    fs::write(&file, child("local")).unwrap();
    let catalog = load(&modules);
    check(&catalog, "project");
    assert_eq!(
        catalog
            .composite("builtin/child")
            .unwrap()
            .document
            .metadata()
            .name,
        "built-in"
    );
    assert_eq!(
        catalog
            .composite("team.tools/child")
            .unwrap()
            .document
            .metadata()
            .name,
        "installed"
    );
    let root = catalog.workflow("call").unwrap();
    assert_eq!(root.document.metadata().max_parallel_steps, Some(3));
    let specs = root.inputs();
    assert_eq!(crate::issue_problem(&specs), None);
    assert_eq!(
        specs
            .iter()
            .find(|p| p.name == "issue")
            .unwrap()
            .description,
        "Report"
    );
}

#[test]
fn a_bad_machine_or_missing_operation_does_not_hide_a_sibling() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join(BRUK_CONFIG_DIR).join("workflows");
    fs::create_dir_all(&dir).unwrap();
    for (name, src) in [
        ("old", "id: old\nsteps: []".to_owned()),
        (
            "bad",
            CALL.replace("max_parallel_steps: 3", "max_parallel_steps: 0"),
        ),
        (
            "missing",
            CALL.replace("id: call", "id: missing")
                .replace("composite/child", "module/disabled/op"),
        ),
        (
            "pr",
            CALL.replace("id: call", "id: pr")
                .replace("type: issue", "type: pull_request"),
        ),
    ] {
        fs::write(dir.join(format!("{name}.yaml")), src).unwrap();
    }
    let catalog = Catalog::load(
        Some(tmp.path()),
        &DefinitionBundle::new().with_composite("child", child("builtin")),
        &[],
        Registry::default(),
    );
    assert_eq!(catalog.diagnostics.len(), 3, "{:?}", catalog.diagnostics);
    for name in ["old", "bad", "missing"] {
        assert!(
            catalog
                .diagnostics
                .iter()
                .any(|d| d.subject.ends_with(&format!("{name}.yaml")))
        );
    }
    let entry = catalog.workflow("pr").unwrap();
    assert_eq!(
        crate::intake_problem(&entry.inputs(), factory_types::WorkKind::PullRequest),
        None
    );
}

#[test]
fn edit_a_module_workflow_without_touching_the_bundle_or_external_edits() {
    let tmp = tempdir().unwrap();
    let modules = [ModuleDefinitions::new(
        ModuleId::new("team.tools").unwrap(),
        "Tools",
        DefinitionBundle::new()
            .with_workflow("call", CALL)
            .with_composite("child", child("installed")),
    )];
    let load = || {
        Catalog::load(
            Some(tmp.path()),
            &DefinitionBundle::new(),
            &modules,
            Registry::default(),
        )
    };
    let initial = load();
    let entry = initial.workflow("call").unwrap();
    let edited = Document::parse(&CALL.replace("name: Call", "name: Override")).unwrap();
    let save = |catalog: &Catalog, original: &Entry| {
        catalog.save_project(
            tmp.path(),
            DefinitionKind::Workflow,
            Some(original),
            &edited,
        )
    };
    let path = save(&initial, entry).unwrap();
    let reopened = load();
    let local = reopened.workflow("call").unwrap();
    assert_eq!(local.document.metadata().name, "Override");
    assert_eq!(
        reopened
            .workflow("team.tools/call")
            .unwrap()
            .document
            .source(),
        CALL
    );
    fs::write(&path, format!("# edited externally\n{}", edited.source())).unwrap();
    assert!(save(&reopened, local).is_err());
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .starts_with("# edited externally")
    );
}
