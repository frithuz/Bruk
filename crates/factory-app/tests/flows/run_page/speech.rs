use super::*;

#[test]
fn concurrent_gates_reach_one_native_alert_without_taking_focus() {
    let mut r = in_progress();
    let d = setup(r.clone());
    let mut app = start(&d);
    app.tab_to("id:wf-run-steer-input");
    for i in 1..=2 {
        r.steps.push(RunStepDetail {
            number: i + 1,
            node_path: format!("gate{i}/review").parse().unwrap(),
            title: format!("Read change {i}"),
            status: RunStepStatus::NeedsApproval,
            gate_id: Some(format!("original-{i}")),
            ..Default::default()
        });
    }
    refresh(&mut app, &d, r);
    app.wait_for("id:rp-alert").unwrap();
    let alert = app
        .screen()
        .accessibility(Some("id:rp-alert"))
        .unwrap()
        .unwrap();
    assert_eq!(alert.role, Some(AccessibilityRole::Alert));
    assert!(alert.name.contains("Read change 1") && alert.name.contains("Read change 2"));
    app.press_key("a").unwrap();
    assert_eq!(
        app.screen().input_text("id:wf-run-steer-input").unwrap(),
        Some("a")
    );
}

#[test]
fn a_burst_of_implement_feature_steps_speaks_the_latest_headline_once() {
    use nsh_core::{Command, MountItem};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    let mut r = route::feature();
    let d = setup(r.clone());
    let mut app = start(&d);
    let heard = Arc::new(Mutex::new(Vec::<String>::new()));
    let messages = heard.clone();
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let MountItem::Command {
                command: Command::Announce(words),
                ..
            } = item
            {
                messages.lock().unwrap().push(words.to_string());
            }
        }
    });
    for (path, title) in [
        ("green/green", "Fix the tests"),
        ("refactor/refactor", "Simplify"),
    ] {
        route::advance(&mut r, path, title);
        refresh(&mut app, &d, r.clone());
    }
    let latest = activity::name(&app, "id:rp-headline");
    app.run_for(Duration::from_secs(1)).unwrap();
    assert_eq!(std::mem::take(&mut *heard.lock().unwrap()), [latest]);
    app.press_key("mod+2").unwrap();
    for i in 1..=6 {
        r.steps[r.active_step_index]
            .transcript
            .push(activity::call("Test", i));
        refresh(&mut app, &d, r.clone());
    }
    app.press_key("mod+3").unwrap();
    app.fast_forward(Duration::from_secs(125)).unwrap();
    assert!(heard.lock().unwrap().is_empty());
    assert!(!app.screen().matches("id:rp-alert").unwrap());
    r.execution_state = RunExecutionState::Succeeded;
    r.steps[r.active_step_index].status = RunStepStatus::Done;
    refresh(&mut app, &d, r);
    app.run_for(Duration::from_secs(1)).unwrap();
    assert_eq!(
        *heard.lock().unwrap(),
        [activity::name(&app, "id:rp-headline")]
    );
}

#[test]
fn heading_navigation_lists_and_table_keep_distinct_controls() {
    let dir = setup(timeline::busy());
    let mut app = start(&dir);
    let role = |a: &App, selector: &str, expected| {
        let node = a.screen().accessibility(Some(selector)).unwrap().unwrap();
        assert_eq!(node.role, Some(expected), "{node:?}");
    };
    role(&app, "id:rp-headline", AccessibilityRole::Header);
    role(&app, "id:rp-step-details", AccessibilityRole::Header);
    app.press_key("mod+2").unwrap();
    role(&app, "id:rp-map >> nth=0", AccessibilityRole::List);
    role(&app, "id:rp-route-heading", AccessibilityRole::Header);
    let first = activity::name(&app, "id:rp-route-stop-0");
    assert!(first.starts_with("Stop 1 of "), "{first}");
    app.press_key("mod+3").unwrap();
    role(&app, "id:rp-time-heading", AccessibilityRole::Header);
    role(&app, "id:rp-time-table", AccessibilityRole::Table);
    role(&app, "id:rp-time-row >> nth=0", AccessibilityRole::Row);
    role(&app, "id:rp-plot >> nth=0", AccessibilityRole::Cell);
    for i in [0, 1] {
        let bar = format!("id:rp-time-bar >> nth={i}");
        role(&app, &bar, AccessibilityRole::Button);
        let name = activity::name(&app, &bar);
        assert!(name.contains("try") && name.contains("Started"), "{name}");
    }
    app.press_key("mod+4").unwrap();
    role(&app, "id:rp-activity-heading", AccessibilityRole::Header);
}
