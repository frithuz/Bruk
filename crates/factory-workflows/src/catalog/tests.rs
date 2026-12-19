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

#[test]
fn import_checks_the_definition_and_reserves_ids_and_paths_across_layers() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join(BRUK_CONFIG_DIR).join("workflows");
    fs::create_dir_all(&dir).unwrap();
    let authored = Document::parse(CALL).unwrap().authored().clone();
    let source = |id: &str| {
        let mut json = authored.clone();
        json["id"] = id.into();
        json.to_string()
    };
    let load = || Catalog::load(Some(root), &builtins(), &[], Registry::default());
    let catalog = load();
    let occupied = dir.join("occupied.yaml");
    fs::write(
        &occupied,
        "id: other\ninitial: done\nstates: {done: {type: final}}",
    )
    .unwrap();
    let yml = dir.join("another.yml");
    fs::write(&yml, "malformed: [").unwrap();
    for id in [
        "occupied",
        "another",
        "fix-issue",
        "../outside",
        "needs space",
    ] {
        assert!(catalog.import_workflow(root, &source(id)).is_err(), "{id}");
    }
    let catalog = load();
    for json in [
        CALL,
        r#"{"id":"old","steps":[]}"#,
        r#"{"id":"a","id":"b"}"#,
        r#"{"id":"inline","context":{"@code":"x"},"initial":"end","states":{"end":{"type":"final"}}}"#,
        r#"{"id":"a","initial":"missing","states":{"end":{"type":"final"}}}"#,
    ] {
        assert!(catalog.import_workflow(root, json).is_err(), "{json}");
    }
    assert!(catalog.import_workflow(root, &source("other")).is_err());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    assert_eq!(fs::read_to_string(&yml).unwrap(), "malformed: [");
    let draft = catalog.import_workflow(root, &source("call")).unwrap();
    assert!(draft.metadata().draft);
    assert!(catalog.import_workflow(root, &source("call")).is_err());
    let missing = load();
    let entry = missing.workflow("call").unwrap();
    let published = draft.set("/meta/bruk/draft", false.into()).unwrap();
    let save = |catalog: &Catalog| {
        catalog.save_project(root, DefinitionKind::Workflow, Some(entry), &published)
    };
    assert!(save(&missing).unwrap_err().contains("composite/child"));
    let composites = root.join(BRUK_CONFIG_DIR).join("composites");
    fs::create_dir_all(&composites).unwrap();
    fs::write(
        composites.join("child.yml"),
        CALL.replace("id: call", "id: child")
            .replace("composite/child", "module/missing/task")
            .replace("required: true", "required: false"),
    )
    .unwrap();
    assert!(save(&load()).unwrap_err().contains("module/missing/task"));
    assert_eq!(
        fs::read_to_string(dir.join("call.yaml")).unwrap(),
        draft.source()
    );
    assert_eq!(load().workflow("other").unwrap().document.id(), "other");
}

#[test]
fn duplicate_preserves_read_only_sources_references_and_existing_overrides() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let config = root.join(BRUK_CONFIG_DIR);
    let dir = config.join("workflows");
    fs::create_dir_all(&dir).unwrap();
    let pack = root.join("defs/workflows/pack.yml");
    fs::create_dir_all(pack.parent().unwrap()).unwrap();
    fs::write(
        config.join("bruk.yaml"),
        "modules: [{name: team, source: {path: defs}}]",
    )
    .unwrap();
    fs::write(&pack, CALL.replace("id: call", "id: packed")).unwrap();
    let modules = [ModuleDefinitions::new(
        ModuleId::new("team.tools").unwrap(),
        "Tools",
        DefinitionBundle::new()
            .with_workflow("call", CALL)
            .with_composite("child", child("installed")),
    )];
    let load = || Catalog::load(Some(root), &builtins(), &modules, Registry::default());
    let reserved = dir.join("call-copy.yaml");
    fs::write(
        &reserved,
        "id: taken\nmeta: {bruk: {name: Call copy 2}}\ninitial: end\nstates: {end: {type: final}}",
    )
    .unwrap();
    let original = load();
    for id in ["call", "packed", "fix-issue"] {
        let entry = original.workflow(id).unwrap();
        assert!(entry.origin.is_read_only());
        let copy = load().duplicate_workflow(root, &entry.document).unwrap();
        if id == "call" {
            assert_eq!(copy.id(), "call-copy-3");
        }
        assert!(copy.metadata().draft);
        assert_ne!(copy.id(), id);
        assert_ne!(copy.metadata().name, entry.document.metadata().name);
        let after = load();
        assert_eq!(after.workflow(id).unwrap().document, entry.document);
        assert_eq!(after.workflow(copy.id()).unwrap().document, copy);
        let mut expected = entry.document.authored().clone();
        expected["id"] = copy.id().into();
        expected["meta"]["bruk"]["name"] = copy.metadata().name.clone().into();
        expected["meta"]["bruk"]["draft"] = true.into();
        assert_eq!(copy.authored().to_string(), expected.to_string());
    }
    let packed = original.workflow("packed").unwrap();
    fs::write(&pack, format!("{}# changed\n", packed.document.source())).unwrap();
    let draft = packed
        .document
        .set("/meta/bruk/draft", true.into())
        .unwrap();
    assert!(
        load()
            .save_project(root, DefinitionKind::Workflow, Some(packed), &draft)
            .unwrap_err()
            .contains("changed outside the editor")
    );
    assert!(!dir.join("packed.yaml").exists());

    let local = dir.join("override.yml");
    fs::write(&local, CALL.replace("name: Call", "name: Local")).unwrap();
    let catalog = load();
    let source = &catalog.workflow("call").unwrap().document;
    let copy = catalog.duplicate_workflow(root, source).unwrap();
    assert_eq!(copy.metadata().name, "Local copy 2");
    assert_eq!(fs::read_to_string(local).unwrap(), source.source());
    assert_eq!(
        load()
            .workflow("team.tools/call")
            .unwrap()
            .document
            .source(),
        CALL
    );
}

#[test]
fn disabling_builtin_workflows_blocks_standalone_launches_but_keeps_project_overrides() {
    use crate::BrukCatalog;

    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join(BRUK_CONFIG_DIR);
    let workflows = dir.join("workflows");
    fs::create_dir_all(&workflows).unwrap();
    let before = BrukCatalog::load_for_project(root);
    let builtin = before.resolve_workflow("builtin/fix-issue").unwrap();
    fs::write(dir.join("bruk.yaml"), "modules: []\n").unwrap();
    let load = || Catalog::load(Some(root), &builtins(), &[], Registry::default());
    assert!(load().freeze("fix-issue").is_ok());

    BrukManifest::set_builtin_workflows(root, false).unwrap();
    let disabled = load();
    assert!(disabled.diagnostics.is_empty());
    assert_eq!(disabled.all_workflows().count(), 0);
    assert!(disabled.freeze("fix-issue").is_err());
    assert!(disabled.freeze("builtin/fix-issue").is_err());
    assert!(disabled.freeze_document(builtin).is_err());

    // Unqualified and qualified lookups still find a project override.
    fs::write(
        workflows.join("custom.yaml"),
        "id: fix-issue\ninitial: done\nstates: {done: {type: final}}",
    )
    .unwrap();
    let project = BrukCatalog::load_for_project(root);
    assert_eq!(project.effective_workflows().len(), 1);
    assert!(
        project
            .resolve_workflow_by_id_or_name("Fix issue")
            .is_none()
    );
    assert!(project.resolve_workflow("builtin/fix-issue").is_none());
    assert!(!project.disabled_builtin_workflow("fix-issue"));
    assert!(project.disabled_builtin_workflow("builtin/fix-issue"));
    assert!(project.disabled_builtin_workflow("Fix issue"));
    assert!(!project.disabled_builtin_workflow("missing"));
    let frozen = project.charts.freeze("fix-issue").unwrap();
    assert_eq!(frozen.workflow.canonical_id, "project/fix-issue");
    assert_eq!(project.charts.freeze("project/fix-issue").unwrap(), frozen);

    BrukManifest::set_builtin_workflows(root, true).unwrap();
    let restored = load();
    assert!(restored.freeze("builtin/fix-issue").is_ok());
    assert_eq!(restored.freeze("fix-issue").unwrap(), frozen);
}
