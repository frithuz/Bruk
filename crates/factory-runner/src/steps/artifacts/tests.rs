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

#[test]
fn a_command_only_provider_keeps_its_sandbox_and_gets_no_extra_folders() {
    use factory_module_api::{AgentProviderId, agent::SandboxMode};
    let input = tempfile::tempdir().unwrap();
    let exchange = super::Exchange {
        inputs: Some(&input),
        outputs: None,
    };
    let request = factory_modules::SessionRequest::new(
        AgentProviderId::from_static("local"),
        ".",
        SandboxMode::ReadOnly,
    );
    let request = exchange.attach(request, false);
    assert_eq!(request.sandbox_mode, SandboxMode::ReadOnly);
    assert!(request.additional_dirs.is_empty());
    assert!(request.system_instructions.is_none());
    let vars = request.environment.agent_env();
    assert_eq!(Path::new(&vars["BRUK_INPUT_DIR"]), input.path());
    assert!(!vars.contains_key("BRUK_OUTPUT_DIR"));
}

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
        assert!(!diagnostic.contains("bruk-input-"), "{diagnostic}");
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

fn manual() -> String {
    include_str!("../../../../../man/workflows/statecharts.md")
        .split_once("```yaml\nid: local-files\n")
        .unwrap()
        .1
        .split_once("```")
        .map(|(source, _)| format!("id: fix\n{source}"))
        .unwrap()
}

#[test]
fn manual_file_example_validates_before_dispatch_and_keeps_skipped_optional_files_absent() {
    let temp = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(temp.path());
    let (db, session) = run(temp.path(), &repo, &manual());
    let history = session.execution.history();
    let VisitResult::Completed(check) = &history[0].result else {
        panic!("{history:?}")
    };
    assert_eq!(check["exit_code"], 7);
    assert!(check["artifacts"].get("log").is_none());
    assert_eq!(history[1].work.invoke_id, "read_files");
    let bound = &history[1].work.input["artifact_versions"];
    assert_eq!(bound["result"], check["artifacts"]["report"]);
    assert_eq!(bound["plan"], check["artifacts"]["plan"]);
    assert!(bound.get("log").is_none());
    let report = db
        .artifact_version(1, "run-tools", bound["result"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(report.schema_version, Some(1));
    assert!(!report.sensitive);
    assert_eq!(
        db.read_artifact(1, "run-tools", bound["result"].as_str().unwrap())
            .unwrap(),
        br#"{"passed":false}"#
    );
    assert_eq!(
        fs::read_dir(db.profile().unwrap().home().artifacts_dir())
            .unwrap()
            .count(),
        2
    );
}

#[test]
fn invalid_json_reports_and_schema_mismatches_take_on_error_even_after_nonzero_exit() {
    for (text, message) in [
        ("{", "Invalid JSON"),
        (r#"{"passed":"false"}"#, "schema"),
        ("{}", "schema"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let yaml = manual()
            .replace(r#"{"passed":false}"#, text)
            .replace("onError: {target: failed}", "onError: {target: done}");
        let (_, session) = run(temp.path(), &repo, &yaml);
        let history = session.execution.history();
        assert_eq!(history.len(), 1);
        let VisitResult::Failed(error) = &history[0].result else {
            panic!("{history:?}")
        };
        assert!(error["message"].as_str().unwrap().contains(message));
        assert!(session.execution.context()["steps"].get("check").is_none());
    }
}

#[test]
fn required_skipped_oversized_or_schema_invalid_inputs_reject_before_starting_command() {
    let yaml = manual()
        .replace("onError: {target: failed}", "onError: {target: done}")
        .replace("test -s \"$BRUK_INPUT_DIR/plan.md\"", "touch started");
    for source in [
        yaml.replace("initial: test", "initial: inspect"),
        yaml.replace("path: result.json,", "path: result.json, max_bytes: 1,"),
        yaml.replace("              schema:\n                version: 1\n                properties: {passed: {type: boolean}}\n                required: [passed]\n", "")
            .replace("path: result.json,", "path: result.json, schema: {version: 1, properties: {passed: {type: integer}}},"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let (_, session) = run(temp.path(), &repo, &source);
        let last = session.execution.history().last().unwrap();
        assert_eq!(last.work.invoke_id, "read_files");
        let VisitResult::Failed(error) = &last.result else { panic!("{last:?}") };
        assert_eq!(error["code"], "artifact_input");
        assert!(!repo.join("started").exists());
    }
}

#[test]
fn an_optional_binary_file_keeps_its_exact_bytes_when_present() {
    let temp = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(temp.path());
    let yaml = manual()
        .replace(
            "          exit 7",
            "          printf '\\000\\377' > \"$BRUK_OUTPUT_DIR/log.bin\"\n          exit 7",
        )
        .replace("test ! -e", "test -s");
    let (db, session) = run(temp.path(), &repo, &yaml);
    let version = session.execution.history()[1].work.input["artifact_versions"]["log"]
        .as_str()
        .unwrap();
    assert_eq!(db.read_artifact(1, "run-tools", version).unwrap(), [0, 255]);
}

#[test]
fn a_saved_version_is_checked_against_visits_of_the_declared_source() {
    let source = r#"
id: fix
context: {round: 0, saved: null}
initial: other
states:
  other:
    invoke:
      id: foreign
      src: bruk.shell
      input:
        command: 'echo foreign > "$BRUK_OUTPUT_DIR/file"'
        artifacts: {outputs: {plan: {path: file, media_type: text/plain}}}
      onDone: {target: write}
  write:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: produce
      src: bruk.shell
      input:
        command: 'echo "$ROUND" > "$BRUK_OUTPUT_DIR/file"'
        env: {ROUND: "{{ context.round }}"}
        artifacts: {outputs: {plan: {path: file, media_type: text/plain}}}
      onDone:
        - guard: {type: bruk.when, params: {expr: context.round == 1}}
          actions: [{type: bruk.assign, params: {field: saved, value: "{{ steps.produce.artifacts.plan }}"}}]
          target: write
          reenter: true
        - target: consume
  consume:
    invoke:
      id: read
      src: bruk.shell
      input:
        command: 'touch started; cat "$BRUK_INPUT_DIR/file"'
        artifacts:
          inputs:
            file: {from: steps.produce.artifacts.plan, version: context.saved, path: file, media_type: text/plain}
      onDone: {target: done}
      onError: {target: done}
  done: {type: final}
"#;
    for (saved, allowed) in [
        ("{{ steps.produce.artifacts.plan }}", true),
        ("{{ steps.foreign.artifacts.plan }}", false),
        ("6c0ae0ca-eb55-4be2-b36a-a3c4488c34cb", false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let yaml = source.replace("{{ steps.produce.artifacts.plan }}", saved);
        let (_, session) = run(temp.path(), &repo, &yaml);
        let history = session.execution.history();
        assert_eq!(history.len(), 4);
        assert_eq!(repo.join("started").exists(), allowed);
        if allowed {
            let VisitResult::Completed(read) = &history[3].result else {
                panic!("{history:?}")
            };
            assert_eq!(read["stdout"], "1");
            let steps = &session.execution.context()["steps"];
            assert_ne!(
                history[3].work.input["artifact_versions"]["file"],
                steps["produce"]["artifacts"]["plan"]
            );
        } else {
            let VisitResult::Failed(error) = &history[3].result else {
                panic!("{history:?}")
            };
            assert_eq!(error["code"], "artifact_input");
        }
    }
}

mod history;
