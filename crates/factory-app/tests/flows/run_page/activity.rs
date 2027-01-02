use super::*;
use factory_workflows::{
    StepTranscriptEntry as Entry, ToolStatusTone as Tone,
    output::{Failure, StoragePause},
    run_facts::RunFact,
};

fn call(name: &str, number: u64) -> Entry {
    let mut entry = recorded_tool(name, true);
    let record = entry.metadata().as_mut().unwrap();
    record.initial.sequence = number;
    record.updated = record.initial;
    entry
}

fn log(run: &mut WorkflowRunViewData, n: u64) {
    run.steps[0].transcript = (0..n).map(|i| call(&format!("Check {i}"), i)).collect();
}
fn name(app: &App, item: &str) -> String {
    app.screen()
        .accessibility(Some(item))
        .unwrap()
        .unwrap()
        .name
}

#[test]
fn overlapping_attempts_keep_their_own_order_and_rows_survive_a_replacement() {
    let mut run = in_progress();
    let mut second = run.steps[0].clone();
    second.number = 2;
    second.node_path = "second/worker".parse().unwrap();
    second.title = "Review".into();
    run.steps[0].transcript = vec![call("A2", 3), call("A1", 1)];
    second.transcript = vec![call("B1", 2)];
    run.steps.insert(0, second);
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    let first = "id:rp-log-entry >> nth=0";
    app.wait_for(first).unwrap();
    let heading = app
        .screen()
        .accessibility(Some("id:rp-log-heading >> nth=0"))
        .unwrap()
        .unwrap();
    assert_eq!(heading.role, Some(AccessibilityRole::Header));
    assert!(heading.name.contains("try 1"));
    for (i, target) in ["A1", "A2", "B1"].iter().enumerate() {
        let label = name(&app, &format!("id:rp-log-entry >> nth={i}"));
        assert!(
            label.contains(&format!("Ran, {target}, Running")),
            "{label}"
        );
    }
    app.tab_to(first);
    let before = app.screen().id(first).unwrap();
    let item = &mut run.steps[1].transcript[1];
    let entry = item.id().unwrap();
    let Entry::ToolCall {
        status_text,
        status_tone,
        record,
        ..
    } = item
    else {
        unreachable!()
    };
    *status_text = "done".into();
    *status_tone = Tone::Success;
    let m = record.as_mut().unwrap();
    m.exit_code = Some(1);
    m.updated.sequence = 4;
    run.facts.apply(
        &run.steps,
        &RunFact::StorageV1 {
            pause: Some(StoragePause {
                entry,
                step: 1,
                reason: Failure::Lost,
            }),
        },
    );
    refresh(&mut app, &dir, run.clone());
    let label = name(&app, first);
    assert!(
        label.contains("exit 1") && label.contains("Incomplete capture"),
        "{label}"
    );
    assert_eq!(app.screen().id(first).unwrap(), before);
    assert!(app.has_focus_ring(first));
    run.facts
        .apply(&run.steps, &RunFact::StorageV1 { pause: None });
    refresh(&mut app, &dir, run);
    assert!(name(&app, first).contains("Resumed after a storage pause"));
    assert!(name(&app, "id:rp-activity").contains('3'));
}
#[test]
fn scrolling_back_holds_the_position_until_show_new_activity() {
    let mut run = in_progress();
    log(&mut run, 120);
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.press("id:rp-activity").unwrap();
    let list = "id:rp-activity-list";
    app.wait_for("id:rp-log >> text:Check 119").unwrap();
    app.scroll(list, px(-800.)).unwrap();
    app.settle();
    let point = Layout::of(app.screen())
        .edges("id:rp-log >> text:Check 100")
        .top;
    run.steps[0].transcript.push(call("More checks", 121));
    refresh(&mut app, &dir, run.clone());
    app.wait_for("id:rp-show-new").unwrap();
    assert_eq!(
        point,
        Layout::of(app.screen())
            .edges("id:rp-log >> text:Check 100")
            .top
    );
    app.press("id:rp-show-new").unwrap();
    app.wait_for("id:rp-log >> text:More checks").unwrap();
    run.steps[0].transcript.push(call("Last check", 122));
    refresh(&mut app, &dir, run);
    app.wait_for("id:rp-log >> text:Last check").unwrap();
    Layout::of(app.screen()).assert_inside("id:rp-log >> text:Last check", list);
}

#[test]
fn legacy_rows_leave_the_time_blank_and_show_whats_next_without_a_duration() {
    let mut run = story_fixture();
    let mut unknown = tool("notes");
    let Entry::ToolCall { verb, .. } = &mut unknown else {
        unreachable!()
    };
    *verb = "Catalog".into();
    run.steps[0].transcript = vec![
        unknown,
        Entry::Notice {
            message: "Cache unavailable".into(),
            record: None,
        },
    ];
    let dir = setup(run);
    let mut app = start(&dir);
    app.press("id:rp-activity").unwrap();
    app.wait_for("id:rp-log >> text:Still to come").unwrap();
    app.wait_for("id:rp-still-to-come >> text:Run tests")
        .unwrap();
    assert_eq!(
        name(&app, "id:rp-log-entry >> nth=0"),
        "Used, Catalog notes, finished"
    );
    assert_eq!(
        name(&app, "id:rp-log-entry >> nth=1"),
        "Notice, Cache unavailable"
    );
}

#[test]
fn activity_opens_local_files_for_the_exact_shell_attempt() {
    let dir = TempDir::new().unwrap();
    let mut app = launch(
        &dir,
        r#"id: release
meta: {bruk: {name: Release}}
initial: Report
states:
  Report:
    invoke:
      id: report
      src: bruk.shell
      input:
        command: 'printf "Local report" > "$BRUK_OUTPUT_DIR/report"; printf checked'
        artifacts: {outputs: {report: {path: report, media_type: text/plain}}}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    crate::common::wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log-files").unwrap();
    app.press("id:rp-log-files").unwrap();
    app.wait_for("id:rp-log >> id:wf-artifact-0-preview")
        .unwrap();
    app.press("id:rp-log >> id:wf-artifact-0-preview").unwrap();
    app.wait_for("id:rp-log >> text:Local report").unwrap();
}

#[test]
fn live_activity_follows_the_latest_entry_in_an_earlier_group() {
    let mut run = in_progress();
    log(&mut run, 100);
    let mut first = run.steps[0].clone();
    first.transcript = vec![call("First task", 0)];
    run.steps.insert(0, first);
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log >> text:Check 99").unwrap();
    run.steps[0].transcript.push(call("Back in first", 110));
    refresh(&mut app, &dir, run);
    app.wait_for("id:rp-log >> text:Back in first").unwrap();
    Layout::of(app.screen())
        .assert_inside("id:rp-log >> text:Back in first", "id:rp-activity-list");
}
