//! Real process boundaries. The child exits without dropping the app, so
//! neither the quit path nor a final event can rescue these checkpoints.

use crate::common::*;
use factory_core::RunExecutionState;
use factory_module_api::{
    CancelToken, IssueSourceId, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::UsageReport,
    issues::{
        Issue, IssueFilterClause, IssueList, IssueProject, IssueSourceDescriptor,
        IssueSourceProvider, WorkTarget,
    },
    settings::SettingsSchema,
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_storage::ProjectDatabase;
use factory_types::{ProjectIntake, WorkKind};
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::TempDir;

const CHILD: &str = "BRUK_RECOVERY_TEST_CHILD";
const CUT: i32 = 71;
const SOURCE: &str = "test-issues";
const WORKFLOW: &str = r#"id: notify
meta: {bruk: {name: Notify, inputs: {item: {type: issue, required: true}}}}
initial: report
states:
  report:
    invoke:
      id: post
      src: bruk.comment
      input: {body: Ready}
      onDone: {target: delivered}
      onError: {target: rejected}
  delivered:
    invoke:
      id: delivered
      src: bruk.shell
      input: {command: echo accepted >> outcome}
      onDone: {target: done}
  rejected:
    invoke:
      id: rejected
      src: bruk.shell
      input: {command: echo rejected >> outcome}
      onDone: {target: done}
  done: {type: final}
"#;

#[derive(Clone)]
struct Tracker(PathBuf);

impl Tracker {
    fn mode(&self) -> String {
        fs::read_to_string(self.0.join("mode")).unwrap()
    }

    fn record(&self, log: &str, id: OperationId) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.join(log))
            .unwrap();
        writeln!(file, "{id}").unwrap();
        file.sync_all().unwrap();
    }

    fn ids(&self, log: &str) -> Vec<String> {
        fs::read_to_string(self.0.join(log))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn report_status() -> Issue {
    Issue::new(7, "Report status", "https://example.com/issues/7")
        .with_author("owner")
        .with_author_trusted(true)
}

impl Module for Tracker {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::new("test.tracker").unwrap(), "Tracker", "1.0.0")
            .with_issue_source(IssueSourceId::from_static(SOURCE))
    }
    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(self.clone())]
    }
}

impl IssueSourceProvider for Tracker {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE), "Tracker", "TR")
    }
    fn settings_schema(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new())
    }
    fn list_issues(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        Ok(IssueList::new("acme/test", vec![report_status()]))
    }
    fn lookup_work(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        _: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        Ok((target.number == 7).then(report_status))
    }
    fn comment_on_issue(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        panic!("workflow comments must carry an operation ID")
    }
    fn comment_for_operation(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        body: &str,
        id: OperationId,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        assert_eq!(body, "Ready");
        let child = std::env::var_os(CHILD).is_some();
        self.record("requests", id);
        if !child || !matches!(self.mode().as_str(), "never" | "error") {
            self.record("posts", id);
        }
        if child {
            // The provider accepted the request. No result has reached Bruk.
            std::process::exit(CUT);
        }
        Ok(())
    }
    fn comment_verifier(&self) -> Option<&dyn OperationVerifier> {
        (self.mode() != "unsupported").then_some(self)
    }
    fn update_labels(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &[String],
        _: &[String],
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        Ok(())
    }
}
impl OperationVerifier for Tracker {
    fn lookup(&self, id: OperationId, _: &CancelToken) -> Result<Option<Evidence>, ModuleError> {
        self.record("lookups", id);
        if self.ids("requests") != [id.to_string()] {
            return Ok(None);
        }
        let mode = self.mode();
        let proof = match mode.as_str() {
            "never" => return Ok(Some(Evidence::new(id, Verification::NeverExecuted))),
            "error" => Verification::Failed(json!({"message":"Posting refused"})),
            "partial" => Verification::Completed(json!({"output":"Ready"})),
            _ => Verification::Completed(
                json!({"status":"completed","output":"Ready","exit_code":0}),
            ),
        };
        // An identical comment from a different attempt cannot settle this operation.
        let receipt = if mode == "unrelated" {
            OperationId::from_digest([31; 32])
        } else {
            id
        };
        Ok(Some(
            Evidence::new(receipt, proof).with_usage(UsageReport::default().with_output_tokens(17)),
        ))
    }
}

fn run_child(root: &Path, mode: &str) {
    fs::write(root.join("mode"), mode).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_flows::crash_boundary", "--nocapture"])
        .env(CHILD, root)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(CUT),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn crash_boundary() {
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let tracker = Tracker(root.clone());
    if tracker.mode() == "timer" {
        cut_at_timer(&root);
    }
    if matches!(tracker.mode().as_str(), "gate" | "many") {
        cut_between_approvals(&root, tracker.mode() == "many");
    }
    let _modules = use_modules(vec![Arc::new(tracker)]);
    let path = root.join("bruk.db");
    let repo = root.join("checkout");
    let dir = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notify.yaml"), WORKFLOW).unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("checkout", &repo, "main", "").unwrap();
    let mut settings =
        factory_config::ProjectSettings::empty("checkout", &repo.to_string_lossy(), "main");
    settings.sources = Default::default();
    settings.set_issue_source(factory_types::IssueSourceKind::Module(SOURCE.into()));
    settings.auto_start_matching_work = true;
    let mut intake = ProjectIntake::new(
        "Issues",
        settings.sources.first().unwrap().id.clone(),
        WorkKind::Issue,
    );
    intake.workflow_name = Some("notify".to_owned());
    settings.intakes.add(intake).unwrap();
    db.save_project_settings(project.id, &settings).unwrap();
    drop(db);
    let mut app = start_with_db(path);
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("id:wq-header-sync").unwrap();
    app.press("id:wq-header-sync").unwrap();
    app.wait_for("id:wq-card-test-issues-issue-7").unwrap();
    app.wait_for("The child must terminate inside the operation")
        .unwrap();
}

fn open_interrupted(path: &Path) -> App {
    let mut app = start_with_db(path.to_owned());
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("id:inbox-held-open-run").unwrap();
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for("id:wf-recovery-banner").unwrap();
    app
}

#[test]
fn exact_receipts_result_in_one_post_and_one_timeline_after_recovery() {
    for mode in [
        "success",
        "error",
        "never",
        "unrelated",
        "partial",
        "unsupported",
    ] {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        run_child(root, mode);
        let tracker = Tracker(root.to_owned());
        let _modules = use_modules(vec![Arc::new(tracker.clone())]);
        let path = root.join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let mut app = open_interrupted(&path);
        let runs = db.list_all_workflow_runs().unwrap();
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        let key = run.work_key.clone().unwrap();
        assert_eq!(key.number, 7);
        assert_eq!(run.status, RunExecutionState::Interrupted);
        let queue = db.load_project_work_queue(run.project_id).unwrap().unwrap();
        assert_eq!(queue.work_item(&key).unwrap().run_number, Some(1));
        assert_eq!(
            queue.work_item(&key).unwrap().stage,
            factory_github::WorkQueueStage::InProgress
        );
        assert_eq!(queue.work_item(&key).unwrap().run_outcome, None);
        let journal = db
            .workflow_journal(run.project_id, &run.id)
            .unwrap()
            .unwrap();
        let op = journal.issued()[0].operation_id();
        assert_eq!(tracker.ids("requests"), [op.to_string()]);
        assert!(tracker.ids("lookups").is_empty());
        app.press("id:wf-recovery-check").unwrap();
        if matches!(mode, "unrelated" | "partial" | "unsupported") {
            app.wait_for("id:wf-recovery-warning").unwrap();
            let label = app
                .screen()
                .texts()
                .into_iter()
                .find(|text| text.contains("Outcome unknown"))
                .map(|summary| format!("label:Retry {summary}"))
                .unwrap();
            assert_eq!(
                app.screen().id(&label).unwrap(),
                app.screen()
                    .id(&format!("id:wf-recovery-retry-{op}"))
                    .unwrap()
            );
            assert!(!app.screen().matches("id:wf-recovery-continue").unwrap());
            assert_eq!(tracker.ids("requests"), [op.to_string()]);
            if mode == "unrelated" {
                let retry = format!("id:wf-recovery-retry-{op}");
                app.open_alert(&retry);
                app.choose_alert("Cancel");
                app.wait_for(&retry).unwrap();
                assert!(!app.screen().matches("id:wf-recovery-continue").unwrap());
                assert_eq!(tracker.ids("requests"), [op.to_string()]);
                app.open_alert(&retry);
                app.choose_alert("Confirm Retry");
                app.wait_for("id:wf-recovery-continue").unwrap();
                drop(app);
                app = open_interrupted(&path);
                assert_eq!(tracker.ids("requests"), [op.to_string()]);
            } else {
                app.press("id:wf-recovery-stop").unwrap();
                drop(app);
                let mut final_app = start_with_db(path.clone());
                final_app.wait_until_idle().unwrap();
                assert_eq!(
                    db.list_all_workflow_runs().unwrap()[0].status,
                    RunExecutionState::Stopped
                );
                assert_eq!(tracker.ids("requests"), [op.to_string()]);
                continue;
            }
        }
        app.wait_for("id:wf-recovery-continue").unwrap();
        assert_eq!(tracker.ids("lookups"), [op.to_string()]);
        app.press("id:wf-recovery-continue").unwrap();
        assert_eq!(
            wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
            run.id
        );
        drop(app);
        let mut reopened = start_with_db(path.clone());
        reopened.wait_until_idle().unwrap();
        let runs = db.list_all_workflow_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, run.id);
        assert_eq!(runs[0].work_key.as_ref(), Some(&key));
        assert_eq!(runs[0].status, RunExecutionState::Succeeded);
        let queue = db.load_project_work_queue(run.project_id).unwrap().unwrap();
        let item = queue.work_item(&key).unwrap();
        assert_eq!(item.stage, factory_github::WorkQueueStage::WorkedOn);
        assert_eq!(
            item.run_outcome,
            Some(factory_github::QueueRunOutcome::Succeeded)
        );
        assert_eq!(
            saved_run_history(&path, &run.id)
                .iter()
                .filter(|(_, _, e)| matches!(e, factory_core::RunnerEvent::RunFinished { .. }))
                .count(),
            1
        );
        assert_saved_view_rebuilds_from_history(&path, &runs[0]);
        if mode == "success" {
            assert_eq!(runs[0].total_tokens, 17);
        }
        let posts = tracker.ids("posts");
        if mode == "unrelated" {
            assert_eq!(posts.len(), 2);
            assert_ne!(posts[0], posts[1]);
        } else if mode == "error" {
            assert!(posts.is_empty());
        } else {
            assert_eq!(posts, [op.to_string()]);
        }
        assert_eq!(tracker.ids("lookups"), [op.to_string()]);
        assert_eq!(
            fs::read_to_string(root.join("checkout/outcome")).unwrap(),
            if mode == "error" {
                "rejected\n"
            } else {
                "accepted\n"
            }
        );
    }
}

fn write_approval_flow(root: &Path, version: &str) {
    let folder = root.join("checkout/.agents/bruk");
    fs::create_dir_all(folder.join("workflows")).unwrap();
    fs::create_dir_all(folder.join("composites")).unwrap();
    let gates = r#"
  checks:
    type: parallel
    states:
      editing:
        initial: edit
        states:
          edit:
            invoke:
              id: first
              src: bruk.gate
              input: {prompt: First approval}
              onDone: {target: done}
          done: {type: final}
      review:
        initial: review
        states:
          review:
            invoke:
              id: second
              src: bruk.gate
              input: {prompt: Second approval}
              onDone: {target: done}
          done: {type: final}
    onDone: {target: child}
"#;
    let (first, checks) = if version == "old" {
        ("checks", gates)
    } else {
        ("child", "")
    };
    fs::write(
        folder.join("workflows/approve.yaml"),
        format!(
            r#"id: approve
meta: {{bruk: {{name: Approve}}}}
initial: {first}
states:
{checks}
  child:
    invoke:
      id: child
      src: composite/record
      onDone: {{target: report}}
  report:
    invoke:
      id: report
      src: bruk.shell
      input: {{command: echo {version}-parent >> outcome}}
      onDone: {{target: done}}
  done: {{type: final}}
"#
        ),
    )
    .unwrap();
    fs::write(
        folder.join("composites/record.yaml"),
        format!(
            r#"id: record
initial: execute
states:
  execute:
    invoke:
      id: execute
      src: bruk.shell
      input: {{command: echo {version}-child >> outcome}}
      onDone: {{target: done}}
  done: {{type: final}}
"#
        ),
    )
    .unwrap();
}

fn start_approvals(app: &mut App) {
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-row-approve").unwrap();
    app.press("id:wfo-row-approve").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();
}

fn cut_between_approvals(root: &Path, many: bool) -> ! {
    write_approval_flow(root, "old");
    if many {
        let calls = (0..18)
            .map(|n| {
                json!({
                    "id": format!("review{n}"),
                    "src": "bruk.gate",
                    "input": {"prompt": format!("Approval {n}")}
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            root.join("checkout/.agents/bruk/workflows/approve.yaml"),
            json!({"id":"approve","initial":"checks","states":{"checks":{"invoke":calls}}})
                .to_string(),
        )
        .unwrap();
    }
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("checkout", root.join("checkout"), "main", "")
        .unwrap();
    let mut app = start_with_db(path);
    start_approvals(&mut app);
    if many {
        app.wait_for("id:wf-step-card-1 >> text:Needs approval")
            .unwrap();
        std::process::exit(CUT)
    }
    for row in [1, 2] {
        app.wait_for(&format!("id:wf-step-card-{row} >> text:Needs approval"))
            .unwrap();
    }
    app.press("id:wf-step-card-1").unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for("id:wf-step-card-1 >> text:Done").unwrap();
    app.poll_until(
        "the first answer committed",
        std::time::Duration::from_secs(5),
        |_| {
            let runs = db.list_all_workflow_runs().unwrap();
            db.workflow_journal(runs[0].project_id, &runs[0].id)
                .unwrap()
                .unwrap()
                .issued()
                .len()
                == 1
        },
    )
    .unwrap();
    std::process::exit(CUT)
}

#[test]
fn recovery_actions_remain_in_reach_with_many_pending_gates() {
    let temp = TempDir::new().unwrap();
    run_child(temp.path(), "many");
    let path = temp.path().join("bruk.db");
    let mut app = open_interrupted(&path);
    app.wait_until_idle().unwrap();
    let layout = Layout::of(app.screen());
    let viewport = layout.edges("id:wf-recovery-operations");
    assert!(viewport.height() > 0.0 && viewport.height() <= 180.0);
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|v| v.contains("checks/review17"))
    );
    for id in ["wf-recovery-check", "wf-recovery-stop"] {
        let selector = format!("id:{id}");
        layout.assert_inside(&selector, "id:wf-run-canvas");
        assert!(layout.edges(&selector).top >= viewport.bottom);
    }
    app.press("id:wf-recovery-stop").unwrap();
    app.wait_until_idle().unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    assert_eq!(
        db.list_all_workflow_runs().unwrap()[0].status,
        RunExecutionState::Stopped
    );
}

/// The recovery banner stays fixed above both panels of the run page's split while the divider
/// between the diagram and the tabs moves (BRUK-915), and the run's audit evidence stays beside
/// them, in the sidebar (BRUK-918).
#[test]
fn the_recovery_banner_stays_above_the_run_split_and_the_audit_evidence_beside_it() {
    let temp = TempDir::new().unwrap();
    run_child(temp.path(), "gate");
    let mut app = open_interrupted(&temp.path().join("bruk.db"));
    let upper = "id:wf-run-diagram-panel";
    let lower = "id:wf-run-detail-panel";
    let banner = "id:wf-recovery-banner";
    let audit = "id:wf-inspector-panel >> id:audit-panel";
    app.wait_for("id:audit-panel >> text:/Local only/").unwrap();
    app.wait_for(upper).unwrap();
    app.wait_until_idle().unwrap();
    let layout = Layout::of(app.screen());
    let start = layout.edges(upper);
    let fixed = [banner, audit].map(|view| layout.edges(view));
    let [above, beside] = &fixed;
    assert!(
        above.bottom <= start.top,
        "{banner} {above:?} should sit above the diagram's panel {start:?}"
    );
    assert!(
        beside.left >= start.right,
        "{audit} {beside:?} should sit beside the diagram's panel {start:?}"
    );
    assert!(start.bottom <= layout.edges(lower).top);
    // Its record count, settings and delivery status, and its actions, fit the sidebar.
    layout.assert_within_sides(audit, "id:wf-inspector-panel");
    for part in ["run", "local", "delivery", "refresh", "export"] {
        layout.assert_within_sides(&format!("id:audit-{part}"), audit);
    }

    let stays_fixed = |app: &App, moved_by: f32| {
        let layout = Layout::of(app.screen());
        let panel = layout.edges(upper);
        assert!(
            (panel.height() - (start.height() + moved_by)).abs() < 0.5,
            "the diagram's panel {panel:?} should be {moved_by} points taller than {start:?}"
        );
        for (view, at) in [banner, audit].iter().zip(&fixed) {
            assert_eq!(&layout.edges(view), at, "{view} moved with the divider");
        }
        assert!(layout.edges(banner).bottom <= panel.top);
    };
    app.tab_to("id:split-Run diagram divider");
    app.press_keys(&["down", "down"]).unwrap();
    app.wait_until_idle().unwrap();
    stays_fixed(&app, 20.0);
    app.press_keys(&["up", "up", "up", "up"]).unwrap();
    app.wait_until_idle().unwrap();
    stays_fixed(&app, -20.0);
}

#[test]
fn reloading_an_active_workflow_and_composite_only_changes_the_next_run() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write_approval_flow(root, "old");
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("checkout", root.join("checkout"), "main", "")
        .unwrap();
    let mut app = start_with_db(path);
    start_approvals(&mut app);
    for row in [1, 2] {
        app.wait_for(&format!("id:wf-step-card-{row} >> text:Needs approval"))
            .unwrap();
    }
    app.press("id:sidebar-workflows-1").unwrap();
    write_approval_flow(root, "new");
    let file = root.join("checkout/.agents/bruk/workflows/approve.yaml");
    let new = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        new.replace("name: Approve", "name: Updated approval"),
    )
    .unwrap();
    app.wait_for("Updated approval").unwrap();
    app.press("id:wfo-header-reload").unwrap();
    app.press("id:sidebar-inbox-btn").unwrap();
    for _ in 0..2 {
        app.wait_for("id:inbox-approve-review").unwrap();
        app.press("id:inbox-approve-review").unwrap();
    }
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let outcome = root.join("checkout/outcome");
    assert_eq!(
        fs::read_to_string(&outcome).unwrap(),
        "old-child\nold-parent\n"
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-approve").unwrap();
    app.wait_for("id:wfo-recent-run-1").unwrap();

    // A later automatic reload keeps the history under the same workflow ID.
    write_approval_flow(root, "latest");
    app.wait_for("id:wfo-inspector >> text:Approve").unwrap();
    assert!(app.screen().matches("id:wfo-recent-run-1").unwrap());
    start_approvals(&mut app);
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    assert_eq!(
        fs::read_to_string(outcome).unwrap(),
        "old-child\nold-parent\nlatest-child\nlatest-parent\n"
    );
}

#[test]
fn recovery_restores_only_the_unanswered_gate_and_uses_the_frozen_closure() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    run_child(root, "gate");
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let before = db.list_all_workflow_runs().unwrap().pop().unwrap();
    let checkpoint = db
        .workflow_journal(before.project_id, &before.id)
        .unwrap()
        .unwrap();
    assert_eq!(checkpoint.issued().len(), 1);
    write_approval_flow(root, "new");
    // The interrupted checkpoint, its Inbox notice and the step left
    // waiting at a gate are one recovery decision.
    let mut app = start_with_db(path.clone());
    app.wait_for("label:Needs attention, 1").unwrap();
    assert!(app.screen().matches("label:Ready for review, 0").unwrap());
    assert!(app.screen().matches("label:Failed, 0").unwrap());
    assert_eq!(
        app.screen()
            .count("id:dashboard-live >> role:button")
            .unwrap(),
        1
    );
    app.press(&format!("id:dashboard-live-run-{}", before.id))
        .unwrap();
    app.wait_for("id:wf-recovery-banner").unwrap();
    app.press("id:wf-recovery-check").unwrap();
    app.wait_for("id:wf-recovery-continue").unwrap();
    app.press("id:wf-recovery-continue").unwrap();
    // Both cards already show these statuses in the interrupted view. Let the
    // resumed worker dispatch the outstanding gate before reading its journal.
    app.wait_until_idle().unwrap();
    app.wait_for("id:wf-step-card-2 >> text:Needs approval")
        .unwrap();
    app.wait_for("id:wf-step-card-1 >> text:Done").unwrap();
    let saved = db
        .workflow_journal(before.project_id, &before.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.issued().len(), 1);
    assert_eq!(
        saved.issued()[0].operation_id(),
        checkpoint.issued()[0].operation_id()
    );
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Ready for review, 1").unwrap();
    assert!(app.screen().matches("label:Needs attention, 0").unwrap());
    app.press("id:dashboard-live >> role:button").unwrap();
    app.wait_for("Second approval").unwrap();
    assert!(!app.screen().shows("First approval"));
    assert!(!root.join("checkout/outcome").exists());
    app.press("id:inbox-approve-review").unwrap();
    assert_eq!(
        wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
        before.id
    );
    assert_eq!(
        fs::read_to_string(root.join("checkout/outcome")).unwrap(),
        "old-child\nold-parent\n"
    );
    start_approvals(&mut app);
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    assert_eq!(
        fs::read_to_string(root.join("checkout/outcome")).unwrap(),
        "old-child\nold-parent\nnew-child\nnew-parent\n"
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 2);
}

#[test]
fn missing_tracker_blocks_recovery_without_dispatch_or_verification() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    run_child(root, "success");
    let path = root.join("bruk.db");
    let tracker = Tracker(root.to_owned());
    let _none = use_modules(vec![]);
    let mut app = open_interrupted(&path);
    app.press("id:wf-recovery-check").unwrap();
    app.wait_for("id:wf-recovery-error").unwrap();
    assert!(!app.screen().matches("id:wf-recovery-continue").unwrap());
    assert!(tracker.ids("lookups").is_empty());
    assert_eq!(tracker.ids("requests").len(), 1);
    app.press("id:wf-recovery-stop").unwrap();
    assert_eq!(
        ProjectDatabase::open(&path)
            .unwrap()
            .list_all_workflow_runs()
            .unwrap()[0]
            .status,
        RunExecutionState::Stopped
    );
}

fn cut_at_timer(root: &Path) -> ! {
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let repo = root.join("checkout");
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(
        workflows.join("approve.yaml"),
        r#"id: approve
meta: {bruk: {name: Approve}}
initial: first
states:
  first:
    invoke:
      id: first
      src: bruk.shell
      input: {command: echo first >> outcome}
      onDone: {target: waiting}
  waiting:
    after: {"1800": {target: second}}
  second:
    invoke:
      id: second
      src: bruk.shell
      input: {command: echo second >> outcome}
      onDone: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    db.register_project("checkout", &repo, "main", "").unwrap();
    let mut app = start_with_db(path);
    start_approvals(&mut app);
    app.wait_for("id:wf-step-card-1 >> text:Done").unwrap();
    app.poll_until(
        "timer checkpoint without pending work",
        std::time::Duration::from_secs(5),
        |_| {
            let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
            let journal = db
                .workflow_journal(run.project_id, &run.id)
                .unwrap()
                .unwrap();
            journal.issued().is_empty()
                && journal.checkpoint().state().snapshot.history().len() == 1
        },
    )
    .unwrap();
    std::process::exit(CUT)
}

#[test]
fn a_timer_checkpoint_can_continue_without_replaying_the_predecessor() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    run_child(root, "timer");
    let path = root.join("bruk.db");
    let outcome = root.join("checkout/outcome");
    let mut app = open_interrupted(&path);
    assert_eq!(fs::read_to_string(&outcome).unwrap(), "first\n");
    app.press("id:wf-recovery-check").unwrap();
    app.wait_for("id:wf-recovery-continue").unwrap();
    assert_eq!(fs::read_to_string(&outcome).unwrap(), "first\n");
    app.press("id:wf-recovery-continue").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    assert_eq!(fs::read_to_string(outcome).unwrap(), "first\nsecond\n");
}

#[test]
fn project_removal_warns_before_discarding_an_interrupted_run() {
    let temp = TempDir::new().unwrap();
    run_child(temp.path(), "gate");
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut app = open_interrupted(&path);
    let pending = db.unfinished_workflow_runs().unwrap();
    assert_eq!(pending.len(), 1);
    app.press("role:button[Register Project]").unwrap();
    let blocked = app.open_alert("id:register-tracked-project-1-archive");
    assert!(blocked.message.unwrap().contains("interrupted runs"));
    assert_eq!(blocked.buttons.len(), 1);
    app.choose_alert("Close");
    assert!(app.screen().matches("id:sidebar-project-1").unwrap());
    let remove = "id:register-tracked-project-1-actions >> role:button[Remove]";
    let message = app.open_alert(remove).message.unwrap();
    assert!(message.contains("Unfinished runs: 1"));
    assert!(message.contains("interrupted runs"));
    app.choose_alert("Cancel");
    app.wait_until_idle().unwrap();
    assert_eq!(db.unfinished_workflow_runs().unwrap(), pending);
    app.open_alert(remove);
    app.choose_alert("Remove Project");
    app.wait_for_gone("id:register-tracked-project-1", RUN_WAIT)
        .unwrap();
    assert!(db.unfinished_workflow_runs().unwrap().is_empty());
    app.press("id:sidebar-inbox-btn").unwrap();
    assert!(!app.screen().matches("id:inbox-held-open-run").unwrap());
}

#[test]
fn audit_export_previews_the_interrupted_run_and_does_not_advance_it() {
    let temp = TempDir::new().unwrap();
    run_child(temp.path(), "gate");
    let path = temp.path().join("bruk.db");
    let export = temp.path().join("interrupted.json");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut app = open_interrupted(&path);
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    let revision = db
        .workflow_journal_revision(run.project_id, &run.id)
        .unwrap();
    let count = db.audit_status(&run.id).unwrap().count;
    assert!(count > 0);

    app.wait_for("id:audit-panel >> text:/Local only/").unwrap();
    app.press("id:audit-export").unwrap();
    app.wait_for("id:audit-preview").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|text| text.contains("bruk.audit.v1"))
    );
    app.press("id:audit-cancel").unwrap();
    app.wait_for_gone("id:audit-preview", RUN_WAIT).unwrap();
    assert!(app.screen().file_requests().is_empty());

    app.on_save_dialog(None).unwrap();
    app.press("id:audit-export").unwrap();
    app.wait_for("id:audit-save").unwrap();
    app.press("id:audit-save").unwrap();
    app.wait_for_gone("id:audit-preview", RUN_WAIT).unwrap();
    assert!(!export.exists());

    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("id:audit-export").unwrap();
    app.wait_for("id:audit-save").unwrap();
    app.press("id:audit-save").unwrap();
    app.wait_for("Saved audit evidence to a JSON file.")
        .unwrap();
    let data = fs::read_to_string(&export).unwrap();
    let package: serde_json::Value = serde_json::from_str(&data).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_str(package["manifest"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["run_id"], run.id);
    assert_eq!(manifest["state"], "interrupted");
    assert_eq!(manifest["expected_count"], count);
    assert!(!data.contains("First approval"));
    assert!(!data.contains("Second approval"));
    assert_eq!(db.audit_status(&run.id).unwrap().count, count);
    assert_eq!(
        db.workflow_journal_revision(run.project_id, &run.id)
            .unwrap(),
        revision
    );
    assert!(app.screen().matches("id:wf-recovery-banner").unwrap());

    app.press("id:wf-recovery-stop").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(
        db.list_all_workflow_runs().unwrap()[0].status,
        RunExecutionState::Stopped
    );
    assert_eq!(fs::read_to_string(export).unwrap(), data);
}

#[test]
fn direct_run_page_keeps_recovery_stop_and_evidence_on_every_view() {
    let temp = TempDir::new().unwrap();
    run_child(temp.path(), "many");
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let id = db.list_all_workflow_runs().unwrap()[0].id.clone();
    let mut app = crate::run_page::saved(path, id.clone());
    for key in ["mod+1", "mod+2", "mod+3"] {
        app.press_key(key).unwrap();
        app.wait_for("id:wf-recovery-banner").unwrap();
        app.wait_for("id:wf-recovery-check").unwrap();
        assert!(!app.screen().matches("id:wf-run-steer-input").unwrap());
    }
    app.press("id:rp-technical").unwrap();
    app.wait_for("id:audit-panel").unwrap();
    app.tab_to("id:wf-recovery-stop");
    app.press_key("space").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(
        db.get_workflow_run_by_id(&id).unwrap().unwrap().status,
        RunExecutionState::Stopped
    );
}
