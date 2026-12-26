//! Crossing both process boundaries: the provider dies after posting, then
//! the window closes and a new app recovers the original work from disk.
use super::*;
use factory_core::{ProjectDatabase, RunExecutionState};
use factory_workflow_runtime::execution::VisitResult;

const CHILD: &str = "BRUK_NATIVE_RECEIPT_CHILD";
const CHECK: &str = "id:wf-recovery-check";
const CONTINUE: &str = "id:wf-recovery-continue";

fn log(home: &Path, name: &str) -> Vec<Value> {
    fs::read_to_string(home.join("modules").join(name))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn commenting_module(home: &Path) -> App {
    use factory_config::ProjectSettings;
    use factory_types::{IssueSourceKind, ProjectIntake, WorkKind};

    let repo = home.join("alpha");
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(
        workflows.join("notify.yaml"),
        r#"id: notify
meta: {bruk: {name: Notify, inputs: {item: {type: issue, required: true}}}}
initial: post
states:
  post:
    invoke:
      id: post
      src: bruk.comment
      input: {body: Ready}
      onDone: {target: done}
      onError: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    let db = ProjectDatabase::open(home.join("factory.db")).unwrap();
    let project = db.register_project("alpha", &repo, "main", "").unwrap();
    let mut settings = ProjectSettings::empty("alpha", repo.to_str().unwrap(), "main");
    settings.sources = Default::default();
    settings.set_issue_source(IssueSourceKind::Module("notes".into()));
    let mut intake = ProjectIntake::new(
        "Notes",
        settings.sources.first().unwrap().id.clone(),
        WorkKind::Issue,
    );
    intake.workflow_name = Some("notify".into());
    settings.auto_start_matching_work = true;
    settings.intakes.add(intake).unwrap();
    db.save_project_settings(project.id, &settings).unwrap();
    drop(db);

    install_tracker(home, true)
}

fn dispatch_and_restart(home: &Path, kind: &str) {
    let mut app = if kind == "step" {
        posting_module_with_verifier(home, true)
    } else {
        commenting_module(home)
    };
    fs::write(home.join("modules/lose-reply"), "").unwrap();
    if kind == "step" {
        post(&mut app);
    } else {
        app.press("id:sidebar-work-queue-1").unwrap();
        app.wait_for_within("id:wq-header-sync", WAIT).unwrap();
        app.press("id:wq-header-sync").unwrap();
    }
    app.poll_until("automatic module restart", WAIT, |_| {
        log(home, "activations").len() >= 2
    })
    .unwrap();
    app.wait_until_idle().unwrap();
    let db = ProjectDatabase::open(home.join("factory.db")).unwrap();
    let runs = db.list_all_workflow_runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunExecutionState::Interrupted);
    assert_eq!(log(home, "activations"), [json!(kind), json!(kind)]);
    assert_eq!(log(home, "posts").len(), 1);
    assert!(log(home, "lookups").is_empty());
}

fn reopen(home: &Path) -> App {
    // Isolated tests suppress automatic discovery. Use the same Rescan a
    // user can trigger on a fresh instance with an existing installation.
    let mut app = modules(home);
    app.press(RESCAN).unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-held-open-run", WAIT).unwrap();
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for_within(CHECK, WAIT).unwrap();
    app
}

#[test]
fn a_lost_reply_never_repeats_a_post_across_module_and_app_restarts() {
    if let Some(home) = std::env::var_os(CHILD) {
        let home = Path::new(&home);
        let kind = fs::read_to_string(home.join("kind")).unwrap();
        dispatch_and_restart(home, &kind);
        return;
    }
    for (kind, provider) in [("step", "post"), ("comment", "notes")] {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        fs::write(home.join("kind"), kind).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "module_packages_flows::verification::a_lost_reply_never_repeats_a_post_across_module_and_app_restarts",
                "--nocapture",
            ])
            .env(CHILD, home)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{kind}: {}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        let db = ProjectDatabase::open(home.join("factory.db")).unwrap();
        let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
        let original = db.workflow_journal(1, &run.id).unwrap().unwrap();
        assert_eq!(original.issued().len(), 1);
        assert!(original.issued()[0].uncertain());
        let op = original.issued()[0].operation_id();
        assert_eq!(log(home, "posts"), [json!(op)]);
        let mut app = reopen(home);
        assert_eq!(log(home, "activations").len(), 3);
        assert!(log(home, "lookups").is_empty());
        app.press(CHECK).unwrap();
        app.wait_for_within(CONTINUE, WAIT).unwrap();
        assert_eq!(
            log(home, "lookups"),
            [json!({"id":provider,"operation_id":op})]
        );
        app.press(CONTINUE).unwrap();
        assert_eq!(
            wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
            run.id
        );
        assert_eq!(log(home, "posts"), [json!(op)]);
        assert_eq!(log(home, "lookups").len(), 1);
        assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
        let saved = db.workflow_journal(1, &run.id).unwrap().unwrap();
        assert!(saved.issued().is_empty());
        let history = saved.checkpoint().state().snapshot.history();
        assert_eq!(history.len(), 1);
        let VisitResult::Completed(output) = &history[0].result else {
            panic!("the original post did not complete")
        };
        assert_eq!(output["output"], "Posted");
        if kind == "step" {
            assert_eq!(output["reference"], "r-1");
        }
    }
}

#[test]
fn an_incomplete_receipt_stays_uncertain_until_a_retry_is_confirmed() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    dispatch_and_restart(home, "step");

    // The receipt has the right ID but omits a step output. The lookup
    // must not fill in that output, or treat missing data as NeverExecuted.
    let receipt = home.join("modules/receipt");
    let mut proof: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let op: factory_module_api::verification::OperationId =
        serde_json::from_value(proof["operation_id"].clone()).unwrap();
    proof["outcome"]["Completed"]
        .as_object_mut()
        .unwrap()
        .remove("reference")
        .unwrap();
    fs::write(receipt, proof.to_string()).unwrap();
    fs::remove_file(home.join("modules/lose-reply")).unwrap();

    let mut app = reopen(home);
    app.press(CHECK).unwrap();
    let retry = format!("id:wf-recovery-retry-{op}");
    app.wait_for_within(&retry, WAIT).unwrap();
    assert!(app.screen().matches("id:wf-recovery-warning").unwrap());
    assert!(!app.screen().matches(CONTINUE).unwrap());
    app.open_alert(&retry);
    app.choose_alert("Cancel");
    app.wait_for(&retry).unwrap();
    assert_eq!(log(home, "posts"), [json!(op)]);
    app.open_alert(&retry);
    app.choose_alert("Confirm Retry");
    app.wait_for_within(CONTINUE, WAIT).unwrap();
    assert_eq!(log(home, "posts"), [json!(op)]);
    app.press(CONTINUE).unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let posts = log(home, "posts");
    assert_eq!(posts.len(), 2);
    assert_ne!(posts[0], posts[1]);
    assert_eq!(log(home, "attempts"), [json!(1), json!(2)]);
    assert_eq!(log(home, "lookups").len(), 1);
}

#[test]
fn a_missing_module_does_not_authorize_repeating_the_step() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    dispatch_and_restart(home, "step");
    fs::rename(
        home.join("modules/external/acme.notes"),
        home.join("removed"),
    )
    .unwrap();
    let mut app = start_with_db(home.join("factory.db"));
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-held-open-run", WAIT).unwrap();
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for_within(CHECK, WAIT).unwrap();
    app.press(CHECK).unwrap();
    app.wait_for_within("id:wf-recovery-error", WAIT).unwrap();
    assert!(!app.screen().matches(CONTINUE).unwrap());
    assert_eq!(log(home, "posts").len(), 1);
    assert!(log(home, "lookups").is_empty());
    let db = ProjectDatabase::open(home.join("factory.db")).unwrap();
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    assert_eq!(run.status, RunExecutionState::Interrupted);
    assert!(db.workflow_journal(1, &run.id).unwrap().unwrap().issued()[0].uncertain());
}

#[test]
fn replacing_a_step_cannot_reinterpret_a_receipt_using_new_output_ports() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    dispatch_and_restart(home, "step");

    // The replacement claims the same module and step IDs. Its receipt
    // matches the new version perfectly but not the dispatched step.
    let dir = home.join("modules/external/acme.notes");
    let edit = |path: std::path::PathBuf, change: fn(&mut Value)| {
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut value);
        fs::write(path, value.to_string()).unwrap();
    };
    edit(dir.join("module.json"), |p| {
        p["manifest"]["version"] = json!("1.3.0")
    });
    edit(dir.join("step.json"), |s| {
        s["descriptor"]["outputs"][0]["id"] = json!("ticket")
    });
    edit(home.join("modules/receipt"), |receipt| {
        let output = receipt["outcome"]["Completed"].as_object_mut().unwrap();
        let reference = output.remove("reference").unwrap();
        output.insert("ticket".into(), reference);
    });
    let mut app = reopen(home);
    app.press(CHECK).unwrap();
    app.wait_for_within("id:wf-recovery-warning", WAIT).unwrap();
    assert!(!app.screen().matches(CONTINUE).unwrap());
    assert!(log(home, "lookups").is_empty());
    assert_eq!(log(home, "posts").len(), 1);
}
