//! Compare the native controls with the replay. Only the workflow clock
//! advances while held by the script. The page clock is fixed per test.
use super::*;
use crate::run_page::{activity::name, selected};
use factory_workflows::run_description::{Description, map::Plan, timeline::Timeline};

pub(super) fn compare(app: &mut App, phase: &str, view: &View, start: i64, draft: &str) {
    let d = Description::from_view(view);
    let title = d.headline(view).text;
    let count = if d.calls == 1 {
        "1 tool call".to_string()
    } else {
        format!("{} tool calls", d.calls)
    };
    let check = |app: &App| {
        assert_eq!(name(app, "id:rp-headline"), title);
        assert_eq!(name(app, "id:rp-activity"), format!("Activity, {count}"));
        assert!(
            app.screen()
                .texts()
                .iter()
                .all(|t| !t.contains(provider::PRIVATE))
        );
    };
    if phase == "restart" {
        selected(app, "story")
    }
    app.press_key("mod+1").unwrap();
    check(app);
    let story = d.story_with_notes(view, now(), false, |_| draft.to_owned());
    for (id, words) in [
        ("so-far", story.past),
        ("right-now", story.now),
        ("next", story.next),
    ] {
        let selector = format!("id:rp-{id}-paragraph");
        if words.words.is_empty() {
            assert!(!app.screen().matches(&selector).unwrap());
        } else {
            assert_eq!(name(app, &selector), words.text());
        }
    }
    if let Some(v) = d.at_row(view.active_step_index) {
        assert_eq!(
            name(app, "id:rp-step-details"),
            format!("Step details, {}, {}", v.title, v.label())
        );
    }
    app.press_key("mod+2").unwrap();
    check(app);
    let plan = Plan::new(view, &d);
    assert!(plan.simple.is_none(), "{:?}", plan.simple);
    if app.screen().matches("id:rp-all-parts").unwrap() {
        app.press("id:rp-all-parts").unwrap();
    }
    for (id, stop) in plan.stops.iter().enumerate() {
        let words = name(app, &format!("id:rp-route-stop-{id}"));
        assert!(words.contains(&stop.title), "{words}");
        let mark = &plan.progress.marks[id];
        assert!(words.contains(mark.state.text()), "{words}");
        if mark.visits > 1 {
            let what = if mark.state == factory_workflows::run_description::map::State::Skipped {
                "earlier visits"
            } else {
                "tries"
            };
            assert!(
                words.contains(&format!("{} {what}", mark.visits)),
                "{words}"
            )
        }
    }
    if !plan.bypasses.is_empty() {
        app.press("id:rp-skipped-routes").unwrap();
        assert_eq!(
            app.screen().count("id:rp-skipped-route").unwrap(),
            plan.bypasses.len()
        );
        app.press("id:rp-skipped-routes").unwrap();
    }
    app.press_key("mod+3").unwrap();
    check(app);
    let time = Timeline::new(view, &d, Some(start * 1000), now());
    let mut bars = 0;
    for (i, row) in time.rows.iter().enumerate() {
        assert_eq!(
            name(app, &format!("id:rp-time-actor >> nth={i}")),
            row.actor.label()
        );
        for b in &row.bars {
            let v = &d.visits[b.visit];
            let words = name(app, &format!("id:rp-time-bar >> nth={bars}"));
            assert!(
                words.contains(&format!("{}, try {}.", v.title, v.ordinal)),
                "{words} expected {}",
                v.title
            );
            assert!(words.starts_with(&row.actor.label()), "{words}");
            bars += 1;
        }
    }
    assert_eq!(app.screen().count("id:rp-time-bar").unwrap(), bars);
    assert_eq!(
        app.screen().count("id:rp-untimed-try").unwrap(),
        time.untimed.len()
    );
    app.press_key("mod+4").unwrap();
    check(app);
    if matches!(phase, "gate" | "restart") {
        activity::check(app, view, &d);
    }
    app.press_key("mod+5").unwrap();
    changes(app, view, &d);
    app.press_key(if phase == "paused" { "mod+3" } else { "mod+1" })
        .unwrap();
}

fn changes(app: &mut App, view: &View, d: &Description) {
    let log = &view.facts.changes;
    let review = app.screen().matches("id:rp-reviewed-version").unwrap();
    let captured = if review {
        Some(log.gates.values().next().unwrap())
    } else {
        log.latest.as_ref()
    };
    let Some(s) = captured else {
        assert!(!app.screen().matches("id:rp-change-file").unwrap());
        return;
    };
    let change = d.change(view, s);
    assert_eq!(
        app.screen().count("id:rp-change-file").unwrap(),
        change.files
    );
    assert_eq!(
        app.screen().count("id:rp-change-part").unwrap(),
        change.parts.len()
    );
    for (n, part) in change.parts.iter().enumerate() {
        assert_eq!(
            name(app, &format!("id:rp-change-title >> nth={n}")),
            format!("{}. {}", n + 1, part.title)
        );
        for item in &part.files {
            let path = &item.recorded.file.path;
            assert_eq!(
                app.screen()
                    .count(&format!("id:rp-change-file >> text:{path}"))
                    .unwrap(),
                1
            );
            if path == "labels.txt" && !log.gates.is_empty() {
                assert!(part.title.starts_with("Compare findings"));
                assert!(
                    item.earlier
                        .iter()
                        .any(|s| s.contains("Implement the feature"))
                );
                let by = part.description.as_ref().unwrap();
                assert!(by.message.contains(provider::MESSAGE));
                app.wait_for(&format!("text:Described by {}", by.agent))
                    .unwrap();
                app.wait_for(&format!("text:Also changed by {}", item.earlier.join(", ")))
                    .unwrap();
                let last = "id:rp-change-file >> text:/reviewed final hunk/";
                if !app.screen().matches(last).unwrap() {
                    app.press("id:patch-more").unwrap();
                }
                app.wait_for(last).unwrap();
            }
        }
    }
}
