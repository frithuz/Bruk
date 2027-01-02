//! Pause, resume and restart through the same controls shipped in Bruk.

mod project_archive;
mod project_removal;

use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

#[test]
fn run_view_pauses_and_resumes_from_the_header_run_menu_and_command_palette() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    assert!(
        app.screen()
            .matches("id:run-footer-summary >> text:Running")
            .unwrap()
    );

    // The header's Pause and Resume.
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("Paused").unwrap();
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("id:run-footer-summary >> text:Running")
        .unwrap();

    // Run › Pause (⌘.).
    app.press_key("mod+.").unwrap();
    app.wait_for("Paused").unwrap();

    // The command palette's Resume Run.
    app.press("id:wf-header-search").unwrap();
    app.type_text("label:Search commands", "resume run")
        .unwrap();
    app.wait_for("Resume Run").unwrap();
    app.press("id:palette-pause").unwrap();
    app.wait_for("id:run-footer-summary >> text:Running")
        .unwrap();
}

#[test]
fn inbox_and_menu_bar_pause_and_resume_all_work() {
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
    let id;
    let calls = temp.path().join("calls");
    {
        let mut app = start_with_db(path.clone());
        launch(&mut app, 1);
        app.wait_for("id:rp-request >> nth=0 >> text:/Your review is needed/")
            .unwrap();
        app.poll_until("command starts", RUN_WAIT, |_| calls.exists())
            .unwrap();
        // Neither the command nor its parallel review has finished.
        // The run clock must move even with no new transcript entries.
        // The worker uses a real monotonic clock. Tick the manual
        // display clock once that second has actually elapsed.
        let start = std::time::Instant::now();
        let second = std::time::Duration::from_secs(1);
        app.poll_until("one second of work", RUN_WAIT, |_| {
            start.elapsed() >= second
        })
        .unwrap();
        app.fast_forward(second).unwrap();
        app.wait_for("id:run-footer-summary >> text:/^Elapsed .*[1-9]/")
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
    let saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    assert!(
        app.screen()
            .shows(&format!("Elapsed {}", saved.view.total_elapsed))
    );
    app.press_key("mod+.").unwrap();
    app.wait_for("Needs approval").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), id);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "started\nend\n");
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
}

#[test]
fn review_local_files_by_keyboard_in_the_run_and_inbox_after_restart() {
    use factory_core::{BrukHome, ProjectDatabase, RunExecutionState as State};
    use std::fs;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let home = BrukHome::with_database_path(&path);
    let repo = temp.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    fs::write(
        defs.join("release.yaml"),
        r#"id: release
meta: {bruk: {name: Release}}
context: {round: 0}
initial: Draft
states:
  Draft:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: draft
      src: bruk.shell
      input:
        command: |
          echo "Private plan $ROUND" > "$BRUK_OUTPUT_DIR/plan"
          printf '\000\377' > "$BRUK_OUTPUT_DIR/raw"
        env: {ROUND: "{{ context.round }}"}
        artifacts:
          outputs:
            plan: {path: plan, media_type: text/markdown}
            raw: {path: raw, media_type: application/octet-stream}
      onDone: {target: Review}
  Review:
    invoke:
      id: review
      src: bruk.gate
      input:
        prompt: Check the plan
        artifacts:
          inputs:
            plan: {from: steps.draft.artifacts.plan, media_type: text/markdown}
            raw: {from: steps.draft.artifacts.raw, media_type: application/octet-stream}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: Draft
        - target: done
  done: {type: final}
"#,
    )
    .unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("project", &repo, "main", "").unwrap();
    let run;
    {
        let mut app = start_with_db(path.clone());
        launch(&mut app, 1);
        app.wait_for("id:wf-approve-gate-btn").unwrap();
        app.wait_for("For review · Required · plan").unwrap();
        let preview = "role:button[Preview plan · v1]";
        app.wait_for(preview).unwrap();
        app.tab_to(preview);
        app.press_key("space").unwrap();
        app.wait_for("text:/Private plan 1/").unwrap();
        app.assert_focus_after("tab", "role:button[Save a copy of plan · v1]");
        let copy = temp.path().join("copy.txt");
        app.on_save_dialog(Some(copy.clone())).unwrap();
        app.press_key("enter").unwrap();
        app.wait_for("Saved a verified copy.").unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"Private plan 1\n");
        app.wait_for("Verified · Binary file · No preview").unwrap();
        assert!(!app.screen().matches("id:wf-artifact-1-preview").unwrap());
        app.press_key("mod+i").unwrap();
        app.wait_for("id:inbox-artifact-0-preview").unwrap();
        app.press("id:inbox-request-changes").unwrap();
        // Both reviews use the same label. Wait for the second
        // draft before looking for its review.
        app.wait_for("id:rp-activity >> text:2 tool calls").unwrap();
        app.wait_for("id:rp-request >> nth=0 >> text:/Your review is needed/")
            .unwrap();
        app.press("id:rp-request >> nth=0").unwrap();
        app.wait_for("role:button[Preview plan · v2]").unwrap();
        app.wait_for("id:wf-artifact-0-compare").unwrap();
        app.press_key("mod+.").unwrap();
        run = wait_for_run_saved(&mut app, 1, State::Paused);
    }
    let versions = db.artifact_versions(project.id, &run).unwrap();
    let plan = versions.iter().rev().find(|v| v.name == "plan").unwrap();
    let file = home.artifacts_dir().join(&plan.version_id);
    let gate = db
        .artifact_attempts(project.id, &run)
        .unwrap()
        .pop()
        .unwrap()
        .review
        .unwrap();
    let mut app = start_with_db(path.clone());
    app.press_key("mod+i").unwrap();
    app.press(&format!("id:inbox-row-{}", gate.gate_id))
        .unwrap();
    let compare = "role:button[Compare plan · v2 with previous version]";
    app.wait_for(compare).unwrap();
    app.tab_to("role:button[Preview plan · v2]");
    app.assert_focus_after("tab", compare);
    app.press_key("enter").unwrap();
    app.wait_for("text:/-Private plan 1/").unwrap();
    app.wait_for("text:/\\+Private plan 2/").unwrap();
    fs::remove_file(&file).unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for("id:review-feedback >> text:/required file could not be verified/")
        .unwrap();
    app.wait_for("File missing").unwrap();
    assert!(app.screen().matches("id:inbox-approve-review").unwrap());
    assert!(
        db.workflow_journal(project.id, &run)
            .unwrap()
            .unwrap()
            .checkpoint()
            .host()
            .gate_answers
            .is_empty()
    );
    fs::write(&file, b"Private plan 2\n").unwrap();
    app.press("id:inbox-artifact-refresh").unwrap();
    app.wait_for(compare).unwrap();
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-release").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.wait_for("id:wf-header-pause").unwrap();
    app.press_key("mod+.").unwrap();
    app.wait_until("same review dispatched", RUN_WAIT, |_| {
        db.workflow_journal(project.id, &run)
            .unwrap()
            .unwrap()
            .issued()
            .iter()
            .any(|request| gate.gate_id.ends_with(&request.work.attempt))
    })
    .unwrap();
    // Let the resumed review finish verifying the files before corrupting
    // one. The press should exercise the second check at approval time.
    let ready = |screen: &nsh_testing::Screen| {
        screen.matches("id:wf-artifact-0-compare").unwrap_or(false)
            && screen.enabled("id:wf-approve-gate-btn").unwrap_or(false)
    };
    app.wait_until_idle().unwrap();
    app.wait_until("resumed approval", RUN_WAIT, ready).unwrap();
    fs::write(&file, b"Private plan X\n").unwrap();
    app.press_now("id:wf-approve-gate-btn").unwrap();
    app.wait_for("Cannot verify artifact").unwrap();
    fs::write(&file, b"Private plan 2\n").unwrap();
    app.press("id:wf-artifact-refresh").unwrap();
    app.wait_until("restored plan", RUN_WAIT, ready).unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), run);
    drop(app);
    let _ = fs::remove_dir_all(home.run_dir(&run));
    let mut app = start_with_db(path);
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-release").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.press_key("mod+2").unwrap();
    app.press("id:rp-route-stop-1").unwrap();
    app.press("id:rp-try-0").unwrap();
    app.wait_for("Changes requested · Required · plan").unwrap();
    app.press("id:wf-artifact-0-preview").unwrap();
    app.wait_for("text:/Private plan 1/").unwrap();
    app.press("id:rp-try-1").unwrap();
    app.wait_for("Approved · Required · plan").unwrap();
    app.press("id:wf-artifact-0-preview").unwrap();
    app.wait_for("text:/Private plan 2/").unwrap();
    let finished = db
        .get_workflow_run_by_id(&run)
        .unwrap()
        .unwrap()
        .finished_at
        .unwrap();
    assert_eq!(db.sweep_artifacts(finished + 90 * 86_400).unwrap(), 4);
    app.press("id:wf-artifact-refresh").unwrap();
    app.wait_for("Local file expired").unwrap();
    app.wait_for("Approved · Required · plan").unwrap();
    app.wait_for(&format!("SHA-256 {}", plan.sha256)).unwrap();
    assert!(!app.screen().matches("id:wf-artifact-0-preview").unwrap());
    assert_eq!(
        fs::read(temp.path().join("copy.txt")).unwrap(),
        b"Private plan 1\n"
    );
}

fn run_with_report(
    temp: &TempDir,
) -> (
    App,
    factory_core::ProjectDatabase,
    String,
    std::path::PathBuf,
) {
    use factory_core::{BrukHome, ProjectDatabase, RunExecutionState as State};
    use std::fs;
    let path = temp.path().join("bruk.db");
    let home = BrukHome::with_database_path(&path);
    let repo = temp.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    fs::write(
        defs.join("release.yaml"),
        r#"id: release
meta: {bruk: {name: Release}}
initial: Report
states:
  Report:
    invoke:
      id: report
      src: bruk.shell
      input:
        command: 'printf pass > "$BRUK_OUTPUT_DIR/report"; printf checked'
        artifacts: {outputs: {report: {path: report, media_type: text/plain}}}
      onDone: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("project", &repo, "main", "").unwrap();
    let mut app = start_with_db(path.clone());
    launch(&mut app, 1);
    let id = wait_for_run_saved(&mut app, 1, State::Succeeded);
    let version = db.artifact_versions(1, &id).unwrap().pop().unwrap();
    let file = home.artifacts_dir().join(&version.version_id);
    (app, db, id, file)
}

#[test]
fn startup_expires_artifacts_even_when_the_run_folder_is_already_gone() {
    use factory_core::BrukHome;
    let temp = TempDir::new().unwrap();
    let (app, db, id, file) = run_with_report(&temp);
    drop(app);
    let home = BrukHome::at(temp.path());
    std::fs::remove_dir_all(home.run_dir(&id)).unwrap();
    let mut saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    saved.finished_at = Some(saved.finished_at.unwrap() - 91 * 86_400);
    db.save_workflow_run(&saved).unwrap();
    let mut app = start_with_db(home.database_path().to_owned());
    app.wait_until_idle().unwrap();
    assert!(!file.exists());
    assert!(
        db.artifact_versions(1, &id).unwrap()[0]
            .expired_at
            .is_some()
    );
}

#[test]
fn artifact_cleanup_previews_the_open_profile_and_rechecks_settings() {
    let temp = TempDir::new().unwrap();
    let (mut app, db, id, file) = run_with_report(&temp);
    let mut saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    saved.finished_at = Some(saved.finished_at.unwrap() - 5 * 86_400);
    db.save_workflow_run(&saved).unwrap();
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    let days = "role:spinbutton[Artifact retention in days]";
    app.wait_for("4 bytes · 1 local version · 0 missing")
        .unwrap();
    assert_eq!(app.screen().input_text(days).unwrap(), Some("90"));
    app.press("role:switch[Keep artifacts forever]").unwrap();
    assert!(
        db.load_preferences()
            .unwrap()
            .unwrap()
            .advanced
            .artifact_retention
            .keep_forever
    );
    app.press("id:prefs-reset-defaults").unwrap();
    app.wait_for(days).unwrap();
    assert!(file.exists());
    app.clear(days).unwrap();
    app.type_text(days, "2").unwrap();
    app.wait_for("1 version · 4 bytes to free").unwrap();
    app.wait_for(&format!(
        "text:/{}/",
        file.file_name().unwrap().to_str().unwrap()
    ))
    .unwrap();
    let cleanup = "id:prefs-artifacts-clean";
    app.open_alert(cleanup);
    app.choose_alert("Cancel");
    assert!(file.exists());
    app.open_alert(cleanup);
    app.choose_alert("Delete Files");
    app.wait_for("0 bytes · 0 local versions · 0 missing")
        .unwrap();
    assert!(!file.exists());
    assert!(
        db.artifact_versions(1, &id).unwrap()[0]
            .expired_at
            .is_some()
    );
    assert_eq!(
        db.load_preferences()
            .unwrap()
            .unwrap()
            .advanced
            .log_retention_days,
        30
    );
}

#[test]
fn a_missing_file_on_resume_closes_the_unavailable_review_and_takes_on_error() {
    use factory_core::{BrukHome, ProjectDatabase, RunExecutionState as State};
    use std::fs;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let repo = temp.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    fs::write(
        defs.join("release.yaml"),
        r#"id: release
meta: {bruk: {name: Release}}
initial: Draft
states:
  Draft:
    invoke:
      id: draft
      src: bruk.shell
      input:
        command: 'echo review > "$BRUK_OUTPUT_DIR/plan"'
        artifacts: {outputs: {plan: {path: plan, media_type: text/plain}}}
      onDone: {target: Review}
  Review:
    invoke:
      id: review
      src: bruk.gate
      input:
        artifacts: {inputs: {plan: {from: steps.draft.artifacts.plan, media_type: text/plain}}}
      onDone: {target: unexpected}
      onError: {target: done}
  unexpected: {invoke: {id: failed, src: bruk.fail, input: {message: Unexpected approval}}}
  done: {type: final}
"#,
    )
    .unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("project", &repo, "main", "").unwrap();
    let mut app = start_with_db(path.clone());
    launch(&mut app, 1);
    app.wait_for("For review · Required · plan").unwrap();
    app.press_key("mod+.").unwrap();
    let run = wait_for_run_saved(&mut app, 1, State::Paused);
    let version = db
        .artifact_versions(project.id, &run)
        .unwrap()
        .pop()
        .unwrap();
    fs::remove_file(
        BrukHome::with_database_path(&path)
            .artifacts_dir()
            .join(version.version_id),
    )
    .unwrap();
    app.press_key("mod+.").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), run);
    app.press_key("mod+2").unwrap();
    app.press("id:rp-route-stop-1").unwrap();
    app.wait_for("File missing").unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log-entry >> text:/Required artifact input is missing/")
        .unwrap();
    app.press_key("mod+i").unwrap();
    assert!(!app.screen().matches("id:inbox-approve-review").unwrap());
}

#[test]
fn offline_export_selects_two_runs_and_verifies_after_project_removal() {
    use factory_core::RunExecutionState;
    use factory_types::ChildCommand;
    use std::{env, fs, os::unix::fs::PermissionsExt, process, time::Duration};

    // Run the standalone verifier's entry point in a fresh, trusted process.
    const CHILD: &str = "BRUK_TEST_VERIFY_EXPORT";
    if let Some(folder) = env::var_os(CHILD) {
        process::exit(factory_verify::run(std::iter::once(folder)));
    }
    let temp = TempDir::new().unwrap();
    let (mut app, db, first, original) = run_with_report(&temp);
    launch(&mut app, 1);
    let second = wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    let destination = TempDir::new().unwrap();
    let folder = destination.path();
    app.press_key("mod+2").unwrap();
    app.press("id:rp-route-stop-0").unwrap();
    app.wait_for("id:wf-artifact-export").unwrap();
    app.press("id:wf-artifact-export").unwrap();
    app.wait_for("Run #1 · report · v1").unwrap();
    app.wait_for("Run #2 · report · v1").unwrap();
    app.press("id:artifact-select-0").unwrap();
    app.press("id:artifact-select-1").unwrap();
    app.press("id:artifact-export-preview").unwrap();
    app.wait_for("2 runs · 2 versions · 0 files · 0 bytes · 2 omitted")
        .unwrap();
    app.on_open_dialog(vec![]).unwrap();
    app.press("id:artifact-export-save").unwrap();
    app.wait_for("Export canceled.").unwrap();
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    app.press("id:artifact-export-back").unwrap();
    app.press("id:artifact-export-contents").unwrap();
    app.press("id:artifact-export-preview").unwrap();
    app.wait_for("2 runs · 2 versions · 2 files · 8 bytes · 0 omitted")
        .unwrap();
    app.press("id:artifact-export-record-0").unwrap();
    app.wait_for("text:/manifest_version/").unwrap();
    app.press("id:artifact-export-text-0").unwrap();
    app.wait_for("text:/pass/").unwrap();
    app.on_open_dialog(vec![folder.to_owned()]).unwrap();
    app.press("id:artifact-export-save").unwrap();
    app.wait_for("text:/Saved bruk-artifacts-/").unwrap();
    drop(app);
    let package = fs::read_dir(folder)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let contents = fs::read_to_string(package.join("manifest.jsonl")).unwrap();
    assert!(!contents.contains("report") && !contents.contains("pass"));
    let records = contents
        .lines()
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 2);
    assert_ne!(records[0]["file"], records[1]["file"]);
    assert_eq!(records[0]["project_ref"], records[1]["project_ref"]);
    for (row, run) in records.iter().zip([&second, &first]) {
        let v = db.artifact_versions(1, run).unwrap().pop().unwrap();
        assert_eq!(row["version_id"], v.version_id);
        assert_eq!(row["attempt_ref"], v.attempt);
        assert_eq!(row["run_ref"], *run);
        assert_eq!(row["sha256"], v.sha256);
        assert_eq!(row["file"], format!("{}.bin", v.version_id));
    }
    assert!(db.delete_project(1).unwrap());
    assert!(!original.exists());
    drop(db);
    let legacy = package.join("verify.py");
    assert!(!legacy.exists());
    assert_eq!(fs::read_dir(&package).unwrap().count(), 4);
    let marker = folder.join("legacy-script-ran");
    let check = |error: Option<&str>| {
        let output = ChildCommand::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "pause_flows::offline_export_selects_two_runs_and_verifies_after_project_removal",
                "--nocapture",
            ])
            .current_dir(folder)
            .env_clear()
            .env("PATH", folder)
            .env(CHILD, &package)
            .env("BRUK_TEST_SCRIPT_MARKER", &marker)
            .timeout(Duration::from_secs(10))
            .run()
            .unwrap();
        assert!(!marker.exists(), "executed the package's verifier");
        assert!(!output.output_incomplete);
        assert_eq!(
            output.status.code(),
            Some(i32::from(error.is_some())),
            "{}\n{}",
            output.stdout_text(),
            output.stderr_text()
        );
        if let Some(reason) = error {
            assert_eq!(
                output.stderr_text(),
                format!("Verification failed. {reason}\n")
            );
            assert!(!output.stdout_text().contains("Verified"));
        } else {
            assert!(output.stderr.is_empty());
            assert!(
                output
                    .stdout_text()
                    .ends_with("Verified 2 files · 0 omitted\n")
            );
        }
    };
    check(None);
    fs::write(&legacy, "#!/bin/sh\n: > \"$BRUK_TEST_SCRIPT_MARKER\"\n").unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();
    check(None);
    let name = records[0]["file"].as_str().unwrap();
    let copy = package.join(name);
    fs::remove_file(&copy).unwrap();
    check(Some(&format!("missing or unreadable {name}")));
    #[cfg(unix)]
    {
        let other = package.join(records[1]["file"].as_str().unwrap());
        std::os::unix::fs::symlink(&other, &copy).unwrap();
        check(Some("package contains a link or non-regular file"));
        fs::remove_file(&copy).unwrap();
    }
    fs::write(&copy, b"fail").unwrap();
    check(Some(&format!("modified file {name}")));
    fs::write(&copy, b"pass").unwrap();
    check(None);
    let manifest = package.join("manifest.jsonl");
    fs::remove_file(&manifest).unwrap();
    fs::write(&manifest, format!("{}\n", records[0])).unwrap();
    check(Some("manifest digest mismatch"));
    fs::write(&manifest, contents).unwrap();
    check(None);
    fs::remove_file(package.join("COMPLETE")).unwrap();
    check(Some("incomplete package"));
}

#[test]
fn tool_output_expires_on_startup_during_a_session_and_after_changing_log_retention() {
    use factory_workflows::output::State;
    for trigger in ["launch", "timer", "setting"] {
        let temp = TempDir::new().unwrap();
        let (mut app, db, id, artifact) = run_with_report(&temp);
        let mut saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
        let entry = saved
            .view
            .steps
            .iter()
            .flat_map(|step| step.transcript.iter())
            .find_map(|e| match e {
                factory_workflows::StepTranscriptEntry::ToolCall { .. } => e.id(),
                _ => None,
            })
            .unwrap();
        let state = || db.tool_output(1, &id, entry, None).state;
        assert_eq!(state(), State::Complete);
        let days = if trigger == "setting" { 7 } else { 30 };
        saved.finished_at = Some(saved.finished_at.unwrap() - (days + 1) * 86_400);
        db.save_workflow_run(&saved).unwrap();
        match trigger {
            "launch" => {
                drop(app);
                app = start_with_db(temp.path().join("bruk.db"));
            }
            "timer" => app.wait(std::time::Duration::from_secs(3601)).unwrap(),
            _ => {
                app.press_key("mod+,").unwrap();
                app.press("id:prefs-tab-advanced").unwrap();
                let input = "role:spinbutton[Log retention in days]";
                app.wait_for(input).unwrap();
                app.clear(input).unwrap();
                app.type_text(input, "7").unwrap();
            }
        }
        app.wait_until_idle().unwrap();
        assert_eq!(state(), State::Expired { days: days as u32 }, "{trigger}");
        assert!(artifact.exists());
        assert_eq!(
            db.get_workflow_run_by_id(&id).unwrap().unwrap().view,
            saved.view
        );
    }
}

#[test]
fn manual_output_cleanup_confirms_the_current_runs_and_exact_bytes_only() {
    use factory_workflows::{RunExecutionState, StepTranscriptEntry, output::State};
    let temp = TempDir::new().unwrap();
    let (mut app, db, id, artifact) = run_with_report(&temp);
    let mut saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let entry = saved
        .view
        .steps
        .iter()
        .flat_map(|step| step.transcript.iter())
        .find_map(|e| match e {
            StepTranscriptEntry::ToolCall { .. } => e.id(),
            _ => None,
        })
        .unwrap();
    let bytes = db.tool_output_usage().unwrap().savings();
    assert!(bytes > 0);
    let summary = format!("1 run · {bytes} bytes to free");
    let state = || db.tool_output(1, &id, entry, None).state;
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for(&summary).unwrap();
    app.wait_for(&format!("project #1 · Release · {bytes} bytes"))
        .unwrap();
    let clean = "id:prefs-output-clean";
    app.open_alert(clean);
    app.choose_alert("Cancel");
    assert_eq!(state(), State::Complete);
    app.open_alert(clean);
    saved.status = RunExecutionState::Running;
    db.save_workflow_run(&saved).unwrap();
    app.choose_alert("Remove Output");
    app.wait_for("The runs or their output changed. Review the refreshed list and try again.")
        .unwrap();
    assert_eq!(state(), State::Complete);
    app.wait_until_idle().unwrap();
    saved.status = RunExecutionState::Succeeded;
    db.save_workflow_run(&saved).unwrap();
    app.press("id:prefs-output-refresh").unwrap();
    app.wait_for(&summary).unwrap();
    app.open_alert(clean);
    app.choose_alert("Remove Output");
    app.wait_for(&format!("Freed {bytes} bytes of stored output."))
        .unwrap();
    assert_eq!(db.tool_output_usage().unwrap().bytes, 0);
    assert!(matches!(state(),State::Removed{at} if at>0));
    assert!(artifact.exists());
    assert_eq!(
        db.get_workflow_run_by_id(&id).unwrap().unwrap().view,
        saved.view
    );
}

#[test]
fn storage_pause_links_to_advanced_and_recovers_the_pending_output() {
    use factory_workflows::RunExecutionState;
    use std::fs;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let repo = temp.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    fs::write(
        defs.join("release.yaml"),
        r#"id: release
meta: {bruk: {name: Release}}
initial: Report
states:
  Report:
    invoke:
      id: report
      src: bruk.shell
      input: {command: 'printf checked'}
      onDone: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    let db = factory_core::ProjectDatabase::open(&path).unwrap();
    db.register_project("project", &repo, "main", "").unwrap();
    let output = temp.path().join("tool-output");
    fs::write(&output, "unavailable").unwrap();
    let mut app = start_with_db(path);
    launch(&mut app, 1);
    let id = wait_for_run_saved(&mut app, 1, RunExecutionState::Paused);
    let paused = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let entry = paused.view.facts.storage.unwrap().entry;
    app.wait_for("id:wf-output-cleanup").unwrap();
    let footer_warns = app
        .screen()
        .matches("id:run-footer-summary >> text:Unsaved output may be lost if you quit.")
        .unwrap();

    // This run was already paused before the profile pause. Its
    // buffered output still depends on the current process.
    app.press_key("mod+i").unwrap();
    app.press("id:inbox-pause-all").unwrap();
    app.wait_for("Resume All Work").unwrap();
    let profile_warns = app
        .screen()
        .shows("Work is paused. Unsaved output may be lost if you quit.");
    assert!(
        footer_warns && profile_warns,
        "footer warns {footer_warns}, profile warns {profile_warns}, says safe to quit {}",
        app.screen()
            .shows("Paused · progress saved. Safe to quit Bruk.")
    );
    app.press("id:inbox-pause-all").unwrap();
    app.wait_for("Pause All Work").unwrap();
    app.press("id:sidebar-run-history-1").unwrap();
    app.press("id:runs-row-1").unwrap();
    app.wait_for("id:wf-output-cleanup").unwrap();
    assert_eq!(
        db.get_workflow_run_by_id(&id).unwrap().unwrap().status,
        RunExecutionState::Paused
    );
    fs::remove_file(&output).unwrap();
    app.wait_for("id:wf-output-cleanup").unwrap();
    app.press("id:wf-output-cleanup").unwrap();
    app.wait_for("id:prefs-output-refresh").unwrap();
    assert!(!app.screen().matches("id:prefs-output-clean").unwrap());
    app.press_key("mod+w").unwrap();
    app.press("id:wf-header-pause").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let page = db.tool_output(1, &id, entry, None);
    assert_eq!(page.state, factory_workflows::output::State::Complete);
    assert!(page.parts.iter().any(|p| p.text == "checked"));
}

#[test]
fn deleting_the_open_run_keeps_the_worktree_and_removes_results_and_local_artifacts() {
    use std::fs;
    let temp = TempDir::new().unwrap();
    let (mut app, db, id, artifact) = run_with_report(&temp);
    let saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let dir = factory_core::BrukHome::at(temp.path()).run_dir(&id);
    let tree = dir.join("worktree");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("mine"), "uncommitted").unwrap();
    fs::write(dir.join("scratch"), "private").unwrap();
    assert!(db.tool_output_usage().unwrap().bytes > 0);
    assert!(!db.list_run_events(&id).unwrap().is_empty());
    app.press("id:sidebar-run-history-1").unwrap();
    let delete = "id:runs-row-1-delete";
    app.open_alert(delete);
    app.choose_alert("Cancel");
    assert!(artifact.exists());
    assert_eq!(db.get_workflow_run_by_id(&id).unwrap(), Some(saved));
    app.open_alert(delete);
    app.choose_alert("Delete Run");
    app.wait_for("id:runs-empty").unwrap();
    app.wait_until_idle().unwrap();
    assert!(db.get_workflow_run_by_id(&id).unwrap().is_none());
    assert!(!artifact.exists());
    assert_eq!(db.tool_output_usage().unwrap().bytes, 0);
    assert!(db.list_run_events(&id).unwrap().is_empty());
    assert!(db.workflow_journal(1, &id).unwrap().is_none());
    assert!(db.artifact_versions(1, &id).unwrap().is_empty());
    assert!(!dir.join("scratch").exists());
    assert_eq!(
        fs::read_to_string(tree.join("mine")).unwrap(),
        "uncommitted"
    );
    drop(app);
    let mut app = start_with_db(temp.path().join("bruk.db"));
    launch(&mut app, 1);
    let next = wait_for_run_saved(&mut app, 2, factory_workflows::RunExecutionState::Succeeded);
    assert_ne!(next, id);
    assert!(db.get_workflow_run_by_id(&id).unwrap().is_none());
}
