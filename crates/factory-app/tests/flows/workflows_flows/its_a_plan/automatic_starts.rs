//! It's a Plan's module keeps project access and members for 30 seconds (BRUK-921). A sync's own
//! lookups go on sharing them. The lookup before an automatic start reads them again (BRUK-926).
use std::{ffi::OsString, fs, sync::Arc, sync::atomic::Ordering};

use factory_config::{ProjectSettings, ProjectSource};
use factory_core::ProjectDatabase;
use factory_types::{ProjectIntake, ProjectSourceId, WorkKey, WorkKind};
use serde_json::json;
use tempfile::TempDir;

use super::{FakePlan, PROJECT, listed, lock, modules, two_sources::connect_plan, wait_until};
use crate::common::*;

#[test]
fn an_automatic_start_reads_members_again_within_the_thirty_seconds_a_sync_shares_them() {
    let plan = Arc::new(FakePlan::default());
    *lock(&plan.issues) = [12, 13, 14, 15].map(|n| listed(n, 2, None)).into();
    let _modules = use_modules(modules(&plan));
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let repo = init_origin_repo(&temp.path().join("members"));
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(
        workflows.join("fix.yaml"),
        format!(
            r#"id: fix
meta: {{bruk: {{name: fix, inputs: {{issue: {{type: issue, required: true}}}}}}}}
initial: Work
states:
  Work:
    invoke:
      id: work
      src: bruk.shell
      input:
        command: touch "{root}/$NUMBER.started" && read _ < "{root}/$NUMBER.release"
        env: {{NUMBER: "{{{{ inputs.issue.number }}}}"}}
      onDone: {{target: done}}
  done: {{type: final}}
"#,
            root = temp.path().display()
        ),
    )
    .unwrap();
    let gates = [12, 13, 14, 15].map(|n| Gate::new(temp.path().join(format!("{n}.release"))));
    let started = || -> Vec<u32> {
        (12..=15)
            .filter(|n| temp.path().join(format!("{n}.started")).exists())
            .collect()
    };

    let db = ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("members", &repo, "trunk", "").unwrap();
    let secrets = connect_plan(&db, &db_path, project.id);
    let source = ProjectSourceId::new("itsaplan");
    let mut settings = ProjectSettings::empty("members", &repo.to_string_lossy(), "trunk");
    settings.sources = Default::default();
    settings
        .sources
        .add(ProjectSource::new(source.clone(), "itsaplan"))
        .unwrap();
    settings
        .sources
        .settings_mut(&source)
        .unwrap()
        .add_working_label = false;
    settings.auto_start_matching_work = false;
    settings.max_concurrent_runs = 1;
    let mut intake = ProjectIntake::new("Plan", source.clone(), WorkKind::Issue);
    intake.workflow_name = Some("fix".into());
    settings.intakes.add(intake).unwrap();
    db.save_project_settings(project.id, &settings).unwrap();

    let mut app = start_with_db_path_and_secret_store(db_path, OsString::new(), secrets);
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::ModuleHostStarted)
    });
    app.press("id:sidebar-work-queue-1").unwrap();
    let sync = |app: &mut App| {
        let before = plan.sent();
        app.press("id:wq-header-sync").unwrap();
        app.wait_until_idle().unwrap();
        let urls = plan.sent_since(before);
        urls.into_iter().map(|(url, _)| url).collect::<Vec<_>>()
    };
    let count = |urls: &[String], url: &str| urls.iter().filter(|sent| *sent == url).count();
    sync(&mut app);

    // Two known issues leave the list (canceled), so this sync looks both up with one read of the
    // project and its members.
    for issue in &mut lock(&plan.issues)[2..] {
        issue["columnId"] = json!(5);
    }
    let urls = sync(&mut app);
    for number in [14, 15] {
        assert_eq!(count(&urls, &format!("{PROJECT}/issues/{number}")), 1);
    }
    assert_eq!(count(&urls, PROJECT), 1, "{urls:#?}");

    // The next sync starts #12. Ada, who opened every issue, leaves while it runs.
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-auto-start-checkbox").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    sync(&mut app);
    wait_until(&mut app, "#12's run to start", || started() == [12]);
    plan.ada_left.store(true, Ordering::SeqCst);
    let before = plan.sent();
    gates[0].open();
    wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    let urls: Vec<_> = plan
        .sent_since(before)
        .into_iter()
        .map(|(url, _)| url)
        .collect();
    assert_eq!(
        (
            count(&urls, PROJECT),
            count(&urls, &format!("{PROJECT}/issues/13"))
        ),
        (1, 1),
        "the project, its members and #13 are read for the start: {urls:#?}"
    );
    assert_eq!(started(), [12], "Ada's #13 is no longer trusted");
    let queue = db.load_project_work_queue(project.id).unwrap().unwrap();
    let key = WorkKey::new(source, WorkKind::Issue, 13);
    assert!(queue.work_item(&key).is_none());
    let unmatched = queue
        .unmatched_issues
        .iter()
        .find(|item| item.work_key == key)
        .unwrap();
    assert!(
        unmatched.reason.starts_with("Opened by"),
        "{}",
        unmatched.reason
    );
}
