//! Headless Native Shell tests for run-pause. The override is process-wide.

mod common;

use factory_flags::Flag;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

#[test]
fn run_view_pauses_and_resumes_from_the_header_run_menu_and_command_palette() {
    factory_flags::testing::enable(Flag::RunPause);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    assert!(app.screen().shows("Running · step 3 of 5"));

    // The header's Pause and Resume.
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("Paused").unwrap();
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("Running · step 3 of 5").unwrap();

    // Run › Pause (⌘.).
    app.press_key("mod+.").unwrap();
    app.wait_for("Paused").unwrap();

    // The command palette's Resume Run.
    app.press("id:wf-header-search").unwrap();
    app.wait_for("Resume Run").unwrap();
    app.press("id:command-palette >> Resume Run").unwrap();
    app.wait_for("Running · step 3 of 5").unwrap();
}

#[test]
fn inbox_and_menu_bar_pause_and_resume_all_agents() {
    factory_flags::testing::enable(Flag::RunPause);
    let temp = TempDir::new().unwrap();

    {
        let mut app = start_with_demo_db(temp.path().join("demo.db"));
        app.press_key("mod+i").unwrap();
        app.wait_for("Blocking a run · oldest first").unwrap();
        assert!(app.screen().shows("Pause All Work"));
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Resume All Work").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pause All Work").unwrap();
    }

    let popover_db = temp.path().join("popover.db");
    enable_demo_mode_in_db(&popover_db);
    let mut app = start_menubar_popover(popover_db);
    app.wait_for("Waiting on you · 5").unwrap();
    assert!(app.screen().shows("3 agents working"));
    assert!(app.screen().shows("Pause All Work"));
    app.press("id:menubar-pause-agents").unwrap();
    app.wait_for("Paused · progress saved. Safe to quit Bruk.")
        .unwrap();
    assert!(app.screen().shows("Resume All Work"));
    app.press("id:menubar-pause-agents").unwrap();
    app.wait_for("3 agents working").unwrap();
}

fn launch(app: &mut App, project: u64) {
    app.press(&format!("id:sidebar-workflows-{project}"))
        .unwrap();
    app.wait_for("id:wfo-row-release").unwrap();
    app.press("id:wfo-row-release").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();
}

#[test]
fn pause_all_survives_restart_without_releasing_an_individual_pause() {
    use factory_core::{ProjectDatabase, RunExecutionState as State};
    use std::fs;
    factory_flags::testing::enable(Flag::RunPause);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    for name in ["first", "second"] {
        let root = temp.path().join(name);
        let defs = root.join(".agents/bruk/workflows");
        fs::create_dir_all(&defs).unwrap();
        fs::write(defs.join("release.yaml"), r#"id: release
meta: {bruk: {name: Release}}
initial: Review
states:
  Review:
    invoke: {id: review, src: bruk.gate, input: {prompt: May I proceed?}, onDone: {target: Save}}
  Save:
    invoke: {id: save, src: bruk.shell, input: {command: echo done >> calls}, onDone: {target: done}}
  done: {type: final}
"#).unwrap();
        db.register_project(name, &root, "main", "").unwrap();
    }
    let (one, two);
    {
        let mut app = start_with_db(path.clone());
        launch(&mut app, 1);
        app.wait_for("Review required").unwrap();
        app.press_key("mod+.").unwrap();
        one = wait_for_run_saved(&mut app, 1, State::Paused);
        app.press("id:sidebar-project-2").unwrap();
        launch(&mut app, 2);
        app.wait_for("Review required").unwrap();
        app.press_key("mod+i").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        two = wait_for_run_saved(&mut app, 1, State::Paused);
        assert_ne!(one, two);
        app.wait_for("Paused · progress saved. Safe to quit Bruk.")
            .unwrap();
    }
    let mut app = start_with_db(path);
    app.press_key("mod+i").unwrap();
    app.wait_for("Resume All Work").unwrap();
    let status = |id| db.get_workflow_run_by_id(id).unwrap().unwrap().status;
    assert_eq!(status(&one), State::Paused);
    assert_eq!(status(&two), State::Paused);
    app.press("id:inbox-pause-all").unwrap();
    app.wait_for("Review required").unwrap();
    app.press_key("mod+shift+.").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Stopped), two);
    assert_eq!(status(&one), State::Paused);
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 2);
}

#[test]
fn a_parallel_result_and_a_gate_survive_the_same_pause_and_restart() {
    use factory_core::{ProjectDatabase, RunExecutionState as State};
    use std::fs;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let repo = temp.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    let yaml = r#"id: release
meta: {bruk: {name: Release}}
initial: Check
states:
  Check:
    type: parallel
    states:
      build:
        initial: Compile
        states:
          Compile:
            invoke:
              id: compile
              src: bruk.shell
              input:
                writes: true
                command: |
                  echo started >> 'ROOT/calls'
                  for i in $(seq 1 600); do test -e 'ROOT/release' && break; sleep 0.05; done
                  echo ready > built
                  echo product
              onDone: {target: done}
          done: {type: final}
      review:
        initial: Review
        states:
          Review:
            invoke:
              id: review
              src: bruk.gate
              timeout: 30s
              input: {prompt: May I proceed?}
              onDone: {target: done}
              onTimeout: {target: done}
          done: {type: final}
    onDone: {target: Finish}
  Finish:
    invoke: {id: finish, src: bruk.shell, input: {command: "echo end >> 'ROOT/calls'"}, onDone: {target: done}}
  done: {type: final}
"#.replace("ROOT", temp.path().to_str().unwrap());
    fs::write(defs.join("release.yaml"), &yaml).unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test User"],
        &["add", "."],
        &["commit", "--no-gpg-sign", "-m", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let project = db.register_project("project", &repo, "main", "").unwrap();
    factory_flags::testing::enable(Flag::RunPause);
    let id;
    let calls = temp.path().join("calls");
    {
        let mut app = start_with_db(path.clone());
        launch(&mut app, 1);
        app.wait_for("Needs approval").unwrap();
        app.wait_until("command starts", RUN_WAIT, |_| calls.exists())
            .unwrap();
        app.press_key_now("mod+.").unwrap();
        app.wait_for("Pausing").unwrap();
        assert!(!app.screen().shows("Resume Run"));
        fs::write(temp.path().join("release"), "").unwrap();
        id = wait_for_run_saved(&mut app, 1, State::Paused);
        app.wait_for("id:wf-header-pause").unwrap();
        assert_eq!(fs::read_to_string(&calls).unwrap(), "started\n");
    }
    let journal = db.workflow_journal(project.id, &id).unwrap().unwrap();
    assert!(journal.issued().is_empty());
    let remaining = || {
        let journal = db.workflow_journal(project.id, &id).unwrap().unwrap();
        let catalog = factory_workflows::definitions::BrukCatalog::builtin_only();
        let run = journal
            .checkpoint()
            .restore(&catalog.charts.registry)
            .unwrap()
            .execution;
        run.next_deadline().unwrap() - run.now()
    };
    let saved_time = remaining();
    assert!((1..=30_000).contains(&saved_time));
    let host = journal.checkpoint().host();
    assert_eq!(host.buffered.len(), 1);
    assert!(
        host.buffered[0]
            .1
            .as_ref()
            .unwrap()
            .to_string()
            .contains("product")
    );
    assert!(
        host.lane_copies
            .iter()
            .any(|lane| lane.dir.join("built").is_file())
    );
    fs::write(
        defs.join("release.yaml"),
        yaml.replace("echo end", "echo edited"),
    )
    .unwrap();
    let mut app = start_with_db(path);
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-release").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.wait_for("id:wf-header-pause").unwrap();
    assert_eq!(remaining(), saved_time);
    app.press_key("mod+.").unwrap();
    app.wait_for("Needs approval").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), id);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "started\nend\n");
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
}
