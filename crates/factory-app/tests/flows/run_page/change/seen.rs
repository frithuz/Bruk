use super::*;

const CHECK: &str = "id:rp-seen";
const FOLD: &str = "id:rp-fold-part";

#[test]
fn the_checkbox_keeps_focus_and_the_reopened_part_stays_seen() {
    let dir = setup(edited_run());
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("text:0 of 1 part seen").unwrap();
    assert_eq!(
        app.screen()
            .accessibility(Some(CHECK))
            .unwrap()
            .unwrap()
            .name,
        "Seen · Part 1. Read the issue"
    );
    app.tab_to(CHECK);
    app.press_key("space").unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
    assert!(app.has_focus_ring(CHECK));
    assert!(!app.screen().matches("id:rp-description").unwrap());
    assert!(!app.screen().matches("id:rp-change-file").unwrap());
    app.press_key("shift+tab").unwrap();
    assert!(app.has_focus_ring(FOLD));
    app.press_key("space").unwrap();
    app.wait_for("id:rp-change-file").unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
    app.press_key("mod+1").unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
    app.wait_for("id:rp-change-file").unwrap();
    drop(app);
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
    assert!(!app.screen().matches("id:rp-change-file").unwrap());
    app.press(CHECK).unwrap();
    app.wait_for("text:0 of 1 part seen").unwrap();
    app.wait_for("id:rp-change-file").unwrap();
}

#[test]
fn same_totals_with_different_text_at_line_223_clear_only_the_affected_mark() {
    let mut r = edited_run();
    let changes = &mut r.facts.changes;
    let points = (1..=130).chain([223]).collect::<Vec<_>>();
    let (file, patch) = edited("write", "src/store.rs", "start", &points);
    let (other, other_patch) = edited("external", "README.md", "doc", &[1]);
    changes.latest.as_mut().unwrap().files = vec![file.clone(), other];
    changes.patches.insert("start".into(), patch.clone());
    changes.patches.insert("doc".into(), other_patch);
    let dir = setup(r.clone());
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("text:0 of 2 parts seen").unwrap();
    app.press("id:rp-seen >> nth=0").unwrap();
    app.wait_for("text:1 of 2 parts seen").unwrap();
    app.press("id:rp-seen >> nth=1").unwrap();
    app.wait_for("text:2 of 2 parts seen").unwrap();
    let mut changed = (*patch).clone();
    changed.last_mut().unwrap().text = "Edited again\n".into();
    let changes = &mut r.facts.changes;
    changes.patches.insert("later".into(), Arc::new(changed));
    let latest = changes.latest.as_mut().unwrap();
    latest.files[0].file.version = "later".into();
    latest.files[0].file.content = Some("new identity".into());
    latest.key = "later".into();
    refresh(&mut app, &dir, r);
    app.wait_for("text:New changes are available").unwrap();
    app.wait_for("text:2 of 2 parts seen").unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:1 of 2 parts seen").unwrap();
    app.wait_for("text:Changed since you saw it").unwrap();
    app.wait_for("text:Show all 262 changed lines").unwrap();
    assert!(!app.screen().matches("text:README.md").unwrap());
    app.press("id:patch-more").unwrap();
    app.wait_for("text:/Edited again/").unwrap();
}

#[test]
fn gate_marks_do_not_flow_into_the_latest_diff_and_back() {
    let mut r = edited_run();
    r.steps[0].gate_id = Some("original".into());
    let original = r.facts.changes.latest.clone().unwrap();
    r.facts.changes.gates.insert("original".into(), original);
    let dir = setup(r);
    let mut app = start(&dir);
    app.press("id:rp-look").unwrap();
    app.wait_for("text:0 of 1 part seen").unwrap();
    app.press(CHECK).unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:0 of 1 part seen").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("text:1 of 1 part seen").unwrap();
}
