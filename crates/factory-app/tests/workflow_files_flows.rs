//! Workflows overview actions against real projects, native menu events and file dialogs.
mod common;

use std::{
    fs,
    path::{Path, PathBuf},
};

use common::{App, ApplicationMenu, Layout, RUN_WAIT, init_origin_repo, start_with_db};
use factory_core::ProjectDatabase;
use factory_workflows::chart::Document;
use nsh_core::{
    file_dialog::{FileFilter, FileRequest},
    prelude::{point, px},
};
use tempfile::TempDir;

const WORKFLOW: &str = r#"id: ship
description: Test the build
meta:
  bruk:
    name: Ship
    inputs:
      note: {type: string, default: "default text"}
initial: checks
states:
  checks:
    initial: run
    states:
      run:
        invoke:
          id: verify
          src: bruk.shell
          input: {command: echo ready}
          onDone:
            - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
              actions: [{type: bruk.assign, params: {field: checked, value: true}}]
              target: send
            - target: end
      send:
        invoke:
          id: notify
          src: composite/report
          input: {summary: "{{ inputs.note }}"}
          onDone: {target: end}
      end: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;

const REPORT: &str = r#"id: report
meta: {bruk: {inputs: {summary: {type: string}}}}
initial: end
states:
  end: {type: final}
"#;

fn project(tmp: &Path, name: &str) -> (PathBuf, PathBuf) {
    let db = tmp.join(format!("{name}.db"));
    let root = init_origin_repo(&tmp.join(name));
    ProjectDatabase::open(&db)
        .unwrap()
        .register_project(name, &root, "trunk", "")
        .unwrap();
    let dir = root.join(".agents/bruk/workflows");
    fs::create_dir_all(&dir).unwrap();
    (db, dir)
}

fn overview(db: &Path) -> App {
    let mut app = start_with_db(db.to_owned());
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-header-import").unwrap();
    app
}

fn action(app: &mut App, id: &str) {
    app.press("id:wfo-inspector-more").unwrap();
    app.press(&format!("id:wfo-action-{id}")).unwrap();
}

fn read(path: &Path) -> Document {
    Document::parse(&fs::read_to_string(path).unwrap()).unwrap()
}

fn edit(app: &mut App, pointer: &str, text: &str) {
    let field = format!("id:wfe-field{pointer}");
    app.clear(&field).unwrap();
    app.type_text(&field, text).unwrap();
}

#[test]
fn export_import_publish_run_duplicate_and_reopen() {
    let temp = TempDir::new().unwrap();
    let (source_db, source) = project(temp.path(), "author");
    let (db, dest) = project(temp.path(), "recipient");
    let out = temp.path().join("export");
    fs::create_dir(&out).unwrap();
    let json = out.join("transfer.json");
    let dependency = |dir: &Path| {
        let composites = dir.parent().unwrap().join("composites");
        fs::create_dir_all(&composites).unwrap();
        fs::write(composites.join("report.yaml"), REPORT).unwrap();
    };
    dependency(&source);
    fs::write(source.join("release.yml"), WORKFLOW).unwrap();
    let mut expected = Document::parse(WORKFLOW).unwrap().authored().clone();
    {
        let mut app = overview(&source_db);
        app.press("id:wfo-row-ship").unwrap();
        app.on_pick_save_path(Some(json.clone())).unwrap();
        app.press_key("mod+shift+e").unwrap();
        app.wait_for("Exported workflow JSON").unwrap();
        let FileRequest::SaveDialog(dialog) = app.screen().file_requests().last().unwrap() else {
            panic!()
        };
        assert_eq!(dialog.file_name.as_deref(), Some("ship.json"));
        assert_eq!(dialog.filters, [FileFilter::new("JSON", ["json"])]);
        assert!(dialog.title.as_deref().unwrap().contains("sensitive"));
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        let exported: serde_json::Value =
            serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
        assert_eq!(exported.to_string(), expected.to_string());
    }
    let original = dest.join("ship.yaml");
    {
        let mut app = start_with_db(db.clone());
        let file = ApplicationMenu::watch(&mut app, "File");
        app.press("id:sidebar-workflows-1").unwrap();
        app.on_pick_paths(vec![json.clone()]).unwrap();
        file.choose(&mut app, "Import Workflow…");
        app.wait_for("id:wfo-row-ship").unwrap();
        let FileRequest::OpenDialog(dialog) = app.screen().file_requests().last().unwrap() else {
            panic!()
        };
        assert_eq!(dialog.filters, [FileFilter::new("JSON", ["json"])]);
        assert!(!dialog.multiple && dialog.picks_files() && !dialog.picks_folders());
        assert!(app.screen().texts().iter().any(|text| text.contains("Before publishing") && text.contains("composite/report")), "{:?}", app.screen().texts());
        expected["meta"]["bruk"]["draft"] = true.into();
        assert_eq!(read(&original).authored().to_string(), expected.to_string());
        assert!(!app.screen().enabled("id:wfo-inspector-run").unwrap());
        action(&mut app, "toggle-draft");
        app.wait_for("text:/Cannot publish/").unwrap();
        assert!(read(&original).metadata().draft);
        assert!(!dest.parent().unwrap().join("composites").exists());
        assert!(
            ProjectDatabase::open(&db)
                .unwrap()
                .list_all_workflow_runs()
                .unwrap()
                .is_empty()
        );
    }
    {
        let mut app = start_with_db(db.clone());
        let workflow_menu = ApplicationMenu::watch(&mut app, "Workflow");
        app.press("id:sidebar-workflows-1").unwrap();
        app.press("id:wfo-filter-drafts").unwrap();
        app.press("id:wfo-row-ship").unwrap();
        app.press_key("mod+e").unwrap();
        app.wait_for("id:wfe-header-run").unwrap();
        assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
        app.press("id:wfe-header-back").unwrap();
        dependency(&dest);
        app.press("id:wfo-header-reload").unwrap();
        action(&mut app, "toggle-draft");
        app.wait_for("Published 'Ship'").unwrap();
        assert!(!read(&original).metadata().draft);
        app.press("id:wfo-filter-all").unwrap();
        app.press("id:wfo-inspector-run").unwrap();
        app.press("id:wfo-run-start").unwrap();
        app.wait_for_within("text:/Completed 'Ship'/", RUN_WAIT)
            .unwrap();
        app.press("id:sidebar-workflows-1").unwrap();
        app.press("id:wfo-row-ship").unwrap();
        app.wait_for("id:wfo-recent-run-1").unwrap();
        workflow_menu.choose(&mut app, "Duplicate");
        app.wait_for("id:wfo-row-ship-copy").unwrap();
        assert!(!app.screen().matches("id:wfo-recent-run-1").unwrap());
        app.press("id:wfo-row-ship").unwrap();
        action(&mut app, "duplicate");
        app.wait_for("id:wfo-row-ship-copy-2").unwrap();
        // The rows no longer all fit, so the table scrolls to the new one.
        app.wait_until_idle().unwrap();
        Layout::of(app.screen()).assert_inside("id:wfo-row-ship-copy-2", "id:wfo-table");
        app.press("id:wfo-inspector-edit").unwrap();
        edit(&mut app, "/meta/bruk/name", "Second copy");
        edit(&mut app, "/description", "Independent edits");
        app.press("id:wfe-header-save").unwrap();
        app.wait_for("text:/Saved .*ship-copy-2.yaml/").unwrap();
        app.press("id:wfe-header-back").unwrap();
        app.press("id:wfo-header-reload").unwrap();
        app.wait_for("Independent edits").unwrap();
    }
    let mut app = overview(&db);
    for (suffix, name) in [
        ("", "Ship"),
        ("-copy", "Ship copy"),
        ("-copy-2", "Second copy"),
    ] {
        let id = format!("ship{suffix}");
        let doc = read(&dest.join(format!("{id}.yaml")));
        assert_eq!(doc.id(), id);
        assert_eq!(doc.metadata().name, name);
        assert_eq!(doc.metadata().draft, !suffix.is_empty());
        assert_eq!(doc.authored()["states"], expected["states"]);
        assert_eq!(
            doc.authored()["description"],
            if suffix == "-copy-2" {
                "Independent edits"
            } else {
                "Test the build"
            }
        );
        let row = format!("id:wfo-row-{id}");
        // The table draws only the rows near those in view.
        if !app.screen().matches(&row).unwrap() {
            app.wheel("id:wfo-table", point(px(0.0), px(600.0)))
                .unwrap();
        }
        app.press(&row).unwrap();
        assert_eq!(
            app.screen().matches("id:wfo-recent-run-1").unwrap(),
            suffix.is_empty()
        );
    }
    let runs = ProjectDatabase::open(&db)
        .unwrap()
        .list_all_workflow_runs()
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].workflow_id, "ship");
}

const TRIAGE: &str = r#"id: triage
meta: {bruk: {name: Review work, inputs: {item: {type: issue, required: true}}}}
initial: check
states:
  check:
    invoke: {id: inspect, src: bruk.shell, input: {command: echo ok}, onDone: {target: done}}
  done: {type: final}
"#;

#[test]
fn cancelling_and_failed_file_actions_leave_selection_and_sources_alone() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "cancel");
    let file = dir.join("external.yml");
    fs::write(&file, TRIAGE).unwrap();
    let mut app = overview(&db);
    app.press("id:wfo-row-triage").unwrap();
    app.on_pick_paths(vec![]).unwrap();
    app.press("id:wfo-template-import").unwrap();
    app.on_pick_save_path(None).unwrap();
    action(&mut app, "export");
    app.wait_until_idle().unwrap();
    assert!(!app.screen().shows("Exported workflow JSON"));

    let bad = temp.path().join("bad.json");
    for content in [
        None,
        Some("id: broken"),
        Some(r#"{"id":"old","steps":[]}"#),
        Some(r#"{"id":"../outside","initial":"end","states":{"end":{"type":"final"}}}"#),
    ] {
        if let Some(text) = content {
            fs::write(&bad, text).unwrap();
        }
        app.on_pick_paths(vec![bad.clone()]).unwrap();
        app.press("id:wfo-header-import").unwrap();
        app.wait_for("text:/Cannot import workflow/").unwrap();
        app.wait_until_idle().unwrap();
        assert!(!dir.parent().unwrap().join("outside.yaml").exists());
    }
    fs::write(&bad, read(&file).authored().to_string()).unwrap();
    app.on_pick_paths(vec![bad]).unwrap();
    app.press("id:wfo-header-import").unwrap();
    app.wait_for("text:/already in use/").unwrap();
    app.on_pick_save_path(Some(temp.path().join("missing/export.json")))
        .unwrap();
    action(&mut app, "export");
    app.wait_for("text:/Cannot export workflow/").unwrap();
    assert!(
        app.screen()
            .matches("id:wfo-inspector >> text:Review work")
            .unwrap()
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), TRIAGE);

    let external = format!("{TRIAGE}# new external edit\n");
    fs::write(&file, &external).unwrap();
    action(&mut app, "toggle-draft");
    app.wait_for("text:/changed outside the editor/").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), external);
    assert!(app.screen().enabled("id:wfo-inspector-run").unwrap());

    // An existing file at the creation path cannot cause an in-memory duplicate.
    fs::rename(&dir, dir.with_extension("bak")).unwrap();
    fs::write(&dir, "occupied").unwrap();
    action(&mut app, "duplicate");
    app.wait_for("text:/Cannot duplicate workflow/").unwrap();
    assert!(!app.screen().matches("id:wfo-row-triage-copy").unwrap());
}

#[test]
fn importing_without_metadata_reports_missing_agents_and_keeps_the_draft() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "agents");
    let mut app = overview(&db);
    let input = temp.path().join("agent.json");
    let machine = serde_json::json!({
        "id": "lookup",
        "initial": "check",
        "states": {
            "check": {
                "invoke": {
                    "id": "inspect", "src": "bruk.agent",
                    "input": {"agent": "absent-agent", "prompt": "Check the project"},
                    "onDone": {"target": "done"}
                }
            },
            "done": {"type": "final"}
        }
    });
    fs::write(&input, machine.to_string()).unwrap();
    app.on_pick_paths(vec![input]).unwrap();
    app.press("id:wfo-header-import").unwrap();
    app.wait_for("text:/Before publishing.*absent-agent/")
        .unwrap();
    let file = dir.join("lookup.yaml");
    let draft = read(&file);
    assert!(draft.metadata().draft);
    assert_eq!(draft.authored()["states"], machine["states"]);
    action(&mut app, "toggle-draft");
    app.wait_for("text:/Cannot publish.*absent-agent/").unwrap();
    assert_eq!(read(&file), draft);
}

#[test]
fn builtin_workflows_follow_the_checkout_across_projects_clones_and_pulls() {
    let temp = TempDir::new().unwrap();
    let (path, dir) = project(temp.path(), "author");
    let root = temp.path().join("author");
    let git = |cwd: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let clone = |name: &str| {
        git(temp.path(), &["clone", "author", name]);
        let checkout = temp.path().join(name);
        ProjectDatabase::open(&path)
            .unwrap()
            .register_project(name, &checkout, "trunk", "")
            .unwrap();
        checkout
    };
    let existing = clone("existing");
    fs::write(
        dir.join("triage.yaml"),
        TRIAGE.replace("required: true", "required: false"),
    )
    .unwrap();
    let manifest = dir.parent().unwrap().join("bruk.yaml");
    let switch = "id:ps-builtin-workflows";
    let settings = |app: &mut App| {
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-workflows").unwrap();
        app.wait_for(switch).unwrap();
    };
    {
        let mut app = overview(&path);
        app.wait_for("id:wfo-row-fix-issue").unwrap();
        settings(&mut app);
        assert_eq!(
            app.screen().accessibility_state(switch).unwrap().checked,
            Some(nsh_core::Checked::True)
        );
        // A save must immediately replace the catalog even with the watcher off.
        app.press("id:ps-auto-reload-workflows").unwrap();
        app.press(switch).unwrap();
        app.wait_for_gone("id:ps-workflow-switch-fix-issue", RUN_WAIT)
            .unwrap();
        assert!(
            app.screen()
                .matches("id:ps-workflow-switch-review-work")
                .unwrap()
        );
        assert!(
            fs::read_to_string(&manifest)
                .unwrap()
                .contains("builtin_workflows: false")
        );
        app.press("id:sidebar-workflows-1").unwrap();
        app.wait_for("id:wfo-row-triage").unwrap();
        for id in ["fix-issue", "review-pr", "local-feature"] {
            assert!(!app.screen().matches(&format!("id:wfo-row-{id}")).unwrap());
            assert!(
                !app.screen()
                    .matches(&format!("id:wfo-template-{id}"))
                    .unwrap()
            );
        }
        assert!(app.screen().matches("id:wfo-template-blank").unwrap());
        app.press("id:sidebar-project-1").unwrap();
        app.wait_for("id:workspace-workflow-triage").unwrap();
        assert!(
            !app.screen()
                .matches("id:workspace-workflow-fix-issue")
                .unwrap()
        );
        app.press("id:sidebar-project-2").unwrap();
        app.wait_for("id:workspace-workflow-fix-issue").unwrap();
        assert!(!existing.join(".agents/bruk/bruk.yaml").exists());
    }

    git(&root, &["add", ".agents/bruk"]);
    git(&root, &["commit", "-m", "Use project workflows"]);
    git(&existing, &["pull", "--ff-only"]);
    clone("fresh");
    let mut app = overview(&path);
    for id in 1..=3 {
        app.press(&format!("id:sidebar-project-{id}")).unwrap();
        app.wait_for("id:workspace-workflow-triage").unwrap();
        assert!(
            !app.screen()
                .matches("id:workspace-workflow-fix-issue")
                .unwrap()
        );
    }
    app.press("id:workspace-run").unwrap();
    app.press("id:workspace-run-start").unwrap();
    app.wait_for_within("text:/Completed 'Review work'/", RUN_WAIT)
        .unwrap();
    settings(&mut app);
    assert_eq!(
        app.screen().accessibility_state(switch).unwrap().checked,
        Some(nsh_core::Checked::False)
    );
    app.press(switch).unwrap();
    app.wait_for("id:ps-workflow-switch-fix-issue").unwrap();
    app.press("id:sidebar-workflows-3").unwrap();
    app.wait_for("id:wfo-row-fix-issue").unwrap();
    assert!(app.screen().matches("id:wfo-template-fix-issue").unwrap());
    assert!(
        fs::read_to_string(manifest)
            .unwrap()
            .contains("builtin_workflows: false")
    );
}

#[test]
fn automatic_reload_follows_each_projects_switch_and_manual_reload_always_works() {
    let temp = TempDir::new().unwrap();
    let (path, first) = project(temp.path(), "one");
    let db = ProjectDatabase::open(&path).unwrap();
    let root = init_origin_repo(&temp.path().join("two"));
    let two = db.register_project("two", &root, "trunk", "").unwrap();
    let mut settings =
        factory_config::ProjectSettings::empty("two", root.to_str().unwrap(), "trunk");
    settings.auto_reload_workflows = false;
    db.save_project_settings(two.id, &settings).unwrap();
    let second = root.join(".agents/bruk/workflows");
    let mut app = overview(&path);
    app.wait_until_idle().unwrap();

    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("triage.yaml"), TRIAGE).unwrap();
    let file = first.join("review.yml");
    fs::write(&file, TRIAGE).unwrap();
    app.wait_for("id:wfo-row-triage").unwrap();
    app.press("id:sidebar-project-2").unwrap();
    app.press("id:sidebar-workflows-2").unwrap();
    assert!(!app.screen().matches("id:wfo-row-triage").unwrap());
    app.press("id:wfo-header-reload").unwrap();
    app.wait_for("id:wfo-row-triage").unwrap();

    // Enabling picks up an edit made while off, even in Project Settings.
    fs::write(
        second.join("triage.yaml"),
        TRIAGE.replace("Review work", "Second project"),
    )
    .unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("Review work").unwrap();
    app.press("id:ps-auto-reload-workflows").unwrap();
    app.wait_for("Second project").unwrap();
    assert!(
        db.load_project_settings(two.id)
            .unwrap()
            .unwrap()
            .auto_reload_workflows
    );
    app.press("id:ps-auto-reload-workflows").unwrap();
    fs::remove_file(second.join("triage.yaml")).unwrap();

    app.press("id:sidebar-workflows-1").unwrap();
    fs::write(&file, "states: [").unwrap();
    app.wait_for("id:wfo-unloaded-banner").unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("Not loaded").unwrap();
    let replacement = first.join("temporary");
    fs::write(
        &replacement,
        TRIAGE.replace("Review work", "Fixed workflow"),
    )
    .unwrap();
    fs::rename(replacement, &file).unwrap();
    app.wait_for("Fixed workflow").unwrap();
    assert!(!app.screen().shows("Not loaded"));

    app.press("id:sidebar-workflows-2").unwrap();
    app.wait_for("Second project").unwrap();
    app.press("id:wfo-header-reload").unwrap();
    app.wait_for_gone("id:wfo-row-triage", RUN_WAIT).unwrap();
    assert!(
        !db.load_project_settings(two.id)
            .unwrap()
            .unwrap()
            .auto_reload_workflows
    );
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
}

#[test]
fn a_workflow_stays_switched_off_while_its_file_is_being_fixed() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "repair");
    let file = dir.join("triage.yaml");
    fs::write(&file, TRIAGE).unwrap();
    let mut app = overview(&db);
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-tab-workflows").unwrap();
    let switch = "id:ps-workflow-switch-review-work";
    app.press(switch).unwrap();
    fs::write(&file, "states: [").unwrap();
    app.wait_for("Not loaded").unwrap();
    assert!(!app.screen().matches(switch).unwrap());
    // Persist a different setting while the workflow is unavailable.
    app.press("id:ps-auto-reload-workflows").unwrap();
    drop(app);
    fs::write(&file, TRIAGE.replace("Review work", "Repaired")).unwrap();
    let mut app = overview(&db);
    app.wait_for("id:wfo-row-triage").unwrap();
    assert!(app.screen().matches("id:wfo-row-triage-off").unwrap());
}

#[test]
fn automatic_reload_follows_git_checkout_and_directory_replacement() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "branch");
    let root = temp.path().join("branch");
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap()
                .status
                .success(),
            "git {args:?}"
        );
    };
    git(&["switch", "-c", "feature"]);
    fs::write(dir.join("review.yml"), TRIAGE).unwrap();
    git(&["add", ".agents"]);
    git(&["commit", "-m", "add triage"]);
    git(&["switch", "trunk"]);
    assert!(!dir.exists());
    let mut app = overview(&db);
    git(&["switch", "feature"]);
    app.wait_for("id:wfo-row-triage").unwrap();
    app.press("id:wfo-row-triage").unwrap();
    fs::rename(dir.parent().unwrap(), root.join("previous")).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("renamed.yaml"),
        TRIAGE.replace("Review work", "Replaced"),
    )
    .unwrap();
    app.wait_for("id:wfo-inspector >> text:Replaced").unwrap();
    fs::remove_file(dir.join("renamed.yaml")).unwrap();
    app.wait_for_gone("id:wfo-row-triage", RUN_WAIT).unwrap();
}

#[test]
fn automatic_reload_revalidates_dependencies_and_preserves_unsaved_changes() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "validate");
    let root = dir.parent().unwrap();
    let path = dir.join("plan.yaml");
    let workflow = r#"id: plan
meta: {bruk: {name: Make plans}}
initial: Plan
states:
  Plan:
    invoke: {id: plan, src: bruk.agent, input: {agent: scout, prompt: Plan the change}, onDone: {target: done}}
  done: {type: final}
"#;
    fs::write(&path, workflow).unwrap();
    let mut app = overview(&db);
    app.press("id:wfo-row-plan").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.press("id:wfe-header-validate").unwrap();
    app.wait_for("id:wfe-message >> text:/scout/").unwrap();
    fs::create_dir_all(root.join("agents")).unwrap();
    fs::write(
        root.join("agents/scout.md"),
        "---\nname: Scout\nskills: [inspect]\n---\nMake plans.",
    )
    .unwrap();
    app.wait_for("text:/requires unknown skill 'inspect'/")
        .unwrap();
    let skill = root.join("skills/inspect/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "---\nname: Inspect\n---\nRead the files.").unwrap();
    app.wait_for("text:/^0 errors/").unwrap();
    fs::remove_file(skill).unwrap();
    app.wait_for("text:/requires unknown skill 'inspect'/")
        .unwrap();

    // Follow a clean revision and then keep applied changes on the next refresh.
    fs::write(&path, workflow.replace("Make plans", "Saved title")).unwrap();
    app.wait_for("Saved title").unwrap();
    edit(&mut app, "/meta/bruk/name", "Local title");
    app.press("id:wfe-apply").unwrap();
    let external = workflow.replace("Make plans", "Another title");
    fs::write(&path, &external).unwrap();
    app.wait_for("text:/changed outside the editor/").unwrap();
    assert!(app.screen().shows("Local title"));
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-external").unwrap();
    assert!(
        app.screen()
            .input_text("id:wfe-yaml")
            .unwrap()
            .unwrap()
            .contains("Local title")
    );
    assert_eq!(fs::read_to_string(path).unwrap(), external);
}

#[test]
fn manual_reload_preserves_unapplied_fields_and_reports_the_new_source() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "editing");
    let path = dir.join("triage.yaml");
    fs::write(&path, TRIAGE).unwrap();
    let mut app = overview(&db);
    app.press("id:wfo-row-triage").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    edit(&mut app, "/meta/bruk/name", "Unapplied title");
    app.press("id:wfe-header-back").unwrap();
    let changed = TRIAGE.replace("Review work", "On disk title");
    fs::write(&path, &changed).unwrap();
    app.press("id:wfo-header-reload").unwrap();
    app.wait_for("id:wfo-inspector >> text:On disk title")
        .unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("text:/changed outside the editor/").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:wfe-field/meta/bruk/name")
            .unwrap(),
        Some("Unapplied title")
    );
    app.press("id:wfe-header-save").unwrap();
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-external").unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
}

#[test]
fn overview_uses_the_saved_revision_and_keeps_the_pending_override() {
    let temp = TempDir::new().unwrap();
    let (db, dir) = project(temp.path(), "override");
    let mut app = overview(&db);
    app.press("id:wfo-row-fix-issue").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    edit(&mut app, "/meta/bruk/name", "Local override");
    app.press("id:wfe-header-back").unwrap();
    let path = temp.path().join("saved.json");
    app.on_pick_save_path(Some(path.clone())).unwrap();
    action(&mut app, "export");
    app.wait_for("Exported workflow JSON").unwrap();
    let FileRequest::SaveDialog(dialog) = app.screen().file_requests().last().unwrap() else {
        panic!()
    };
    assert!(
        dialog
            .title
            .as_deref()
            .unwrap()
            .contains("without unsaved edits")
    );
    assert_eq!(read(&path).metadata().name, "Fix issue");
    action(&mut app, "toggle-draft");
    app.wait_for("text:/unsaved editor changes/").unwrap();
    action(&mut app, "duplicate");
    app.wait_for("id:wfo-row-fix-issue-copy").unwrap();
    assert_eq!(
        read(&dir.join("fix-issue-copy.yaml")).metadata().name,
        "Fix issue copy"
    );
    assert!(!dir.join("fix-issue.yaml").exists());
    action(&mut app, "delete");
    assert!(!dir.join("fix-issue-copy.yaml").exists());
    app.press("id:wfo-row-fix-issue").unwrap();
    app.press_key("mod+e").unwrap();
    app.wait_for("Unsaved changes").unwrap();
    app.press("id:wfe-toggle/meta/bruk/draft").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_for("text:/Saved .*fix-issue.yaml/").unwrap();
    let local = read(&dir.join("fix-issue.yaml"));
    assert_eq!(local.metadata().name, "Local override");
    assert!(local.metadata().draft);
    app.press("id:wfe-header-back").unwrap();
    action(&mut app, "delete");
    app.wait_for("id:wfo-inspector >> text:Fix issue").unwrap();
    action(&mut app, "toggle-draft");
    app.wait_for("Moved to draft 'Fix issue'").unwrap();
    assert!(read(&dir.join("fix-issue.yaml")).metadata().draft);

    app.press("id:wfo-template-review-pr").unwrap();
    app.wait_for("id:wfo-inspector >> text:Review a pull request")
        .unwrap();
    let template = read(&dir.join("review-pr.yaml"));
    assert!(template.metadata().draft);
    assert_eq!(template.id(), "review-pr");

    assert!(!dir.join("local-feature.yaml").exists());
    app.press("id:wfo-template-local-feature").unwrap();
    app.wait_for("id:wfo-inspector >> text:Local feature development")
        .unwrap();
    let feature = read(&dir.join("local-feature.yaml"));
    assert!(feature.metadata().draft);
    assert_eq!(feature.id(), "local-feature");
    assert!(feature.authored()["states"]["implementation_review"].is_object());
    assert!(read(&dir.join("fix-issue.yaml")).metadata().draft);
}

fn waiting_project(temp: &Path, workflow: &str) -> (PathBuf, PathBuf, ProjectDatabase) {
    use factory_github::ProjectWorkQueue;
    use factory_module_api::issues::{Issue, IssueList};
    use factory_types::{ProjectIntake, ProjectSourceId, WorkKind};

    let (db_path, dir) = project(temp, "waiting");
    let file = dir.join("not-the-id.yml");
    fs::write(&file, TRIAGE).unwrap();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let source = ProjectSourceId::new("github");
    let mut row = ProjectIntake::new("Incoming", source.clone(), WorkKind::Issue);
    row.workflow_name = Some(workflow.into());
    let mut settings = factory_config::ProjectSettings::empty(
        "waiting",
        &temp.join("waiting").to_string_lossy(),
        "trunk",
    );
    settings.intakes.add(row).unwrap();
    let mut queue = ProjectWorkQueue::empty("waiting");
    queue.intakes = settings.intakes.clone();
    queue.apply_issue_list(
        &source,
        WorkKind::Issue,
        "GitHub",
        &IssueList::new(
            "acme/waiting",
            vec![Issue::new(13, "Next issue", "").with_author_trusted(true)],
        ),
    );
    assert_eq!(queue.items.len(), 1);
    db.save_project_settings_and_queue(1, &settings, &queue)
        .unwrap();
    (db_path, file, db)
}

#[test]
fn saved_builtin_assignments_wait_and_the_picker_offers_project_workflows() {
    let temp = TempDir::new().unwrap();
    let (db_path, file, db) = waiting_project(temp.path(), "Fix issue");
    let mut queue = db.load_project_work_queue(1).unwrap().unwrap();
    queue
        .workflows
        .push(factory_github::ProjectWorkflowSummary {
            name: "Fix issue".into(),
            has_failed_run: false,
        });
    db.save_project_work_queue(1, &queue).unwrap();
    let manifest = file.parent().unwrap().parent().unwrap().join("bruk.yaml");
    fs::write(&manifest, "builtin_workflows: false\n").unwrap();
    let mut app = start_with_db(db_path);
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("id:wq-card-github-issue-13-waits").unwrap();
    app.press("id:wq-card-github-issue-13").unwrap();
    app.wait_for("text:/Built-in workflows are off/").unwrap();
    assert!(!app.screen().enabled("id:wq-inspector-start-now").unwrap());
    app.press("id:wq-inspector-use-another-workflow").unwrap();
    app.wait_for("role:option[Review work]").unwrap();
    assert!(!app.screen().matches("role:option[Fix issue]").unwrap());
    app.press_key("escape").unwrap();
    fs::write(&manifest, "builtin_workflows: true\n").unwrap();
    app.wait_for_gone("text:/Built-in workflows are off/", RUN_WAIT)
        .unwrap();
    app.press("id:wq-inspector-use-another-workflow").unwrap();
    app.wait_for("role:option[Fix issue]").unwrap();
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
}

#[test]
fn queued_work_respects_drafts_renames_intake_validation_and_the_project_switch() {
    let temp = TempDir::new().unwrap();
    let (db_path, file, db) = waiting_project(temp.path(), "Review work");
    {
        let mut app = overview(&db_path);
        app.press("id:wfo-row-triage").unwrap();
        action(&mut app, "toggle-draft");
        app.wait_for("Moved to draft 'Review work'").unwrap();
        assert!(read(&file).metadata().draft);
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-workflows").unwrap();
        app.wait_for("text:/Draft · 1 step/").unwrap();
        assert_eq!(
            app.screen()
                .accessibility_state("id:ps-workflow-switch-review-work")
                .unwrap()
                .checked,
            Some(nsh_core::Checked::True)
        );
        app.press("id:ps-workflow-switch-review-work").unwrap();
        app.press("id:ps-workflow-switch-review-work").unwrap();
    }
    let mut settings = db.load_project_settings(1).unwrap().unwrap();
    settings.auto_start_matching_work = true;
    db.save_project_settings(1, &settings).unwrap();
    {
        let mut app = start_with_db(db_path.clone());
        app.press("id:sidebar-work-queue-1").unwrap();
        app.wait_for("id:wq-card-github-issue-13-waits").unwrap();
        app.press("id:wq-card-github-issue-13").unwrap();
        app.wait_for("text:/is a draft/").unwrap();
        assert!(!app.screen().enabled("id:wq-inspector-start-now").unwrap());
        app.press_key("alt+mod+enter").unwrap();
        app.wait_for("text:/No queued issue can start.*draft/")
            .unwrap();

        // Reloading a published revision clears the wait without dispatching the issue.
        let draft = fs::read_to_string(&file).unwrap();
        fs::write(&file, TRIAGE).unwrap();
        app.press("id:sidebar-workflows-1").unwrap();
        app.press("id:wfo-header-reload").unwrap();
        app.press("id:sidebar-work-queue-1").unwrap();
        app.wait_for_gone("id:wq-card-github-issue-13-waits", RUN_WAIT)
            .unwrap();
        app.wait_until_idle().unwrap();
        assert!(db.list_all_workflow_runs().unwrap().is_empty());
        fs::write(&file, &draft).unwrap();
        app.wait_for("id:wq-card-github-issue-13-waits").unwrap();
        fs::write(&file, TRIAGE).unwrap();
        app.wait_for_gone("id:wq-card-github-issue-13-waits", RUN_WAIT)
            .unwrap();
        app.wait_until_idle().unwrap();
        assert!(db.list_all_workflow_runs().unwrap().is_empty());
        fs::write(&file, draft).unwrap();
        app.wait_for("id:wq-card-github-issue-13-waits").unwrap();
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-workflows").unwrap();
        app.press("id:ps-workflow-switch-review-work").unwrap();
        app.press("id:sidebar-workflows-1").unwrap();
        app.press("id:wfo-row-triage").unwrap();
        app.press("id:wfo-inspector-edit").unwrap();
        edit(&mut app, "/meta/bruk/name", "Review backlog");
        app.press("id:wfe-header-save").unwrap();
        app.wait_for("text:/Saved .*not-the-id.yml/").unwrap();
        app.press("id:wfe-header-back").unwrap();
        assert_eq!(read(&file).metadata().name, "Review backlog");

        let valid = fs::read_to_string(&file).unwrap();
        fs::write(&file, valid.replace("type: issue", "type: pull_request")).unwrap();
        app.press("id:wfo-header-reload").unwrap();
        action(&mut app, "toggle-draft");
        app.wait_for("text:/Cannot publish.*Incoming/").unwrap();
        assert!(read(&file).metadata().draft);
        fs::write(&file, valid).unwrap();
        app.press("id:wfo-header-reload").unwrap();
        action(&mut app, "toggle-draft");
        app.wait_for("text:/Published .*Still switched off/")
            .unwrap();
        assert!(!app.screen().enabled("id:wfo-inspector-run").unwrap());
        assert!(!read(&file).metadata().draft);
    }
    let mut app = overview(&db_path);
    app.wait_for("id:wfo-row-triage-off").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("Off · waiting").unwrap();
    assert_eq!(
        db.load_project_settings(1)
            .unwrap()
            .unwrap()
            .intakes
            .iter()
            .next()
            .unwrap()
            .assigned_workflow(),
        Some("triage")
    );
    assert_eq!(
        db.load_project_work_queue(1).unwrap().unwrap().items[0].workflow_name,
        "triage"
    );
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
}
