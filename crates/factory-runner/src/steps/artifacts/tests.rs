use crate::{
    RunnerEvent,
    chart::{Launch, spawn},
    tests::{git_ok, repo_with_origin, tool_only_request},
};
use factory_config::profile;
use factory_storage::{JournalStore, ProjectDatabase};
use factory_workflow_runtime::{audit::sha256, execution::VisitResult, session::Session};
use factory_workflows::{RunExecutionState, registry::Registry};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const YAML: &str = r#"
id: fix
initial: test
states:
  test:
    invoke:
      id: check
      src: bruk.shell
      input:
        artifacts:
          outputs:
            report: {path: report.xml, media_type: application/xml, max_bytes: 64}
        command: |
          echo diagnostic
          echo "$BRUK_OUTPUT_DIR" >&2
          echo extra > "$BRUK_OUTPUT_DIR/other"
          cat private > "$BRUK_OUTPUT_DIR/report.xml"
          exit 7
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 7}}
          target: inspect
        - target: failed
      onError: {target: unavailable}
  inspect:
    invoke:
      id: inspect
      src: bruk.shell
      input:
        command: 'printf %s "$VERSION"'
        env: {VERSION: "{{ steps.check.artifacts.report }}"}
      onDone: {target: done}
  unavailable:
    invoke:
      id: missing
      src: bruk.shell
      input: {command: 'echo unavailable'}
      onDone: {target: done}
  failed:
    invoke: {id: fail, src: bruk.fail, input: {message: 'exit code changed'}}
  done: {type: final}
"#;

fn run(root: &Path, repo: &Path, yaml: &str) -> (ProjectDatabase, Session) {
    let launch = profile::Launch::isolated_dev(root, Some("artifact-test")).unwrap();
    let profile = launch.profile().unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let project = db.register_project("repo", repo, "main", "").unwrap();
    let run = profile.home().run_dir("run-tools");
    let mut request = tool_only_request(repo, yaml, run.clone());
    request.project_id = project.id;
    request.use_isolated_worktrees = false;
    let launch = Launch {
        frozen: request
            .catalog
            .charts
            .freeze_document(&request.workflow)
            .unwrap(),
        registry: request.catalog.charts.registry.clone(),
        store: Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), project.id)),
        journal: None,
        input_keys: vec![],
        task: String::new(),
    };
    let (_control, rx) = spawn(request, launch);
    loop {
        let event = rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let diagnostic = format!("{event:?}");
        assert!(!diagnostic.contains("bruk-output-"), "{diagnostic}");
        assert!(!diagnostic.contains("PRIVATE-REPORT"), "{diagnostic}");
        if let RunnerEvent::RunFinished { status, error, .. } = event {
            assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
            break;
        }
    }
    fs::remove_dir_all(run).unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let journal = db
        .workflow_journal(project.id, "run-tools")
        .unwrap()
        .unwrap();
    let session = journal.checkpoint().restore(&Registry::default()).unwrap();
    (db, session)
}

#[test]
fn only_the_declared_report_survives_cleanup_and_a_nonzero_exit() {
    let temp = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(temp.path());
    let bytes = b"<PRIVATE-REPORT/>";
    fs::write(repo.join("private"), bytes).unwrap();
    git_ok(&repo, &["add", "private"]);
    git_ok(&repo, &["commit", "-m", "fixture"]);
    let head = git_ok(&repo, &["rev-parse", "HEAD"]);
    let (db, session) = run(temp.path(), &repo, YAML);
    let history = session.execution.history();
    let VisitResult::Completed(result) = &history[0].result else {
        panic!("{history:?}")
    };
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["stdout"], "diagnostic");
    let version = result["artifacts"]["report"].as_str().unwrap();
    assert_eq!(history[1].work.invoke_id, "inspect");
    assert_eq!(history[1].work.input["env"]["VERSION"], version);
    let work = &history[0].work.id;
    let record = db
        .artifact_version(1, &work.run_id, version)
        .unwrap()
        .unwrap();
    assert_eq!(record.invocation, "test/check");
    assert_eq!(record.attempt, work.attempt);
    assert_eq!(record.name, "report");
    assert_eq!(record.media_type, "application/xml");
    assert_eq!(record.byte_count, bytes.len() as u64);
    assert_eq!(record.sha256, sha256(bytes));
    assert!(record.created_at_ms > 0);
    assert_eq!(record.revision.as_deref(), Some(head.as_str()));
    assert!(record.snapshot_sha256.is_none());
    let path = db.profile().unwrap().home().artifacts_dir();
    assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    assert!(
        path.join(version)
            .metadata()
            .unwrap()
            .permissions()
            .readonly()
    );
    fs::remove_dir_all(repo).unwrap();
    assert_eq!(db.read_artifact(1, &work.run_id, version).unwrap(), bytes);
}

#[test]
fn missing_oversized_and_linked_reports_take_on_error_without_publishing() {
    for command in [
        ":",
        r#"printf '%070d' 0 > "$BRUK_OUTPUT_DIR/report.xml""#,
        r#"ln -s "$PWD/private" "$BRUK_OUTPUT_DIR/report.xml""#,
        r#"ln private "$BRUK_OUTPUT_DIR/report.xml""#,
        r#"mkfifo "$BRUK_OUTPUT_DIR/report.xml""#,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        fs::write(repo.join("private"), "PRIVATE-REPORT").unwrap();
        let yaml = YAML.replace(r#"cat private > "$BRUK_OUTPUT_DIR/report.xml""#, command);
        let (db, session) = run(temp.path(), &repo, &yaml);
        let history = session.execution.history();
        let VisitResult::Failed(error) = &history[0].result else {
            panic!("{history:?}")
        };
        assert!(!error.to_string().contains("private"));
        assert!(!error.to_string().contains("report.xml"));
        assert_eq!(history[1].work.invoke_id, "missing");
        assert!(!db.profile().unwrap().home().artifacts_dir().exists());
    }
}

#[test]
fn a_dirty_source_is_recorded_as_a_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(temp.path());
    fs::write(repo.join("private"), b"<changed/>").unwrap();
    let (db, session) = run(temp.path(), &repo, YAML);
    let version = session.execution.context()["steps"]["check"]["artifacts"]["report"]
        .as_str()
        .unwrap();
    let record = db
        .artifact_version(1, "run-tools", version)
        .unwrap()
        .unwrap();
    assert!(record.revision.is_none());
    assert_eq!(record.snapshot_sha256.unwrap().len(), 64);
}

#[test]
fn ordinary_commands_add_no_artifact_directory_or_output_field() {
    let temp = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(temp.path());
    let (db, session) = run(
        temp.path(),
        &repo,
        r#"
id: fix
initial: test
states:
  test:
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo diagnostic; echo report > report.xml'}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let result = &session.execution.context()["steps"]["check"];
    assert_eq!(result["stdout"], "diagnostic");
    assert!(result.get("artifacts").is_none());
    assert!(!db.profile().unwrap().home().artifacts_dir().exists());
}
