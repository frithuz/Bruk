use super::*;
use factory_module_api::artifact::{
    Contribution, Delivery, Destination, Exporter, Outcome, Reader,
};

#[derive(Clone, Default)]
struct Archive(Option<std::sync::mpsc::Sender<String>>);

impl Module for Archive {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.archive"), "Test archive", "1")
            .with_capability(Capability::ArtifactExport)
            .with_artifact_exporter(Contribution {
                version: 1,
                contents: true,
            })
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(self.clone()))
    }
}

impl Exporter for Archive {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Some(Destination {
            id: "sample".into(),
            label: "Local archive".into(),
            endpoint: None,
        }))
    }
    fn export(
        &self,
        _: &ModuleContext,
        item: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        let sent = self
            .0
            .as_ref()
            .expect("reviewing access cannot publish a file");
        assert_eq!(reader.unwrap().next_chunk().unwrap(), b"report");
        sent.send(item.manifest.version_id.clone()).unwrap();
        cancel.wait_timeout(WAIT * 2);
        Outcome::Unknown {}
    }
}

#[test]
fn artifact_consent_is_staged_per_project_and_history_needs_an_action() {
    let _modules = with_modules(vec![
        Arc::new(FakeModule(Fake::ready())),
        Arc::new(Archive::default()),
    ]);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    for project in ["Alpha", "Beta"] {
        let repo = temp.path().join(project);
        std::fs::create_dir(&repo).unwrap();
        db.register_project(project, repo, "main", "").unwrap();
    }
    drop(db);
    let mut app = open_module_page(path);
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-archive", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-archive").unwrap();
    app.press("id:prefs-module-test-archive-switch").unwrap();
    let first = "id:prefs-module-test-archive-artifact-project-1";
    let second = "id:prefs-module-test-archive-artifact-project-2";
    app.wait_for_within(first, WAIT).unwrap();
    app.wait_for("Inventory and optional file contents")
        .unwrap();
    app.wait_until_idle().unwrap();
    app.press(first).unwrap();
    app.wait_for_within("Local archive", WAIT).unwrap();
    app.wait_for("Inventory only · Individual sends only")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-text")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-contents")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-automatic")
        .unwrap();
    app.wait_for("Inventory and original files · New versions automatically")
        .unwrap();
    let revoke = "id:prefs-module-test-archive-artifact-revoke";
    assert!(!app.screen().matches(revoke).unwrap());
    app.press("id:prefs-module-test-archive-artifact-approve")
        .unwrap();
    app.wait_for_within(revoke, WAIT).unwrap();
    app.press("id:prefs-module-test-archive-artifact-history")
        .unwrap();
    app.wait_for_within("No matching versions.", WAIT).unwrap();
    app.press(second).unwrap();
    app.wait_for_within("Inventory only · Individual sends only", WAIT)
        .unwrap();
    assert!(!app.screen().matches(revoke).unwrap());
    app.press(first).unwrap();
    app.wait_for_within(revoke, WAIT).unwrap();
    app.press(revoke).unwrap();
    app.wait_for_within("Inventory only · Individual sends only", WAIT)
        .unwrap();
    assert!(!app.screen().matches(revoke).unwrap());
}

// Exit after remote acceptance with the acknowledgement still outstanding.
// The local result must be durable already. Restart through the real desktop
// host and check that an uncertain write is never sent a second time.
#[test]
fn an_unreachable_archive_does_not_delay_a_run_or_repeat_an_uncertain_upload() {
    use factory_modules::{ModuleHost, ModuleHostConfig, artifacts::Scope};
    use factory_storage::ArtifactProgress;
    use std::{fs, sync::mpsc};

    const CHILD: &str = "BRUK_TEST_ARCHIVE_CHILD";
    let (tx, received) = mpsc::channel();
    let archive = Arc::new(Archive(Some(tx)));
    let _modules = with_modules(vec![Arc::new(FakeModule(Fake::ready())), archive.clone()]);
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        let repo = root.join("checkout");
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("report.yaml"),
            r#"id: report
meta: {bruk: {name: Report}}
initial: build
states:
  build:
    invoke:
      id: build
      src: bruk.shell
      input:
        artifacts:
          outputs:
            report: {path: report.txt, media_type: text/plain, max_bytes: 64}
        command: printf report > "$BRUK_OUTPUT_DIR/report.txt"
      onDone: {target: done}
  done: {type: final}
"#,
        )
        .unwrap();
        let path = root.join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        db.register_project("checkout", &repo, "main", "").unwrap();
        let config = ModuleHostConfig::for_home(&factory_core::BrukHome::at(&root))
            .unwrap()
            .with_secret_store(
                Arc::new(factory_core::MemoryStore::new()),
                db.ensure_db_instance_id().unwrap(),
            );
        let host = ModuleHost::start(config, vec![archive]);
        host.set_module_enabled("test.archive", true).unwrap();
        let review = host.review_artifacts(1, "test.archive").unwrap();
        host.set_artifact_access(
            &review,
            Some(Scope {
                automatic: true,
                text: true,
                contents: true,
                ..Default::default()
            }),
        )
        .unwrap();
        host.shutdown();

        let mut app = start_with_claude(path.clone());
        wait_until(&mut app, "checking the test agent", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        start_run(&mut app, "report");
        let run = wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
        let version = received.recv_timeout(WAIT).unwrap();
        assert_eq!(db.read_artifact(1, &run, &version).unwrap(), b"report");
        assert_eq!(
            db.artifact_transfers(1).unwrap()[0].progress,
            ArtifactProgress::Sending
        );
        app.press("role:button[Register Project]").unwrap();
        let warning = app
            .open_alert("id:register-tracked-project-1-actions >> role:button[Remove]")
            .message
            .unwrap();
        assert!(warning.contains("1 pending archive delivery"));
        assert!(warning.contains("cannot recall copies already delivered"));
        app.choose_alert("Cancel");
        assert_eq!(db.list_projects().unwrap().len(), 1);
        std::process::exit(72);
    }

    let temp = TempDir::new().unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_modules_flows::artifacts::an_unreachable_archive_does_not_delay_a_run_or_repeat_an_uncertain_upload",
            "--nocapture",
        ])
        .env(CHILD, temp.path())
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(72),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut app = start_with_db(path);
    wait_until(&mut app, "reviewing the interrupted delivery", || {
        db.artifact_transfers(1).unwrap()[0].progress == ArtifactProgress::Unknown
    });
    assert_eq!(
        db.list_all_workflow_runs().unwrap()[0].status,
        factory_core::RunExecutionState::Succeeded
    );
    assert!(received.try_recv().is_err());

    // Opening a saved step, including its retry review, stays local.
    let item = &db.artifact_transfers(1).unwrap()[0];
    let label = format!(
        "Unknown · test.archive · sample · File and inventory · Version {} · Last attempt {}",
        item.version,
        item.last_attempt_utc().unwrap(),
    );
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-report", WAIT).unwrap();
    app.press("id:wfo-row-report").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.press_key("mod+2").unwrap();
    app.press("id:rp-route-stop-0").unwrap();
    app.wait_for_within(&label, WAIT).unwrap();
    let review = format!("role:button[Review retry… · {label}]");
    app.wait_for(&review).unwrap();
    app.tab_to(&review);
    app.press_key("space").unwrap();
    app.wait_for("text:/could create a duplicate/").unwrap();
    app.press("id:wf-archive-0-back").unwrap();
    assert!(received.try_recv().is_err());

    app.press_key("mod+,").unwrap();
    app.wait_for_within("id:prefs-tab-modules", WAIT).unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-archive", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-archive").unwrap();
    let project = "id:prefs-module-test-archive-artifact-project-1";
    app.wait_for_within(project, WAIT).unwrap();
    app.press(project).unwrap();
    app.wait_for_within("id:prefs-archive-0-review", WAIT)
        .unwrap();
    app.wait_for(&format!("id:prefs-archive >> {label}"))
        .unwrap();
    app.press(&format!("id:prefs-archive >> {review}")).unwrap();
    assert!(received.try_recv().is_err());
    app.press(&format!(
        "id:prefs-archive >> role:button[Send again despite possible duplication · {label}]"
    ))
    .unwrap();
    app.wait_for_within("id:prefs-archive-0-cancel", WAIT)
        .unwrap();
    assert_eq!(received.recv_timeout(WAIT).unwrap(), item.version);
    let retry = &db.artifact_transfers(1).unwrap()[0];
    assert_eq!(item.id, retry.id);
    assert_eq!(retry.attempts, 2);
    app.press("id:prefs-tab-advanced").unwrap();
    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for("id:prefs-reset-archive-warning").unwrap();
    app.wait_for("text:/lose 1 pending archive delivery/")
        .unwrap();
    app.press("id:prefs-reset-bruk-cancel").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-archive", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-archive").unwrap();
    app.wait_for_within(project, WAIT).unwrap();
    app.press(project).unwrap();
    app.wait_for_within("id:prefs-archive-0-cancel", WAIT)
        .unwrap();
    app.press("id:prefs-archive-0-cancel").unwrap();
    app.wait_for_within("id:prefs-archive-0-review", WAIT)
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-revoke")
        .unwrap();
    app.wait_for_within("text:/Original access unavailable/", WAIT)
        .unwrap();
    assert!(!app.screen().matches("id:prefs-archive-0-review").unwrap());
    assert!(received.try_recv().is_err());
}
