//! Repeat the run-page measurements with
//! `cargo nextest run --release -p factory-app --test flows --run-ignored only --no-capture run_page_bench`.
//! Nextest starts a fresh process per fixture. Use one test thread for measurements.
//! Time the real app from pressing a saved run until Native Shell has mounted the
//! controls and finished layout. This excludes startup and GPU compositing. Warm
//! samples reopen it from history. Each scroll moves one 10-point headless frame.

use super::common::start_with_db;
use factory_core::{PersistedWorkflowRun, ProjectDatabase};
use factory_types::{SubagentRun, SubagentStatus};
use factory_workflows::{
    RunExecutionState, RunStepDetail, RunStepStatus, StepTranscriptEntry as Entry,
    TerminalBadgeTone, TerminalLine, ToolStatusTone, WorkflowRunViewData,
    chart::{Document, diagram::Diagram},
    projection::Projection,
    registry::Registry,
};
use nsh_core::prelude::px;
use std::time::Instant;
use tempfile::TempDir;

mod activity;

fn call(step: usize, entry: usize) -> Entry {
    Entry::ToolCall {
        record: None,
        verb: "Read".into(),
        target: format!("src/step_{step}/source_{entry}.rs"),
        status_text: "done".into(),
        status_tone: ToolStatusTone::Success,
        output_lines: vec![TerminalLine {
            badge: None,
            badge_tone: TerminalBadgeTone::Info,
            text: format!("Read the source of step {step}, call {entry}."),
            muted_suffix: None,
        }],
        expanded: false,
    }
}

fn fixture(name: &str, source: Option<&str>, visits: &[(&str, usize)]) -> WorkflowRunViewData {
    let mut view = WorkflowRunViewData::starting("payments", name, 1);
    view.execution_state = RunExecutionState::Succeeded;
    view.chart = source.map(|yaml| {
        let doc = Document::parse(yaml).unwrap();
        Diagram::build(&doc, &Projection::build(&doc, &Registry::default()))
    });
    for (index, &(path, count)) in visits.iter().enumerate() {
        let id = path.rsplit('/').next().unwrap();
        let mut transcript = (0..count).map(|i| call(index, i)).collect::<Vec<_>>();
        if source.is_none() {
            // 120 top-level entries and five children per try, counting the
            // subagent's own row. The last child is far outside the viewport.
            let entries = transcript.split_off(120);
            transcript[119] = Entry::Subagent {
                record: None,
                run: SubagentRun {
                    child_id: format!("review-{index}"),
                    name: "Reviewer".into(),
                    status: SubagentStatus::Finished,
                    entries,
                    ..Default::default()
                },
            };
        }
        view.steps.push(RunStepDetail {
            number: index + 1,
            step_id: id.into(),
            node_path: path.parse().unwrap(),
            step_kind: "agent_task".into(),
            title: id.replace('_', " "),
            status: RunStepStatus::Done,
            actor_badge: "Coder".into(),
            transcript,
            ..Default::default()
        });
    }
    view.active_step_index = visits.iter().position(|(_, count)| *count >= 20).unwrap();
    view
}

fn save(dir: &TempDir, view: WorkflowRunViewData) -> std::path::PathBuf {
    let db_path = dir.path().join("factory.db");
    let db = ProjectDatabase::open(&db_path).unwrap();
    let project = db
        .register_project("payments", dir.path(), "main", "")
        .unwrap();
    let name = view.workflow_name.clone();
    db.save_workflow_run(&PersistedWorkflowRun {
        id: "run-1".into(),
        project_id: project.id,
        project_name: project.name,
        workflow_id: name.to_lowercase().replace(' ', "-"),
        workflow_name: name.clone(),
        run_number: 1,
        status: view.execution_state,
        provider: "Coder".into(),
        work_key: None,
        branch_name: String::new(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 1_000,
        summary: format!("Completed {name}"),
        view,
        started_at: 1_000,
        finished_at: Some(1_001),
    })
    .unwrap();
    db_path
}

fn measure(view: WorkflowRunViewData) {
    let dir = TempDir::new().unwrap();
    let name = view.workflow_name.clone();
    let mut app = start_with_db(save(&dir, view));
    let mut paint = Vec::new();
    let mut events = Vec::new();
    let mut scroll = Vec::new();
    for _ in 0..6 {
        app.press("id:sidebar-run-history-1").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        let start = Instant::now();
        app.press("id:runs-row-1").unwrap();
        app.wait_for("id:rp-story-scroll").unwrap();
        paint.push(start.elapsed().as_micros());
        // Keep the same pair of pointer interactions as the old
        // Diff and Output tabs. Activity opens at its newest row.
        for control in ["id:rp-look", "id:rp-activity"] {
            let start = Instant::now();
            app.press(control).unwrap();
            events.push(start.elapsed().as_micros());
        }
        for delta in [-10.; 10].into_iter().chain([10.; 10]) {
            let start = Instant::now();
            app.scroll("id:rp-activity-list", px(delta)).unwrap();
            scroll.push(start.elapsed().as_micros());
        }
        // Returning to the same run retains the detail screen. Make
        // each warm opening comparable with the first opening.
        app.press_key("mod+1").unwrap();
        app.wait_for("id:rp-story-scroll").unwrap();
    }
    eprintln!("Changes, Activity pairs (µs) {events:?}");
    let cold = paint.remove(0);
    paint.sort_unstable();
    events.sort_unstable();
    scroll.sort_unstable();
    println!(
        "{name} (µs): cold {cold}, warm median {}, view event median {} max {}, scroll median {} max {}",
        paint[2],
        events[events.len() / 2],
        events.last().unwrap(),
        scroll[scroll.len() / 2],
        scroll.last().unwrap()
    );
}

#[test]
#[ignore = "release measurement"]
fn five_thousand_entries() {
    measure(fixture("Large run", None, &[("review/inspect", 125); 40]));
}

#[test]
#[ignore = "release measurement"]
fn fix_issue() {
    measure(fixture(
        "Fix issue",
        Some(include_str!(
            "../../../factory-workflows/builtins/charts/fix-issue.yaml"
        )),
        &[
            ("plan/read_plan", 24),
            ("fix/fix_loop/implement/implement", 36),
            ("fix/fix_loop/test/run_tests", 1),
            ("fix/fix_loop/implement/implement", 9),
            ("fix/fix_loop/test/run_tests", 1),
            ("polish/polish", 7),
            ("review/review_gate", 0),
            ("publish/open_pr", 1),
        ],
    ));
}

#[test]
#[ignore = "release measurement"]
fn implement_feature() {
    // Visited steps and transcript lengths from a completed run. Generate the
    // contents so the fixture contains no operator text, commands or results.
    measure(fixture(
        "Implement Feature",
        Some(include_str!(
            "../../../../.agents/bruk/workflows/implement-feature.yaml"
        )),
        &[
            ("prepare/prepare", 1),
            ("challenge/challenge", 23),
            ("refine/refine", 8),
            ("challenge/challenge", 16),
            ("red/red", 75),
            ("green/green", 41),
            ("test_green/test_green", 1),
            ("refactor/refactor", 5),
            ("test_refactor/test_refactor", 1),
            ("pull_request/pull_request", 9),
            ("publish/publish", 1),
        ],
    ));
}
