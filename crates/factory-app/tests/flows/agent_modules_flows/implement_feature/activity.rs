//! Follow the native focus ring through virtualized rows, including
//! entries further away than the list's rendering window.
use super::*;
use crate::run_page::activity::name;
use factory_workflows::{StepTranscriptEntry as Entry, run_description::Description};

fn focused(app: &App) -> String {
    (0..app.screen().count("id:rp-log-entry").unwrap())
        .map(|i| format!("id:rp-log-entry >> nth={i}"))
        .find(|s| app.has_focus_ring(s))
        .expect("expected an Activity entry to receive keyboard focus")
}

pub(super) fn check(app: &mut App, view: &View, d: &Description) {
    let mut calls = d
        .entries
        .iter()
        .filter_map(|l| {
            let entry = l.get(view)?;
            let Entry::ToolCall { target, .. } = entry else {
                return None;
            };
            Some((
                entry.record()?.initial,
                target.lines().next().unwrap(),
                entry.record()?.exit_code,
            ))
        })
        .collect::<Vec<_>>();
    calls.sort();
    let mut next = calls.iter().peekable();
    let mut diagnostic = false;
    let mut child = None;
    app.tab_to("id:rp-activity-heading");
    for n in 0..d.entries.len() {
        app.press_key(if n == 0 { "home" } else { "down" }).unwrap();
        let words = name(app, &focused(app));
        assert!(!words.contains(provider::PRIVATE));
        if words.contains(provider::DIAGNOSTIC) {
            assert!(words.contains("Notice"));
            diagnostic = true;
        }
        if let Some((_, label, code)) = next.peek()
            && words.contains(label)
        {
            if *code == Some(100) {
                assert!(words.contains("exit 100"), "{words}")
            }
            if *label == provider::CHILD {
                child = Some(n)
            }
            app.press_key("space").unwrap();
            app.wait_for("id:rp-open-entry").unwrap();
            app.press_key("space").unwrap();
            app.wait_for_gone("id:rp-open-entry", RUN_WAIT).unwrap();
            next.next();
        }
    }
    assert!(diagnostic);
    assert!(next.peek().is_none(), "unreachable calls {next:?}");
    for n in 0..=child.unwrap() {
        app.press_key(if n == 0 { "home" } else { "down" }).unwrap();
    }
    assert!(name(app, &focused(app)).contains(provider::CHILD));
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-result-pages >> text:/first sample/")
        .unwrap();
    app.tab_to("id:rp-output");
    app.press_key("end").unwrap();
    app.wait_until("end of the child's result", RUN_WAIT, |s| {
        s.texts().iter().any(|t| t.contains("last sample"))
    })
    .unwrap();
    app.press("id:rp-copy-output").unwrap();
    app.wait_for_within("id:rp-open-entry >> text:Copied.", RUN_WAIT)
        .unwrap();
    let copied = app.screen().clipboard().unwrap();
    let (_, rest) = copied.split_once("first sample").unwrap();
    let (first, second) = rest.split_once("middle sample").unwrap();
    let (last, _) = second.split_once("last sample").unwrap();
    assert_eq!(first.matches('a').count(), 2048 * 540);
    assert_eq!(last.matches('a').count(), 2048 * 540);
}
