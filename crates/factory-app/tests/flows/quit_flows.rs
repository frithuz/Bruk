//! What quitting Bruk does to the work still going. Quitting stops every child process Bruk
//! started, which leaves other tests' runs alone because nextest runs each test in a process of its
//! own.

use std::time::Duration;

use tempfile::TempDir;

use crate::common::*;

/// Whether the process `pid` is still there.
fn running(pid: &str) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn quitting_leaves_the_run_interrupted_and_stops_what_its_step_started() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("runner-repo");
    // The step starts a process in the background that waits at a gate the test never opens. The
    // process holds a pipe open as long as it runs, so the test hears it end, and says its pid
    // itself once it holds that pipe: told sooner, the test could quit before the process opened
    // the pipe and then wait for an end it would never hear.
    let gate = Gate::new(temp.path().join("background.gate"));
    let (pid_pipe, gone_pipe) = (
        temp.path().join("background.pid"),
        temp.path().join("background.gone"),
    );
    let pid = read_fifo_in_background(&pid_pipe);
    let gone = read_fifo_in_background(&gone_pipe);

    std::fs::create_dir_all(repo_dir.join(".agents/bruk/workflows")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/bruk/workflows/long-check.yaml"),
        format!(
            r##"id: long-check
meta:
  bruk:
    name: Long Check
description: Runs a shell step that outlasts the test
initial: Wait
states:
  Wait:
    invoke:
      id: wait
      src: bruk.shell
      input:
        command: '/bin/sh -c ''echo $$ > {}; read _ < {}'' > {} & wait'
      onDone: {{target: done}}
  done: {{type: final}}
"##,
            pid_pipe.display(),
            gate.path().display(),
            gone_pipe.display()
        ),
    )
    .unwrap();

    let mut app = start_with_db(db_path.clone());
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "runner-repo").unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'runner-repo'").unwrap();

    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("Long Check").unwrap();
    app.press("id:wfo-row-long-check").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();

    // The step's command is running, with a process of its own in the background.
    let pid = pid
        .recv_timeout(Duration::from_secs(30))
        .expect("the shell step never started");
    let pid = pid.trim();
    assert!(running(pid));
    // The run's view shows the step running, as the quit saves it: the step's start comes to the
    // UI thread on its own, and can still be on its way.
    app.wait_for("id:wf-step-card-1 >> text:Running").unwrap();
    app.wait_until_idle().unwrap();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let runs = db.list_all_workflow_runs().unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.workflow_id, "long-check");
    let journal = db
        .workflow_journal(run.project_id, &run.id)
        .unwrap()
        .unwrap();
    assert_eq!(journal.issued().len(), 1);
    let request = journal.issued()[0].operation_id();

    // Quit interrupts the worker without fabricating a stopped outcome.
    drop(app);

    // What the step started went with Bruk, the background process included.
    gone.recv_timeout(Duration::from_secs(5))
        .expect("quitting left the step's background process running");

    // A second restart must discover the same request without relaunching it.
    for restart in 0..2 {
        let mut reopened = start_with_db(db_path.clone());
        reopened.wait_until_idle().unwrap();
        let saved = db.list_all_workflow_runs().unwrap();
        assert_eq!(saved.len(), 1);
        let current = &saved[0];
        assert_eq!(current.id, run.id);
        assert_eq!(current.run_number, 1);
        assert_eq!(current.status, factory_core::RunExecutionState::Interrupted);
        assert!(current.finished_at.is_none());
        assert_eq!(current.view.execution_state, current.status);
        let journal = db
            .workflow_journal(run.project_id, &run.id)
            .unwrap()
            .unwrap();
        assert_eq!(journal.issued()[0].operation_id(), request);
        assert!(
            !saved_run_history(&db_path, &run.id)
                .iter()
                .any(|(_, _, event)| matches!(
                    event,
                    factory_core::RunnerEvent::RunFinished { .. }
                ))
        );
        reopened.press("id:sidebar-inbox-btn").unwrap();
        reopened.wait_for("id:inbox-held-open-run").unwrap();
        reopened.press("id:inbox-held-open-run").unwrap();
        reopened.wait_for("id:wf-recovery-check").unwrap();
        if restart == 1 {
            reopened.press("id:wf-recovery-check").unwrap();
            reopened.wait_for(&format!("Wait/wait · bruk.shell · bruk.shell · target {} · attempt {} · Outcome unknown", journal.issued()[0].destination.target_hint(),journal.issued()[0].work.attempt)).unwrap();
            let checked = db
                .workflow_journal(run.project_id, &run.id)
                .unwrap()
                .unwrap();
            assert_eq!(checked.issued().len(), 1);
            assert_eq!(checked.issued()[0].operation_id(), request);
            assert!(checked.issued()[0].uncertain());
            reopened.press("id:wf-recovery-stop").unwrap();
            reopened
                .wait_for("id:wf-run-state-pill >> text:Stopped")
                .unwrap();
        }
        drop(reopened);
    }
    let mut reopened = start_with_db(db_path.clone());
    reopened.wait_until_idle().unwrap();
    let saved = db.list_all_workflow_runs().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].status, factory_core::RunExecutionState::Stopped);
}

/// Bruk quits with its main window, whatever other window is open: it doesn't stay in the Dock or
/// the menu bar without one.
#[test]
fn closing_the_main_window_quits_whatever_else_is_open() {
    let temp = TempDir::new().unwrap();
    let start = |name: &str| start_with_db(temp.path().join(name));

    // The close button, with the main window the only one.
    let mut app = start("close-button.db");
    assert!(!app.quit());
    app.press_window_close("main").unwrap();
    assert!(app.window_state("main").unwrap().is_none());
    assert!(app.quit());

    // File › Close Window (⌘W) closes the main window once it's the one in front.
    let mut app = start("close-item.db");
    app.press_key("mod+w").unwrap();
    assert!(app.quit());

    // Preferences closes with the main window, and doesn't keep Bruk open.
    let mut app = start("preferences.db");
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    app.press_window_close("main").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());
    assert!(app.quit());

    // Licenses does too.
    let mut app = start("licenses.db");
    app.press_key("mod+k").unwrap();
    app.wait_for("Licenses…").unwrap();
    app.press("id:palette-licenses").unwrap();
    app.wait_for("id:licenses-row-fonts").unwrap();
    app.press_window_close("main").unwrap();
    assert!(app.window_state("licenses").unwrap().is_none());
    assert!(app.quit());
}

#[test]
fn closing_another_window_leaves_bruk_open() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    app.press_key("mod+w").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    app.press_window_close("preferences").unwrap();

    assert!(app.window_state("main").unwrap().is_some());
    assert!(!app.quit());
}
