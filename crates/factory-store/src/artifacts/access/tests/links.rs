//! A real journal and runner, synthetic trace receiver and disposable RustFS.
//! The reader uses only the received metadata and curl, with a clean profile.
#[path = "../../../../../factory-modules/tests/support/rustfs.rs"]
mod rustfs;

use super::*;
use factory_config::profile;
use factory_module_api::AgentProviderId;
use factory_modules::{
    AgentModules, PickedSecrets, offline_builtin_modules, testing::OtlpReceiver,
};
use factory_runner::{GateDecision, RunnerEvent, WorkflowRunRequest, chart};
use factory_storage::ArtifactVersion;
use factory_workflow_runtime::audit::sha256;
use factory_workflows::{
    DefinitionOrigin, RunExecutionState,
    definitions::{BrukCatalog, WorkflowDef},
};
use rustfs::RustFs;
use serde_json::Value;
use std::{fs, path::Path, process::Command, time::Instant};

const ID: &str = "bruk.langfuse";
const TRACE: &str = "https://langfuse.invalid/api/public/otel/v1/traces";
const TIMEOUT: Duration = Duration::from_secs(20);
const YAML: &str = r#"
id: fix
context: {round: 0, check: 0}
initial: draft
states:
  draft:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: draft
      src: bruk.shell
      input:
        env: {ROUND: "{{ context.round }}"}
        command: 'echo PRIVATE-plan-$ROUND > "$BRUK_OUTPUT_DIR/private-draft.md"'
        artifacts: {outputs: {plan: {path: private-draft.md, media_type: text/markdown}}}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.gate
      input:
        artifacts:
          inputs: {proposal: {from: steps.draft.artifacts.plan, media_type: text/markdown}}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: draft
        - target: test
  test:
    entry: {type: bruk.increment, params: {field: check}}
    invoke:
      id: test
      src: bruk.shell
      input:
        env: {CHECK: "{{ context.check }}"}
        command: |
          test -s "$BRUK_INPUT_DIR/approved.md" || exit 8
          echo PRIVATE-report-$CHECK > "$BRUK_OUTPUT_DIR/private-check.txt"
          test "$CHECK" = 2
        artifacts:
          inputs: {approved: {from: steps.draft.artifacts.plan, path: approved.md, media_type: text/markdown}}
          outputs: {result: {path: private-check.txt, media_type: text/plain}}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 1}}
          target: test
          reenter: true
        - target: done
  done: {type: final}
"#;

struct Keys(String);
impl PickedSecrets for Keys {
    fn resolve(&self, id: &str) -> Result<Option<secrecy::SecretString>, String> {
        Ok(Some(match id {
            "archive-key" => self.0.clone().into(),
            "trace-key" => "PRIVATE-trace-token".to_owned().into(),
            _ => panic!("unexpected credential"),
        }))
    }
}

struct App {
    host: Arc<ModuleHost>,
    slot: ModuleHostSlot,
    db: Database,
}

impl Drop for App {
    fn drop(&mut self) {
        self.slot.shutdown();
    }
}

impl App {
    fn open(profile: &profile::Profile, service: &RustFs, receiver: &OtlpReceiver) -> Self {
        let db = Arc::new(Mutex::new(ProjectDatabase::open_profile(profile).unwrap()));
        let config = ModuleHostConfig::for_profile(profile)
            .unwrap()
            .with_picked_secrets(Arc::new(Keys(service.credential.clone())));
        let host = Arc::new(ModuleHost::start(
            receiver.attach(config),
            offline_builtin_modules(),
        ));
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        watch(&db, slot.clone(), start, &host);
        slot.started(start, host.clone());
        Self { host, slot, db }
    }

    fn configure(&self, service: &RustFs, project: &str, traces: bool, publishing: bool) {
        self.host.set_module_enabled(ID, true).unwrap();
        let settings = serde_json::from_value(json!({
            "region":"custom","origin":"https://langfuse.invalid","project":project,"api_key":"trace-key",
            "s3_enabled":publishing,"s3_endpoint":service.endpoint,"s3_bucket":"test-archive",
            "s3_prefix":"team/approved","s3_credential":"archive-key",
        })).unwrap();
        self.host.save_module_settings(ID, &settings).unwrap();
        for (slot, id) in [("s3_credential", "archive-key"), ("api_key", "trace-key")] {
            self.host
                .set_picked_secret(
                    &ModuleId::from_static(ID),
                    SettingsScope::Global,
                    &format!("settings/{slot}"),
                    Some(id),
                )
                .unwrap();
        }
        if traces {
            let mut page = self.host.telemetry_page().unwrap();
            page.values.insert("enabled".into(), json!(true));
            page.values
                .insert("module.bruk.langfuse.traces".into(), json!(true));
            self.host
                .save_telemetry(&page, [SecretString::new(""), SecretString::new("")])
                .unwrap();
        }
    }

    fn approve(&self, automatic: bool, links: bool) {
        let review = self.host.review_artifacts(1, ID).unwrap();
        let scope = Scope {
            text: true,
            contents: true,
            format: true,
            automatic,
            links,
            ..Scope::default()
        };
        if links {
            assert_eq!(review.link_target.as_ref().unwrap().project, "team");
            assert!(
                self.host
                    .set_artifact_access(
                        &review,
                        Some(Scope {
                            contents: false,
                            ..scope
                        })
                    )
                    .is_err()
            );
        }
        self.host.set_artifact_access(&review, Some(scope)).unwrap();
    }

    fn versions(&self) -> Vec<ArtifactVersion> {
        self.db.lock().unwrap().artifact_versions(1, RUN).unwrap()
    }

    fn send(&self, version: &str) {
        Candidate {
            grant: self.host.artifact_grant(1, ID).unwrap(),
            run: RUN.into(),
            version: version.into(),
        }
        .admit(self.db.clone(), &self.host, false)
        .unwrap()
        .enqueue()
        .unwrap();
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "Poll the separate archive worker's committed state"
    )]
    fn wait(&self, count: usize) -> Vec<ArtifactTransfer> {
        let start = Instant::now();
        loop {
            let items = self.db.lock().unwrap().artifact_transfers(1).unwrap();
            if items.len() == count && items.iter().all(|i| i.progress == Progress::Confirmed) {
                return items;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "archive progress {:?}",
                items.iter().map(|i| i.progress).collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn run(&self, repo: &Path, send_plan: bool) {
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "test",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let runtime_root = {
            let db = self.db.lock().unwrap();
            db.profile().unwrap().home().run_dir(RUN)
        };
        let request = WorkflowRunRequest {
            run_id: RUN.into(),
            run_number: 1,
            project_id: 1,
            project_name: "repo".into(),
            project_root: repo.into(),
            default_branch: "main".into(),
            workflow: WorkflowDef::parse_yaml("fix", YAML, DefinitionOrigin::BuiltIn, "fix.yaml")
                .unwrap(),
            catalog: BrukCatalog::builtin_only(),
            inputs: Default::default(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
            issue_source: None,
            secret_resolver: None,
            default_provider: AgentProviderId::from_static("claude"),
            default_sandbox: factory_types::ProjectSandboxMode::WorkspaceWrite,
            model_override: None,
            use_isolated_worktrees: false,
            branch_prefix: "agent/".into(),
            project_env: Default::default(),
            command_path: factory_types::CommandPath::Bruk,
            ssh_auth_sock: None,
            runtime_root,
            agent_modules: AgentModules::new(self.slot.clone(), []),
            sandbox_network: Default::default(),
            access: factory_runner::RunAccess::new(),
            resume: None,
            subagents: Default::default(),
            step_timeout: None,
            parallel_steps: 1,
            keep_failed_lane_copies: false,
        };
        let launch = chart::Launch {
            frozen: request
                .catalog
                .charts
                .freeze_document(&request.workflow)
                .unwrap(),
            registry: request.catalog.charts.registry.clone(),
            store: Arc::new(JournalStore::new(self.db.clone(), 1)),
            journal: None,
            input_keys: vec![],
            task: String::new(),
        };
        let (control, rx) = chart::spawn(request, launch);
        let mut reviews = 0;
        loop {
            match rx.recv_timeout(TIMEOUT).unwrap() {
                RunnerEvent::ApprovalRequested { gate_id, .. } => {
                    reviews += 1;
                    let answer = if reviews == 1 {
                        GateDecision::RequestChanges {
                            note: Some("PRIVATE-feedback".into()),
                        }
                    } else {
                        if send_plan {
                            self.send(&self.versions()[1].version_id);
                            self.wait(1);
                        }
                        GateDecision::Approve { note: None }
                    };
                    assert!(control.resolve_gate(&gate_id, answer));
                }
                RunnerEvent::RunFinished { status, error, .. } => {
                    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(reviews, 2);
        assert_eq!(self.versions().len(), 4);
    }
}

fn fixture() -> (tempfile::TempDir, profile::Launch) {
    let dir = tempfile::tempdir().unwrap();
    let launch = profile::Launch::isolated_dev(dir.path(), Some("links")).unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let db = ProjectDatabase::open_profile(launch.profile().unwrap()).unwrap();
    db.register_project("repo", &repo, "main", "").unwrap();
    (dir, launch)
}

fn receiver(service: &RustFs) -> OtlpReceiver {
    OtlpReceiver::with_local_archive(
        service
            .endpoint
            .trim_start_matches("http://")
            .parse()
            .unwrap(),
    )
}

fn spans(receiver: &OtlpReceiver, project: &str) -> Vec<Value> {
    let mut all = Vec::new();
    for post in receiver.requests.try_iter() {
        assert_eq!(post.url, TRACE);
        assert_eq!(post.headers["langfuse-project-id"], project);
        assert_eq!(post.headers["x-langfuse-ingestion-version"], "4");
        let body = post.body.to_string();
        for excluded in [
            "PRIVATE",
            "private-",
            "/Users/",
            "/home/",
            "?",
            "X-Amz",
            "trace-key",
            "archive-key",
            "langfuse.trace.public",
        ] {
            assert!(!body.contains(excluded), "{excluded}");
        }
        all.extend_from_slice(
            post.body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap(),
        );
    }
    all
}

#[expect(
    clippy::disallowed_methods,
    reason = "Wait for accepted batches from independent trace and publishing workers"
)]
fn receive(receiver: &OtlpReceiver, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        all.extend(spans(receiver, "team"));
        if done(&all) {
            return all;
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "missing observations ({})",
            all.len()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn attr<'a>(span: &'a Value, field: &str) -> Option<&'a str> {
    let key = format!("langfuse.observation.metadata.{field}");
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)?["value"]["stringValue"]
        .as_str()
}

fn retrieve(service: &RustFs, uri: &str, item: &ArtifactTransfer, bytes: &[u8]) {
    let key = uri.strip_prefix("s3://test-archive/").unwrap();
    assert!(key.starts_with("team/approved/objects/") && !key.contains(['?', '#']));
    let manifest: Value =
        serde_json::from_slice(&service.get(&format!("/team/approved/manifests/{}.json", item.id)))
            .unwrap();
    assert_eq!(manifest["coverage"], "verified");
    assert_eq!(manifest["object_key"], key);
    assert_eq!(manifest["artifact"]["version_id"], item.version);
    let reader = tempfile::tempdir().unwrap();
    let copy = reader.path().join("download");
    fs::write(&copy, service.get(&format!("/{key}"))).unwrap();
    let body = fs::read(copy).unwrap();
    assert_eq!(manifest["artifact"]["sha256"], sha256(&body));
    assert_eq!(manifest["artifact"]["byte_count"], body.len());
    assert_eq!(body, bytes);
}

#[test]
fn links_approval_and_distinct_attempts_across_restart() {
    let service = RustFs::start();
    let receiver = receiver(&service);
    let (dir, launch) = fixture();
    let open = || App::open(launch.profile().unwrap(), &service, &receiver);
    let app = open();
    app.configure(&service, "team", true, true);
    app.approve(false, true);
    let other = app.host.telemetry.record("unrelated");
    app.run(&dir.path().join("repo"), true);
    let mut initial = receive(&receiver, |all| {
        all.iter().any(|s| s["name"] == "workflow.run")
    });
    app.host.telemetry.shutdown_and_wait_for_tests();
    assert!(
        !serde_json::to_string(&other.records())
            .unwrap()
            .contains("s3://")
    );
    initial.extend(spans(&receiver, "team"));
    let files = app.versions();
    let attempts = app.db.lock().unwrap().artifact_attempts(1, RUN).unwrap();
    assert_eq!(attempts.len(), 6);
    let steps: Vec<_> = attempts
        .iter()
        .map(|attempt| {
            let span_id = app.host.telemetry.step_execution_id(&attempt.attempt);
            let spans: Vec<_> = initial.iter().filter(|s| s["spanId"] == span_id).collect();
            assert_eq!(spans.len(), 1);
            spans[0]
        })
        .collect();
    let approved = attr(steps[3], "artifact_reviewed_1").unwrap();
    assert_eq!(
        attempts[3].review.as_ref().unwrap().choice.as_deref(),
        Some("approve")
    );
    assert!(attr(steps[1], "artifact_reviewed_1").is_none());
    assert!(
        !serde_json::to_string(&initial)
            .unwrap()
            .contains(&files[0].version_id)
    );
    let first = app.wait(1);
    retrieve(&service, approved, &first[0], b"PRIVATE-plan-2\n");
    for step in &steps[4..] {
        assert_eq!(attr(step, "artifact_used_1"), Some(approved));
        assert!(attr(step, "artifact_produced_1").is_none());
    }
    assert_eq!(attr(steps[4], "outcome"), Some("failure"));
    assert_eq!(attr(steps[5], "outcome"), Some("success"));
    assert!(
        !String::from_utf8(app.db.lock().unwrap().audit_export(RUN).unwrap())
            .unwrap()
            .contains("s3://")
    );
    drop(app);
    fs::remove_dir_all(dir.path().join("repo")).unwrap();
    let app = open();
    assert!(app.host.review_artifacts(1, ID).unwrap().links_active);
    // Confirmation arrives out of order. No runner or checkout remains.
    for file in files[2..].iter().rev() {
        app.send(&file.version_id);
    }
    let items = app.wait(3);
    let late = receive(&receiver, |all| all.len() >= 2);
    assert_eq!(late.len(), 2);
    for (i, step) in steps[4..].iter().enumerate() {
        let child = late
            .iter()
            .find(|s| s["parentSpanId"] == step["spanId"])
            .unwrap();
        assert_eq!(child["traceId"], step["traceId"]);
        assert_eq!(child["name"], "workflow.artifact");
        assert_eq!(child["startTimeUnixNano"], step["endTimeUnixNano"]);
        assert_eq!(child["endTimeUnixNano"], step["endTimeUnixNano"]);
        for field in ["cost", "usage", "tokens", "model"] {
            assert!(!child.to_string().contains(field));
        }
        let uri = attr(child, "artifact_produced_1").unwrap();
        let item = items
            .iter()
            .find(|item| item.version == files[2 + i].version_id)
            .unwrap();
        retrieve(
            &service,
            uri,
            item,
            format!("PRIVATE-report-{}\n", i + 1).as_bytes(),
        );
        app.send(&item.version);
    }
    drop(app);
    let app = open();
    super::super::links::send_confirmed(&app.db, &app.host).unwrap();
    assert!(spans(&receiver, "team").is_empty());
    assert_eq!(app.wait(3).len(), 3);
}

#[test]
fn ordinary_traces_and_publishing_stay_independent_without_the_exact_link_grant() {
    let service = RustFs::start();
    for mode in [
        "off",
        "trace",
        "publish",
        "both",
        "inventory",
        "changed",
        "revoked",
    ] {
        let receiver = receiver(&service);
        let (dir, launch) = fixture();
        let profile = launch.profile().unwrap();
        let app = App::open(profile, &service, &receiver);
        let traces = !matches!(mode, "off" | "publish");
        let files = !matches!(mode, "off" | "trace");
        if mode != "off" {
            app.configure(&service, "team", traces, files);
        }
        if mode == "inventory" {
            app.host
                .set_artifact_access(
                    &app.host.review_artifacts(1, ID).unwrap(),
                    Some(Scope {
                        text: true,
                        automatic: true,
                        ..Default::default()
                    }),
                )
                .unwrap();
        } else if files {
            app.approve(mode != "revoked", matches!(mode, "changed" | "revoked"));
        }
        let project = if mode == "changed" {
            let stale = app.host.review_artifacts(1, ID).unwrap();
            app.configure(&service, "different", true, true);
            let current = app.host.review_artifacts(1, ID).unwrap();
            assert!(current.approved.is_some() && !current.links_active);
            assert_eq!(
                current.active_scope(),
                Some(Scope {
                    links: false,
                    ..stale.active_scope().unwrap()
                })
            );
            assert!(
                app.host
                    .set_artifact_access(&stale, Some(stale.approved.as_ref().unwrap().scope()))
                    .is_err()
            );
            "different"
        } else {
            "team"
        };
        app.run(&dir.path().join("repo"), false);
        let versions = app.versions();
        for file in &versions {
            let bytes = app
                .db
                .lock()
                .unwrap()
                .read_artifact(1, RUN, &file.version_id)
                .unwrap();
            assert_eq!(file.sha256, sha256(&bytes));
        }
        if mode == "revoked" {
            let initial = receive(&receiver, |all| {
                all.iter().any(|s| s["name"] == "workflow.run")
            });
            assert!(!serde_json::to_string(&initial).unwrap().contains("s3://"));
            app.host
                .set_artifact_access(&app.host.review_artifacts(1, ID).unwrap(), None)
                .unwrap();
            // A fresh grant even to the same recipients cannot take over
            // the unconfirmed link from the revoked decision.
            app.approve(false, true);
            app.send(&versions[1].version_id);
            app.wait(1);
            super::super::links::send_confirmed(&app.db, &app.host).unwrap();
        } else if files {
            let sent = app.wait(4);
            for item in sent {
                let manifest: Value = serde_json::from_slice(
                    &service.get(&format!("/team/approved/manifests/{}.json", item.id)),
                )
                .unwrap();
                if mode == "inventory" {
                    assert_eq!(manifest["coverage"], "inventory_only");
                    assert!(manifest["object_key"].is_null());
                } else {
                    assert_eq!(manifest["coverage"], "verified");
                }
            }
        } else {
            assert!(
                app.db
                    .lock()
                    .unwrap()
                    .artifact_transfers(1)
                    .unwrap()
                    .is_empty()
            );
        }
        if mode == "both" {
            let mut settings = app.host.module_settings(ID).unwrap();
            settings.insert("s3_enabled".into(), json!(false));
            // Wait for the workflow's normal delivery before editing either
            // connection, since a settings edit cancels outstanding requests.
            let sent = receive(&receiver, |all| {
                all.iter().any(|s| s["name"] == "workflow.run")
            });
            assert!(!serde_json::to_string(&sent).unwrap().contains("s3://"));
            app.host.save_module_settings(ID, &settings).unwrap();
            assert!(app.host.telemetry.health(ID).is_some());
            assert!(app.host.artifact_offer(ID).unwrap().is_none());
            // A chat-only subscriber must also survive an archive edit,
            // without becoming eligible for workflow links.
            let mut page = app.host.telemetry_page().unwrap();
            page.values
                .insert("module.bruk.langfuse.workflows".into(), json!(false));
            app.host
                .save_telemetry(&page, [SecretString::new(""), SecretString::new("")])
                .unwrap();
            settings.insert("s3_enabled".into(), json!(true));
            app.host.save_module_settings(ID, &settings).unwrap();
            assert!(app.host.telemetry.health(ID).is_some());
            assert!(
                app.host
                    .review_artifacts(1, ID)
                    .unwrap()
                    .link_target
                    .is_none()
            );
            app.host
                .telemetry
                .start(factory_module_api::telemetry::Operation::Chat)
                .finish(factory_module_api::telemetry::Outcome::Success);
            app.host.telemetry.shutdown_and_wait_for_tests();
            let sent = spans(&receiver, "team");
            assert!(sent.iter().any(|s| s["name"] == "chat.turn"));
            assert!(!serde_json::to_string(&sent).unwrap().contains("s3://"));
            continue;
        }
        app.host.telemetry.shutdown_and_wait_for_tests();
        let received = spans(&receiver, project);
        if mode != "revoked" {
            assert_eq!(received.iter().any(|s| s["name"] == "workflow.run"), traces);
        }
        assert!(
            !serde_json::to_string(&received).unwrap().contains("s3://"),
            "{mode}"
        );
    }
}
