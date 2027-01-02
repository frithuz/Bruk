//! Run with the release command in the parent module. The page is
//! mounted directly until the final cutover, on the same desktop
//! harness with exactly the baseline's large saved-run data.
use super::{fixture, save};
use crate::common::{App, Layout, start_window};
use factory_store::{self as store, run_page as nav};
use factory_ui_workflows::run_page::run_page_view;
use factory_workflows::{StepTranscriptEntry as Entry, WorkflowRunViewData};
use nsh_core::{
    element::{Root, desktop::window},
    prelude::*,
};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn large() -> WorkflowRunViewData {
    fixture("Large run", None, &[("review/inspect", 125); 40])
}

#[component]
fn Measured() -> impl IntoElement {
    let tick = signal(0u64);
    store::watch_window_for_module_views();
    nsh_core::element::on_key("mod+f", |_| nav::find());
    window().id("bench").content(move || {
        view()
            .flex_1()
            .child(when(
                || store::active_view() == store::ActiveView::WorkflowRun,
                run_page_view,
            ))
            .child(when(
                || store::active_view() == store::ActiveView::RunHistory,
                factory_ui_workflows::runs::run_history_view,
            ))
            .child(
                view()
                    .flex_row()
                    .child(
                        nsh_base::button()
                            .test_id("history")
                            .on_press(|| store::open_run_history_for_project(1))
                            .child(text("History")),
                    )
                    .child(
                        nsh_base::button()
                            .test_id("replace")
                            .on_press(move || {
                                let i = tick.get_untracked() + 1;
                                tick.set(i);
                                replace(i);
                            })
                            .child(text("Update")),
                    ),
            )
    })
}

fn elapsed(f: impl FnOnce()) -> u128 {
    let start = Instant::now();
    f();
    start.elapsed().as_micros()
}

fn report(label: &str, times: &mut [u128]) -> u128 {
    times.sort_unstable();
    let longest = *times.last().unwrap();
    println!(
        "{label} (µs) n={} median={} max={longest}",
        times.len(),
        times[times.len() / 2]
    );
    longest
}

fn assert_drawn(app: &App) {
    let n = app.screen().count("id:rp-log-entry").unwrap();
    assert!((1..150).contains(&n), "rendered {n} rows");
}

#[test]
#[ignore = "release measurement"]
fn large_saved_run() {
    let dir = TempDir::new().unwrap();
    let path = save(&dir, large());
    let mut app = start_window(Root::new::<Measured>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner)
    });
    // The baseline first opens history and waits for its row.
    // Do not charge application startup to the first press here.
    let startup = elapsed(|| {
        app.press("id:history").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        app.wait_until_idle().unwrap();
    });
    println!("initial window ready in {startup} µs");
    let mut paints = vec![];
    let mut opens = vec![];
    let mut returns = vec![];
    let mut scrolls = vec![];
    let mut typing = vec![];
    let mut results = vec![];
    for _ in 0..6 {
        paints.push(elapsed(|| {
            app.press("id:runs-row-1").unwrap();
            app.wait_for("id:rp-story-scroll").unwrap();
        }));
        for pass in 0..2 {
            opens.push(elapsed(|| {
                app.press("id:rp-activity").unwrap();
                app.wait_for("id:rp-log >> text:src/step_39/source_124.rs")
                    .unwrap();
            }));
            assert_drawn(&app);
            if pass == 0 {
                for delta in [-10.; 10].into_iter().chain([10.; 10]) {
                    scrolls.push(elapsed(|| {
                        app.scroll("id:rp-activity-list", px(delta)).unwrap()
                    }));
                }
            }
            if pass == 1 {
                app.press_key("mod+f").unwrap();
                let mut typed = String::new();
                for (c, count) in [
                    ("s", 4960),
                    ("o", 4960),
                    ("u", 4960),
                    ("r", 4960),
                    ("c", 4960),
                    ("e", 4960),
                ] {
                    typed.push_str(c);
                    let start = Instant::now();
                    app.press_key(c).unwrap();
                    assert_eq!(
                        app.screen().input_text("id:rp-find").unwrap(),
                        Some(typed.as_str())
                    );
                    typing.push(start.elapsed().as_micros());
                    app.wait_for(&format!("Showing {count} of 5000 entries"))
                        .unwrap();
                    results.push(start.elapsed().as_micros());
                }
            }
            returns.push(elapsed(|| {
                app.press("id:rp-back").unwrap();
                app.wait_for("id:rp-story-scroll").unwrap();
            }));
        }
        app.press("id:history").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
    }
    println!(
        "cold Story={} µs cold Activity={} µs",
        paints.remove(0),
        opens[0]
    );
    report("warm Story", &mut paints);
    let initial = opens.remove(0);
    let open = report("warm Activity", &mut opens);
    report("Back to Story", &mut returns);
    let scroll = report("scroll", &mut scrolls);
    report("key to field", &mut typing);
    let find = report("key to results", &mut results);
    assert!(initial.max(open) < 300_000 && scroll <= 50_000 && find <= 200_000);
}

use factory_workflows::transcript::{EntryId, EntryRecord};

// The final top-level entry is visible on opening. Change only its
// preview so this measures the real replace path at the store boundary.
fn replace(i: u64) {
    let (mut entry, node_path) = nav::Active.with_untracked(|v| {
        (
            v.steps[39].transcript[118].clone(),
            v.steps[39].node_path.clone(),
        )
    });
    if let Entry::ToolCall {
        target,
        record: Some(m),
        ..
    } = &mut entry
    {
        *target = format!("Zebra preview {i}");
        m.updated.sequence = i + 5000;
    }
    nav::replay(factory_runner::RunnerEvent::TranscriptReplaced {
        step_index: 39,
        node_path,
        entry,
    });
}

#[test]
#[ignore = "release measurement"]
fn replacement_burst() {
    let dir = TempDir::new().unwrap();
    let mut run = large();
    let mut initial = EntryRecord::new(EntryId::new_v4());
    initial.initial.sequence = 4994;
    initial.updated = initial.initial;
    *run.steps[39].transcript[118].metadata() = Some(Box::new(initial));
    let path = save(&dir, run);
    let mut app = start_window(Root::new::<Measured>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner)
    });
    app.press("id:history").unwrap();
    app.wait_for("id:runs-row-1").unwrap();
    app.press("id:runs-row-1").unwrap();
    app.press("id:rp-activity").unwrap();
    let find = "id:rp-find";
    app.press_key("mod+f").unwrap();
    let mut input = String::new();
    let mut times = vec![];
    let mut keys = vec![];
    let start = Instant::now();
    for i in 1..=50 {
        let at = Duration::from_millis((i - 1) * 20);
        #[allow(
            clippy::disallowed_methods,
            reason = "the benchmark supplies exactly 50 events per wall-clock second"
        )]
        std::thread::sleep(at.saturating_sub(start.elapsed()));
        times.push(elapsed(|| {
            app.press("id:replace").unwrap();
            app.wait_for(&format!("id:rp-log-entry >> text:Zebra preview {i}"))
                .unwrap();
        }));
        if i % 10 == 0 {
            let c = ["z", "e", "b", "r", "a"][(i / 10 - 1) as usize];
            input.push_str(c);
            keys.push(elapsed(|| {
                app.press_key("mod+f").unwrap();
                app.press_key(c).unwrap();
                assert_eq!(app.screen().input_text(find).unwrap(), Some(input.as_str()));
                app.wait_for(&format!("id:rp-log-entry >> text:Zebra preview {i}"))
                    .unwrap();
            }));
        }
    }
    let wall = start.elapsed();
    println!("50 replacements and five keys took {wall:?}");
    report("replacement", &mut times);
    let key = report("Find during replacements", &mut keys);
    assert!(wall < Duration::from_millis(1100) && key < 200_000);
}

#[test]
#[ignore = "release measurement"]
fn jump_to_a_large_child_result() {
    use factory_core::ProjectDatabase;
    use factory_workflows::RunExecutionState;
    let dir = TempDir::new().unwrap();
    let mut app = crate::run_page::launch(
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
        command: |-
          printf 'first\n'; head -c 10485760 /dev/zero | tr '\000' 'a'; printf '\nmiddle\n'; head -c 10485760 /dev/zero | tr '\000' 'b'; printf '\nlast\n'
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let id = crate::common::wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    drop(app);
    let path = dir.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut saved = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let mut entry = saved.view.steps[0]
        .transcript
        .iter()
        .find(|e| matches!(e, Entry::ToolCall { .. }))
        .unwrap()
        .clone();
    let mut data = large();
    let Entry::Subagent { run, record } = &mut data.steps[12].transcript[119] else {
        unreachable!()
    };
    let parent = EntryRecord::new(EntryId::new_v4());
    let meta = entry.metadata().as_mut().unwrap();
    meta.parent = Some(parent.id);
    meta.child = Some(run.child_id.clone());
    *record = Some(Box::new(parent));
    run.entries[2] = entry;
    saved.view.steps = data.steps;
    saved.view.chart = None;
    saved.view.facts = Default::default();
    db.save_workflow_run(&saved).unwrap();
    drop(db);
    let mut app = start_window(Root::new::<crate::run_page::RunWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        store::open_workflow_run_by_id(&id);
    });
    app.tab_to("id:rp-current-call");
    let jump = elapsed(|| {
        app.press_key("space").unwrap();
        app.wait_for("id:rp-result-pages >> text:first").unwrap();
    });
    assert_drawn(&app);
    let active = (0..app.screen().count("id:rp-log-entry").unwrap())
        .map(|i| format!("id:rp-log-entry >> nth={i}"))
        .find(|s| app.has_focus_ring(s))
        .unwrap();
    let label = app
        .screen()
        .accessibility(Some(&active))
        .unwrap()
        .unwrap()
        .name;
    assert!(label.contains("Reviewer (review-12)"));
    Layout::of(app.screen()).assert_inside(&active, "id:rp-activity-list");
    let mut frames = vec![];
    for _ in 0..120 {
        frames.push(elapsed(|| {
            app.scroll("id:rp-result-pages", px(10.)).unwrap()
        }));
    }
    app.tab_to("id:rp-output");
    let end = elapsed(|| {
        app.press_key("end").unwrap();
        app.wait_until("last line", crate::common::RUN_WAIT, |s| {
            s.texts().iter().any(|v| v.ends_with("last"))
        })
        .unwrap();
    });
    println!(
        "offscreen child jump including first output page {jump} µs, End to last line {end} µs"
    );
    let scroll = report("20 MiB output scroll", &mut frames);
    assert!(scroll <= 50_000 && jump < 300_000);
}
