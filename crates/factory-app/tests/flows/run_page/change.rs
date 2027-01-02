use super::*;
use factory_workflows::changes::{Coverage, File, Line, Patch, ReviewedFile, Snapshot};
use std::sync::Arc;

mod patch;
mod seen;

fn edited(id: &str, path: &str, version: &str, points: &[u32]) -> (ReviewedFile, Patch) {
    let mut lines = vec![];
    for &n in points {
        lines.push(Line {
            old: Some(n),
            new: None,
            text: format!("old line {n}\n"),
        });
        lines.push(Line {
            old: None,
            new: Some(n),
            text: format!("{version} line {n}\n"),
        });
    }
    let f = File {
        path: path.into(),
        renamed_from: None,
        before_mode: Some("100644".into()),
        mode: Some("100644".into()),
        binary: false,
        additions: points.len(),
        deletions: points.len(),
        version: version.into(),
        content: Some(version.into()),
    };
    (
        ReviewedFile {
            file: f,
            contributors: vec![id.into()],
            last: vec![id.into()],
        },
        Arc::new(lines),
    )
}
pub(crate) fn edited_run() -> WorkflowRunViewData {
    let mut r = fixture(1);
    r.facts.task = Some("Load saved totals".into());
    r.steps[0].step_kind = "agent_task".into();
    r.steps[0].agent.agent_name = "Writer".into();
    r.steps[0].agent.provider = "Codex".into();
    timeline::begin(&mut r, 0, "write", 0);
    timeline::finish(&mut r, 0, "write", 12_000, RunStepStatus::Done);
    r.facts.tries[0].final_message=Some("I fixed the totals.\nI added a test.\nIt passed.\nI also added documentation.\nEnd of description.".to_owned());
    r.steps[0].transcript.push(tool("Private process"));
    let (file, patch) = edited("write", "src/store.rs", "v1", &[1, 223]);
    let changes = &mut r.facts.changes;
    changes.patches.insert("v1".into(), patch);
    changes.latest = Some(Snapshot {
        key: "start".into(),
        coverage: Coverage::Complete,
        lane: None,
        files: vec![file],
    });
    r
}

#[test]
fn reopen_the_final_version_and_read_the_agents_attributed_message() {
    let dir = setup(edited_run());
    let mut app = start(&dir);
    app.tab_to("id:rp-look");
    app.press_key("space").unwrap();
    app.wait_for("text:What changed").unwrap();
    app.wait_for("text:1 file · 2 lines added · 2 removed")
        .unwrap();
    app.wait_for("id:rp-change-part >> text:1. Read the issue")
        .unwrap();
    app.wait_for("text:Described by Codex").unwrap();
    app.wait_for("id:rp-change-file >> text:src/store.rs")
        .unwrap();
    assert!(!app.screen().matches("id:rp-change-command").unwrap());
    assert_eq!(Layout::of(app.screen()).lines("id:rp-description"), 3);
    app.press("id:rp-read-all").unwrap();
    assert!(Layout::of(app.screen()).lines("id:rp-description") > 3);
    app.press("id:rp-back").unwrap();
    selected(&app, "story");
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-read-all >> text:Show less").unwrap();
    drop(app);
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-change-file >> text:/v1 line 223/")
        .unwrap();
    assert_eq!(Layout::of(app.screen()).lines("id:rp-description"), 3);
}

pub(super) fn report() -> String {
    review::REVIEW.replace(
        "initial: review\nstates:",
        r#"initial: write
states:
  write:
    meta: {bruk: {name: Save report}}
    invoke:
      id: report
      src: bruk.shell
      input: {command: 'echo done > report.txt', writes: true}
      onDone: {target: review}"#,
    )
}

#[test]
fn latest_work_cannot_answer_a_gate_or_take_its_draft() {
    let temp = TempDir::new().unwrap();
    crate::agent_modules_flows::init_repo(&temp.path().join("project"));
    let definition = report();
    let mut app = launch(&temp, &definition);
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press("id:rp-look").unwrap();
    app.wait_for("id:rp-reviewed-version").unwrap();
    app.wait_for("text:report.txt").unwrap();
    app.wait_for("id:rp-change-decision >> text:1 part unseen")
        .unwrap();
    app.wait_for("id:wf-inspector-panel >> text:1 part unseen")
        .unwrap();
    app.tab_to("id:rp-change-command");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-open-entry >> text:/echo done/ >> nth=0")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:change-approve").unwrap();
    assert!(app.has_focus_ring("id:rp-change-command"));
    app.type_text("id:change-review-note", "Ship the report")
        .unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("Ship the report")
    );
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("id:rp-back >> text:Back to review").unwrap();
    for id in [
        "wf-approve-gate-btn",
        "change-approve",
        "rp-review-note",
        "change-review-note",
    ] {
        assert!(!app.screen().matches(&format!("id:{id}")).unwrap());
    }
    app.press_key("mod+enter").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("id:change-approve").unwrap();
    assert_eq!(
        app.screen().input_text("id:change-review-note").unwrap(),
        Some("Ship the report")
    );
    app.press("id:change-approve").unwrap();
    let r = review::result(&temp, &mut app);
    assert!(
        serde_json::to_string(&r.steps)
            .unwrap()
            .contains("Ship the report")
    );
    assert_eq!(
        r.facts
            .route
            .outcomes
            .iter()
            .filter(|r| r.choice.is_some())
            .count(),
        1
    );
}

#[test]
fn new_versions_wait_for_the_reader_and_a_gate_keeps_its_own_copy() {
    let mut r = edited_run();
    r.steps[0].gate_id = Some("gate-a".into());
    let orig = r.facts.changes.latest.clone().unwrap();
    r.facts.changes.gates.insert("gate-a".into(), orig);
    let dir = setup(r.clone());
    let mut app = start(&dir);
    app.press("id:rp-look").unwrap();
    app.wait_for("id:rp-reviewed-version").unwrap();
    app.press("id:rp-read-all").unwrap();
    let title = app.screen().id("id:rp-change-title").unwrap();
    let (f, p) = edited("write", "moved.rs", "second", &[42]);
    let latest = r.facts.changes.latest.as_mut().unwrap();
    latest.key = "new".into();
    latest.files = vec![f];
    r.facts.changes.patches.insert("second".into(), p);
    refresh(&mut app, &dir, r.clone());
    app.wait_for("text:The checkout changed after this review was requested.")
        .unwrap();
    assert_eq!(app.screen().id("id:rp-change-title").unwrap(), title);
    app.wait_for("text:src/store.rs").unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:moved.rs").unwrap();
    let current = r.facts.changes.latest.as_mut().unwrap();
    current.key = "clear".into();
    current.files.clear();
    refresh(&mut app, &dir, r);
    app.wait_for("text:New changes are available").unwrap();
    app.wait_for("text:moved.rs").unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:No files changed in this snapshot.")
        .unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("text:src/store.rs").unwrap();
    app.wait_for("id:rp-read-all >> text:Show less").unwrap();
}

#[test]
fn distinguish_an_empty_diff_from_unavailable_failed_and_saved_preview_only() {
    for (coverage, message) in [
        (Coverage::Complete, "No files changed in this snapshot."),
        (
            Coverage::Failed,
            "Bruk couldn’t read the Git changes. File and line totals are unavailable.",
        ),
        (Coverage::Partial, "Some changes couldn’t be read."),
        (
            Coverage::Unavailable,
            "Git changes are unavailable for this checkout.",
        ),
    ] {
        let mut r = fixture(1);
        r.facts.changes.latest = Some(Snapshot {
            key: "a".into(),
            coverage,
            lane: None,
            files: vec![],
        });
        let dir = setup(r);
        let mut app = start(&dir);
        app.press_key("mod+5").unwrap();
        app.wait_for(&format!("text:{message}")).unwrap();
        assert!(!app.screen().matches("id:change-approve").unwrap());
    }
    let mut r = fixture(1);
    r.diffs = vec![factory_types::DiffFileChange {
        path: "original.sh".into(),
        additions: 3,
        ..Default::default()
    }];
    let dir = setup(r);
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-legacy-changes >> text:original.sh")
        .unwrap();
    app.wait_for("text:/Saved previews/").unwrap();
}

#[test]
fn gate_without_git_can_still_answer_its_original_review_from_changes() {
    let temp = TempDir::new().unwrap();
    let mut app = launch(&temp, review::REVIEW);
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("text:Git changes are unavailable for this checkout.")
        .unwrap();
    app.wait_for("id:rp-change-decision >> text:The workflow asks for this decision again.")
        .unwrap();
    app.press("id:change-approve").unwrap();
    assert_eq!(
        review::result(&temp, &mut app).execution_state,
        RunExecutionState::Succeeded
    );
}
