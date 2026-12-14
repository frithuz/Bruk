//! Crash after an agent receives its work, before it returns a result.
//! The parent exercises the real app and a second fake agent instance.
use super::*;
use std::fs;

const CHILD: &str = "BRUK_RECOVERY_AGENT_CHILD";

#[test]
fn an_uncertain_agent_needs_a_specific_retry_after_restart() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        fake.script(|turn| {
            fs::write(turn.working_dir.join("received"), "received").unwrap();
            std::process::exit(71);
        });
        let path = root.join("bruk.db");
        let repo = root.join("checkout");
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("review.yaml"),
            r#"id: review
meta: {bruk: {name: Review}}
initial: build
states:
  build:
    invoke:
      id: build
      src: bruk.shell
      input: {command: "echo started >> starts; echo built"}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.agent
      input: {provider: claude, prompt: "Review {{ steps.build.output }}"}
      onDone: {target: done}
  done: {type: final}
"#,
        )
        .unwrap();
        let mut app = start_with_claude(path.clone());
        wait_until(&mut app, "checking Claude at launch", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        link_project(&mut app, "checkout", &repo);
        start_run(&mut app, "review");
        app.wait_for("the fake agent must terminate this process")
            .unwrap();
        unreachable!();
    }

    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery::an_uncertain_agent_needs_a_specific_retry_after_restart",
            "--nocapture",
        ])
        .env(CHILD, root)
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(71),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(root.join("checkout/received").is_file());
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    let original = db
        .workflow_journal(run.project_id, &run.id)
        .unwrap()
        .unwrap();
    assert_eq!(original.issued().len(), 1);
    let request = original.issued()[0].operation_id();
    let mut app = start_with_db(path.clone());
    wait_until(&mut app, "checking Claude at restart", || {
        saved_check(&path) == Some(ready_as("me@example.com"))
    });
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("id:inbox-held-open-run").unwrap();
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for("id:wf-recovery-check").unwrap();
    app.press("id:wf-recovery-check").unwrap();
    app.wait_for("id:wf-recovery-warning").unwrap();
    assert!(fake.prompt_texts().is_empty());
    app.open_alert(&format!("id:wf-recovery-retry-{request}"));
    app.choose_alert("Confirm Retry");
    app.wait_for("id:wf-recovery-continue").unwrap();
    assert!(fake.prompt_texts().is_empty());
    app.press("id:wf-recovery-continue").unwrap();
    assert_eq!(
        wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded),
        run.id
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    assert_eq!(
        fs::read_to_string(root.join("checkout/starts")).unwrap(),
        "started\n"
    );
}
