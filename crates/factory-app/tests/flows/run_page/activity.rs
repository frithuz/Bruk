use super::*;
use factory_workflows::{
    StepTranscriptEntry as Entry, ToolStatusTone as Tone,
    output::{Failure, StoragePause},
    run_facts::RunFact,
};

pub(crate) fn call(name: &str, number: u64) -> Entry {
    let mut entry = recorded_tool(name, true);
    let record = entry.metadata().as_mut().unwrap();
    record.initial.sequence = number;
    record.updated = record.initial;
    entry
}

fn log(run: &mut WorkflowRunViewData, n: u64) {
    run.steps[0].transcript = (0..n).map(|i| call(&format!("Check {i}"), i)).collect();
}
pub(crate) fn name(app: &App, item: &str) -> String {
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
    app.wait_for("id:rp-log-entry >> nth=0 >> text:/Incomplete capture/")
        .unwrap();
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
    assert!(
        !app.screen()
            .matches("id:rp-still-to-come >> text:launch_error")
            .unwrap()
    );
    assert!(!app.screen().matches("id:rp-entry-time").unwrap());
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

pub(crate) fn output_app(dir: &TempDir, command: &str) -> (App, String) {
    let workflow = format!(
        r#"id: release
meta: {{bruk: {{name: Release}}}}
initial: Report
states:
  Report:
    invoke:
      id: report
      src: bruk.shell
      input:
        command: |-
          {command}
      onDone: {{target: done}}
  done: {{type: final}}
"#
    );
    let mut app = launch(dir, &workflow);
    let run = crate::common::wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log-entry").unwrap();
    (app, run)
}

#[test]
fn real_shell_opens_in_place_and_copy_reads_clean_streams_and_the_command() {
    let dir = TempDir::new().unwrap();
    let command = r"printf '\033[31mchecked\033[0m\n'; printf 'other stream\n' >&2";
    let (mut app, _) = output_app(&dir, command);
    let row = "id:rp-log-entry";
    app.tab_to(row);
    app.press_key("space").unwrap();
    app.wait_for("id:rp-output >> text:checked").unwrap();
    app.wait_for("id:rp-open-entry >> text:Bruk shows both streams in the order it received them.")
        .unwrap();
    assert!(app.has_focus_ring(row));
    assert!(
        app.screen()
            .accessibility_state(row)
            .unwrap()
            .expanded
            .unwrap()
    );
    for label in [
        "Folder",
        "Command",
        "Standard output",
        "Standard error",
        "other stream",
    ] {
        app.wait_for(&format!("id:rp-output >> text:{label}"))
            .unwrap();
    }
    app.press("id:rp-copy-command").unwrap();
    app.wait_for("id:rp-open-entry >> text:Copied.").unwrap();
    assert_eq!(app.screen().clipboard(), Some(command));
    app.press("id:rp-copy-output").unwrap();
    app.wait_for("id:rp-open-entry >> text:Copied.").unwrap();
    let copy = app.screen().clipboard().unwrap();
    assert!(
        copy == "checked\nother stream\n" || copy == "other stream\nchecked\n",
        "{copy:?}"
    );
    app.press(row).unwrap();
    assert!(!app.screen().matches("id:rp-open-entry").unwrap());
}

#[test]
fn multiple_rows_stay_open_through_a_refresh_and_reentering_activity() {
    let mut run = fixture(1);
    run.steps[0].transcript = vec![
        tool("unrecorded"),
        Entry::AgentTurn {
            record: None,
            badge: "Agent".into(),
            attempt_banner: None,
            body: "Message with **formatting**".into(),
        },
    ];
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    let first = "id:rp-log-entry >> nth=0";
    app.press(first).unwrap();
    app.wait_for("Full output was never recorded.").unwrap();
    app.press("id:rp-log-entry >> nth=1").unwrap();
    app.press("id:rp-copy-message").unwrap();
    app.wait_for("Copied.").unwrap();
    assert_eq!(
        app.screen().clipboard(),
        Some("Message with **formatting**")
    );
    run.steps[0].transcript.push(tool("extra"));
    refresh(&mut app, &dir, run);
    assert_eq!(app.screen().count("id:rp-open-entry").unwrap(), 2);
    app.press_key("mod+1").unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-preview >> text:unrecorded").unwrap();
    assert_eq!(app.screen().count("id:rp-open-entry").unwrap(), 2);
}

#[test]
fn removing_output_during_a_read_invalidates_the_visible_result_and_copy() {
    let dir = TempDir::new().unwrap();
    let (mut app, _) = output_app(&dir, "printf retained");
    app.press("id:rp-log-entry").unwrap();
    app.wait_for("id:rp-output >> text:retained").unwrap();
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    db.clean_tool_output(
        factory_types::current_unix_seconds(),
        &db.tool_output_usage().unwrap(),
    )
    .unwrap();
    app.press("id:rp-copy-output").unwrap();
    app.wait_until("copy rejected", std::time::Duration::from_secs(5), |s| {
        s.texts()
            .iter()
            .any(|s| s.starts_with("Couldn’t copy. Output removed"))
    })
    .unwrap();
    assert!(app.screen().clipboard().is_none());
    app.press_key("alt+mod+r").unwrap();
    app.wait_for("id:rp-preview").unwrap();
    app.wait_until("removed", std::time::Duration::from_secs(5), |s| {
        s.texts()
            .iter()
            .any(|s| s.starts_with("Output removed by the operator"))
    })
    .unwrap();
    assert!(!app.screen().matches("id:rp-output").unwrap());
}
#[test]
fn empty_expired_and_unreadable_output_have_distinct_explanations() {
    let dir = TempDir::new().unwrap();
    let (mut app, _) = output_app(&dir, "true");
    app.press("id:rp-log-entry").unwrap();
    app.wait_for("Completed with no output.").unwrap();
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    db.sweep_tool_output(factory_types::current_unix_seconds() + 120 * 86400)
        .unwrap();
    app.press_key("alt+mod+r").unwrap();
    app.wait_for("Output expired after 30 days.").unwrap();
    app.wait_for("id:rp-preview").unwrap();
    drop(app);
    let dir = TempDir::new().unwrap();
    let (mut app, _) = output_app(&dir, "printf available");
    let root = dir.path().join("tool-output");
    let file = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().len() == 32)
        .unwrap()
        .path();
    let saved = root.join("backup");
    std::fs::rename(&file, &saved).unwrap();
    app.press("id:rp-log-entry").unwrap();
    app.wait_for("Couldn’t read the saved output.").unwrap();
    app.wait_for("id:rp-preview").unwrap();
    std::fs::rename(saved, file).unwrap();
    app.press("id:rp-read-again").unwrap();
    app.wait_for("id:rp-output >> text:available").unwrap();
}

#[test]
fn end_and_copy_include_the_last_line_of_twenty_megabytes() {
    let dir = TempDir::new().unwrap();
    let command = r"printf 'first\n'; head -c 10485760 /dev/zero | tr '\000' 'a'; printf '\nmiddle\n'; head -c 10485760 /dev/zero | tr '\000' 'b'; printf '\nlast\n'";
    let (mut app, _) = output_app(&dir, command);
    app.tab_to("id:rp-log-entry");
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-result-pages >> text:first").unwrap();
    assert!(app.screen().count("id:rp-output-text").unwrap() < 120);
    app.tab_to("id:rp-output");
    let mut middle = false;
    let selector = "id:rp-result-pages >> text:middle";
    for _ in 0..900 {
        app.press_key("pagedown").unwrap();
        if app.screen().matches("id:rp-loading-output").unwrap() {
            app.wait_for_gone("id:rp-loading-output", crate::common::RUN_WAIT)
                .unwrap();
        }
        if app.screen().matches(selector).unwrap() {
            let frame = Layout::of(app.screen());
            if frame
                .edges(selector)
                .is_inside(&frame.edges("id:rp-result-pages"))
            {
                middle = true;
                break;
            }
        }
    }
    assert!(middle, "Page Down did not reach the middle of the result");
    app.press_key("end").unwrap();
    app.wait_until("last line", crate::common::RUN_WAIT, |s| {
        s.texts().iter().any(|t| t.ends_with("last"))
    })
    .unwrap();
    app.press_key("home").unwrap();
    app.wait_for("id:rp-result-pages >> text:first").unwrap();
    app.press("id:rp-copy-output").unwrap();
    app.wait_for_within("Copied.", crate::common::RUN_WAIT)
        .unwrap();
    let text = app.screen().clipboard().unwrap();
    assert!(text.starts_with("first\n"));
    assert!(text.ends_with("\nlast\n"));
    assert!(text.contains("aaa\nmiddle\nbbb"));
    assert_eq!(
        text.len(),
        20 * 1024 * 1024 + "first\n\nmiddle\n\nlast\n".len()
    );
}

fn choose(app: &mut App, field: &str, label: &str) {
    app.press(field).unwrap();
    let choice = format!("role:option[{label}]");
    app.wait_for(&choice).unwrap();
    app.press(&choice).unwrap();
}

fn filters_fixture() -> WorkflowRunViewData {
    let mut run = in_progress();
    let mut first = recorded_tool("cargo test", false);
    if let Entry::ToolCall { output_lines, .. } = &mut first {
        output_lines.push(factory_workflows::TerminalLine {
            badge: None,
            badge_tone: factory_workflows::TerminalBadgeTone::Info,
            text: "Expected ΔPAYMENTS".to_owned(),
            muted_suffix: None,
        });
    }
    run.steps[0].transcript = vec![
        first,
        Entry::Notice {
            message: "payments warning".into(),
            record: None,
        },
        call("deploy", 3),
    ];
    let mut other = run.steps[0].clone();
    other.title = "Ship".into();
    other.number = 2;
    other.node_path = "send/release".parse().unwrap();
    other.transcript = vec![
        tool("payments"),
        Entry::UserSteering {
            record: None,
            message: "Ship payments".into(),
        },
    ];
    run.steps.push(other);
    let mut again = run.steps[0].clone();
    again.transcript = vec![tool("VERIFY payments")];
    again.number = 3;
    run.steps.push(again);
    run
}
#[test]
fn filters_combine_across_tries_and_do_not_hide_calls_on_a_fresh_entry() {
    let mut run = filters_fixture();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    app.wait_for("Showing 6 of 6 entries").unwrap();
    app.press_key("mod+f").unwrap();
    app.press_key("p").unwrap();
    let input = "id:rp-find";
    assert_eq!(app.screen().input_text(input).unwrap(), Some("p"));
    app.type_text(input, "aymEnts").unwrap();
    app.wait_for("Showing 5 of 6 entries").unwrap();
    choose(&mut app, "id:rp-step-filter", "1 · Read the issue");
    app.wait_for("Showing 3 of 6 entries").unwrap();
    choose(&mut app, "id:rp-kind-filter", "Commands");
    app.wait_for("Showing 2 of 6 entries").unwrap();
    assert_eq!(app.screen().count("id:rp-log-heading").unwrap(), 2);
    assert_eq!(app.screen().count("id:rp-search-hit").unwrap(), 2);
    assert!(name(&app, "id:rp-log-entry >> nth=0").contains("Expected ΔPAYMENTS"));
    assert!(name(&app, "id:rp-activity").contains("4 tool calls"));
    run.steps[0].transcript.push(tool("unrelated"));
    refresh(&mut app, &dir, run);
    app.wait_for("Showing 2 of 7 entries").unwrap();
    app.press("id:rp-activity").unwrap();
    app.wait_for("Showing 7 of 7 entries").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("Showing 2 of 7 entries").unwrap();
    assert_eq!(app.screen().input_text(input).unwrap(), Some("paymEnts"));
    app.type_text(input, "missing").unwrap();
    app.wait_for("No matching entries.").unwrap();
    assert_eq!(app.screen().count("id:rp-log-heading").unwrap(), 0);
    app.press("id:rp-clear-filters").unwrap();
    app.wait_for("Showing 7 of 7 entries").unwrap();
}

#[test]
fn problems_include_nonzero_exits_running_is_separate_and_a_direct_entry_is_visible() {
    let dir = setup(filters_fixture());
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    choose(&mut app, "id:rp-kind-filter", "Problems");
    app.wait_for("Showing 2 of 6 entries").unwrap();
    app.wait_for("id:rp-log >> text:cargo test").unwrap();
    app.wait_for("id:rp-log >> text:payments warning").unwrap();
    choose(&mut app, "id:rp-kind-filter", "Running now");
    app.wait_for("Showing 1 of 6 entries").unwrap();
    app.wait_for("id:rp-log >> text:deploy").unwrap();
    choose(&mut app, "id:rp-kind-filter", "Messages");
    app.wait_for("id:rp-log >> text:Ship payments").unwrap();
    app.press("id:rp-latest >> role:button[Ran deploy  Running]")
        .unwrap();
    app.wait_for("id:rp-log >> text:deploy").unwrap();
    app.wait_for("Showing 6 of 6 entries").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("Showing 1 of 6 entries").unwrap();
}

fn child(name: &str, entries: Vec<Entry>) -> Entry {
    let mut run = factory_types::SubagentRun::started(name, "helper", name, "Check tests", false);
    run.entries = entries;
    Entry::Subagent { record: None, run }
}

#[test]
fn an_offscreen_nested_call_is_open_focused_and_named_by_both_owners() {
    for keyboard in [false, true] {
        let mut run = in_progress();
        let task = call("Unit tests", 2);
        let mut transcript = (0..160)
            .map(|i| tool(&format!("Setup {i}")))
            .collect::<Vec<_>>();
        transcript.insert(58, child("Dev", vec![child("Reader", vec![task])]));
        run.steps[0].transcript = transcript;
        let dir = setup(run);
        let mut app = start(&dir);
        if keyboard {
            app.tab_to("id:rp-current-call");
            app.press_key("space").unwrap();
        } else {
            app.press("id:rp-current-call").unwrap();
        }
        let preview = "id:rp-open-entry >> text:Unit tests";
        app.wait_for(preview).unwrap();
        let list = "id:rp-activity-list";
        Layout::of(app.screen()).assert_inside("id:rp-log-entry >> text:Unit tests", list);
        let selected = (0..app.screen().count("id:rp-log-entry").unwrap())
            .map(|i| format!("id:rp-log-entry >> nth={i}"))
            .find(|s| app.screen().accessibility_state(s).unwrap().expanded == Some(true))
            .unwrap();
        assert!(name(&app, &selected).contains("Dev (Dev) › Reader (Reader), Ran, Unit tests"));
        if keyboard {
            assert!(app.has_focus_ring(&selected));
        }
        app.press_key("space").unwrap();
        app.settle();
        assert!(!app.screen().matches(preview).unwrap());
        app.press(&selected).unwrap();
        app.wait_for(preview).unwrap();
    }
}

#[test]
fn wait_reports_keep_simultaneous_children_distinct_with_search_and_technical_links() {
    use factory_types::{SubagentStatus, SubagentWait};
    let mut run = in_progress();
    let mut reader = child("Ada", vec![call("one", 1), call("three", 3)]);
    let mut reviewer = child("Sam", vec![call("two", 2)]);
    let Entry::Subagent { run: a, .. } = &mut reader else {
        unreachable!()
    };
    let Entry::Subagent { run: b, .. } = &mut reviewer else {
        unreachable!()
    };
    a.report = "No regressions".into();
    a.status = SubagentStatus::Finished;
    a.duration_ms = Some(3050);
    let wait = Entry::SubagentWait {
        record: None,
        wait: SubagentWait {
            reported: vec![a.to_ref()],
            still_running: vec![b.to_ref()],
            ..Default::default()
        },
    };
    run.steps[0].transcript = vec![reader, reviewer, wait];
    let dir = setup(run);
    let mut app = start(&dir);
    app.press("id:rp-technical").unwrap();
    app.press("id:wf-inspector-subagent-Ada").unwrap();
    app.wait_for("id:rp-open-entry >> text:Check tests\nNo regressions")
        .unwrap();
    assert!(name(&app, "id:rp-log-entry >> nth=0").contains("finished · 0:03 · 2 tool calls"));
    app.press("id:rp-log-entry >> nth=5").unwrap();
    app.wait_for("id:rp-log >> text:Reported: Ada (Ada) (finished)\nStill running: Sam (Sam) (running)\nAda (Ada)\nNo regressions")
        .unwrap();
    choose(&mut app, "id:rp-kind-filter", "Commands");
    app.type_text("id:rp-find", "ada").unwrap();
    app.wait_for("Showing 2 of 6 entries").unwrap();
    for (n, word) in ["one", "three"].iter().enumerate() {
        let row = format!("id:rp-log-entry >> nth={n}");
        assert!(name(&app, &row).contains(&format!("Ada (Ada), Ran, {word}")));
    }
}

#[test]
fn child_status_names_keep_queue_time_separate_from_running_time() {
    use factory_types::SubagentStatus::*;
    let mut run = in_progress();
    let cases = [Queued, Running, Finished, Failed, Stopped];
    run.steps[0].transcript = cases
        .iter()
        .enumerate()
        .map(|(i, &status)| {
            let mut entry = child(&format!("Child {i}"), vec![]);
            let Entry::Subagent { run, record } = &mut entry else {
                unreachable!()
            };
            run.status = status;
            *record = call("ignored", i as u64).metadata().take();
            entry
        })
        .collect();
    let dir = setup(run);
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log >> id:rp-elapsed").unwrap();
    assert_eq!(app.screen().count("id:rp-log >> id:rp-elapsed").unwrap(), 1);
    for (i, status) in cases.iter().enumerate() {
        let row = format!("id:rp-log-entry >> nth={i}");
        let words = name(&app, &row);
        assert!(
            words.contains(&format!("Check tests, {} · 0 tool calls", status.label())),
            "{words}"
        );
    }
}

#[test]
fn missing_destination_never_opens_a_nearby_call_and_escape_restores_the_launch_control() {
    let dir = setup(filters_fixture());
    let mut app = start(&dir);
    app.tab_to("id:rp-activity");
    app.press_key("alt+mod+m").unwrap();
    app.wait_for("This entry is no longer available.").unwrap();
    assert!(app.has_focus_ring("id:rp-activity-heading"));
    assert!(!app.screen().matches("id:rp-open-entry").unwrap());
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
    assert!(app.has_focus_ring("id:rp-activity"));
    app.press_key("space").unwrap();
    app.wait_for("id:rp-log").unwrap();
    assert!(app.has_focus_ring("id:rp-activity-heading"));
    app.press("id:rp-kind-filter").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-log").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
}

#[test]
fn an_activity_origin_restores_its_filter_scroll_and_only_the_rows_opened_there() {
    let mut run = in_progress();
    log(&mut run, 150);
    let dir = setup(run);
    let mut app = start(&dir);
    app.press_key("mod+4").unwrap();
    choose(&mut app, "id:rp-kind-filter", "Commands");
    let list = "id:rp-activity-list";
    app.scroll(list, px(1400.)).unwrap();
    app.settle();
    let row = "id:rp-log-entry >> nth=6";
    let before = name(&app, row);
    app.press(row).unwrap();
    app.wait_for("id:rp-open-entry").unwrap();
    let top = Layout::of(app.screen()).edges("id:rp-open-entry").top;
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log >> text:Check 149").unwrap();
    app.press("id:rp-latest >> role:button[Ran Check 149  Running]")
        .unwrap();
    app.wait_for("id:rp-open-entry >> text:Check 149").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-log >> text:Check 149").unwrap();
    assert!(
        !app.screen()
            .matches("id:rp-open-entry >> text:Check 149")
            .unwrap()
    );
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-clear-filters").unwrap();
    app.wait_for("id:rp-open-entry").unwrap();
    let target = before.split(", ").nth(2).unwrap();
    app.wait_for(&format!("id:rp-open-entry >> text:{target}"))
        .unwrap();
    let now = Layout::of(app.screen()).edges("id:rp-open-entry").top;
    assert!((now - top).abs() <= 1., "{target} at {now} was at {top}");
}

#[test]
fn back_after_a_latest_call_link_restores_the_keyboard_origin_and_selection() {
    let mut run = in_progress();
    run.steps[0].transcript = vec![call("Keep this", 5)];
    let dir = setup(run);
    let mut app = start(&dir);
    let origin = "id:rp-current-call";
    app.tab_to(origin);
    app.press_key("space").unwrap();
    app.wait_for("id:rp-open-entry >> text:Keep this").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(origin).unwrap();
    assert!(app.has_focus_ring(origin));
}

#[test]
fn failure_link_requires_explicit_evidence_and_the_diagnostic_remains_available() {
    for operation in [true, false] {
        let mut run = in_progress();
        run.execution_state = RunExecutionState::Failed;
        run.steps[0].status = RunStepStatus::Failed;
        if operation {
            run.steps[0].step_kind = "shell_command".into();
        }
        let mut failed = recorded_tool("Failed command", false);
        failed.metadata().as_mut().unwrap().step_error = operation;
        let diagnostic = Entry::Failure {
            record: call("diagnostic", 2).metadata().take(),
            message: "Missing permission to open this file".into(),
        };
        run.steps[0].transcript = vec![failed, diagnostic];
        let dir = setup(run);
        let mut app = start(&dir);
        let action = "id:rp-failed-call";
        assert_eq!(app.screen().matches(action).unwrap(), operation);
        if operation {
            app.press(action).unwrap();
            app.wait_for("id:rp-open-entry >> text:Failed command")
                .unwrap();
            app.press_key("escape").unwrap();
        }
        app.tab_to("id:rp-diagnostic");
        app.press_key("space").unwrap();
        app.wait_for("id:rp-open-entry >> text:Missing permission to open this file")
            .unwrap();
        assert!(app.has_focus_ring("id:rp-log-entry >> nth=1"));
    }
}

#[test]
fn failure_link_opens_the_command_that_took_the_failure_exit() {
    let dir = TempDir::new().unwrap();
    let mut app = launch(
        &dir,
        r#"id: release
meta: {bruk: {name: Release}}
initial: Work
states:
  Work:
    invoke:
      id: work
      src: bruk.shell
      input:
        command: 'printf missing-dependency; exit 9'
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: failed
  failed:
    invoke: {id: fail_result, src: bruk.fail, input: {message: Check failed}}
  done: {type: final}
"#,
    );
    let run = crate::common::wait_for_run_saved(&mut app, 1, RunExecutionState::Failed);
    let run = ProjectDatabase::open(dir.path().join("factory.db"))
        .unwrap()
        .get_workflow_run_by_id(&run)
        .unwrap()
        .unwrap();
    let d = factory_workflows::run_description::Description::from_view(&run.view);
    assert!(
        d.failure_evidence(&run.view).call.is_some(),
        "{:?} {:?} {:?} {:?}",
        d.visits,
        run.view.active_step_index,
        run.view.facts.route.taken,
        d.entries
    );
    app.press("id:rp-failed-call").unwrap();
    app.wait_for("id:rp-output >> text:missing-dependency")
        .unwrap();
}

#[test]
fn keyboard_moves_to_undrawn_calls_with_a_native_name_and_expands_after_scrolling() {
    let mut run = in_progress();
    log(&mut run, 400);
    let dir = setup(run);
    let mut app = start(&dir);
    app.tab_to("id:rp-activity");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-log >> text:Check 399").unwrap();
    assert!(!app.screen().matches("id:rp-log >> text:Check 0").unwrap());
    for (key, n) in [
        ("home", 0),
        ("down", 1),
        ("pagedown", 9),
        ("end", 399),
        ("up", 398),
        ("pageup", 390),
    ] {
        app.press_key(key).unwrap();
        let target = format!("Check {n}");
        let selector = format!("id:rp-log-entry >> text:{target}");
        app.wait_for(&selector).unwrap();
        let focus = (0..app.screen().count("id:rp-log-entry").unwrap())
            .map(|i| format!("id:rp-log-entry >> nth={i}"))
            .find(|s| app.has_focus_ring(s))
            .unwrap();
        assert!(name(&app, &focus).contains(&format!("Ran, {target},")));
        Layout::of(app.screen()).assert_inside(&selector, "id:rp-activity-list");
    }
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-open-entry >> text:Check 390").unwrap();
}

#[test]
fn nested_replacements_keep_the_original_identity_and_the_step_error() {
    let mut run = in_progress();
    let mut reader = child("Ada", vec![]);
    let parent = call("helper", 1).metadata().take().unwrap();
    let mut tool = call("initial", 2);
    let m = tool.metadata().as_mut().unwrap();
    m.parent = Some(parent.id);
    m.child = Some("Ada".into());
    let Entry::Subagent { run: a, record } = &mut reader else {
        unreachable!()
    };
    *record = Some(parent);
    a.entries.push(tool.clone());
    run.steps[0].transcript = vec![child("Sam", vec![reader])];
    let m = tool.metadata().as_mut().unwrap();
    m.updated.sequence = 4;
    m.step_error = true;
    assert!(run.steps[0].replace_entry(&tool));
    let d = factory_workflows::run_description::Description::from_view(&run);
    let updated = d.entries[2].get(&run).unwrap().record().unwrap();
    assert!(updated.step_error);
    assert_eq!(updated.initial.sequence, 2);
    assert_eq!(updated.updated.sequence, 4);
    assert_eq!(Some(updated.id), tool.id());
}
