use super::*;

const SOURCE: &str = r#"# A private comment
id: ship
initial: check
states:
  check:
    meta: {bruk: {name: "Check", story: {doing: 'running tests'}}} # keep
    invoke:
      id: check
      src: bruk.shell
      input: {command: "echo ok"}
      onDone: {target: done, description: 'Tests pass'} # keep the route
  done: {type: final, meta: {bruk: {part: Quality}}}
"#;
const DOING: &str = "id:wfe-field/states/check/meta/bruk/story/doing";
const PART: &str = "id:wfe-field/states/check/meta/bruk/part";
const ROUTE: &str = "id:wfe-field/states/check/invoke/onDone/description";

fn save(app: &mut App) {
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
}

#[test]
fn edit_a_phrase_and_a_route_without_rewriting_anything_else() {
    let source = SOURCE.replace('\n', "\r\n");
    let fixture = Fixture::new(&source);
    let mut app = fixture.start();
    app.press("id:wfe-state-check").unwrap();
    app.wait_for("How people see this").unwrap();
    app.tab_to(DOING);
    app.clear(DOING).unwrap();
    app.wait_for("Claude is working on “Check”.").unwrap();
    app.type_text(DOING, "writing tests that fail").unwrap();
    app.wait_for("Claude is writing tests that fail.").unwrap();
    app.press_key("enter").unwrap();
    app.press("id:wfe-undo").unwrap();
    app.wait_for("Claude is running tests.").unwrap();
    app.press("id:wfe-redo").unwrap();
    app.wait_for("Claude is writing tests that fail.").unwrap();
    save(&mut app);
    let changed = source.replace("running tests", "writing tests that fail");
    assert_eq!(fixture.read().source(), changed);
    app.press("id:wfe-tab-transitions").unwrap();
    app.wait_for("When this happens").unwrap();
    app.tab_to(ROUTE);
    app.clear(ROUTE).unwrap();
    app.type_text(ROUTE, "All checks pass").unwrap();
    save(&mut app);
    assert_eq!(
        fixture.read().source(),
        changed.replace("Tests pass", "All checks pass")
    );
    app.clear(ROUTE).unwrap();
    save(&mut app);
    assert_eq!(
        fixture.read().source(),
        changed.replace(", description: 'Tests pass'", "")
    );
}

#[test]
fn edit_the_three_phrases_and_choose_or_type_a_part() {
    let fixture = Fixture::new(SOURCE);
    let before = fixture.read().digest();
    let mut app = fixture.start();
    app.press("id:wfe-state-check").unwrap();
    app.wait_for("id:wfe-problem/states/check/meta/bruk/part")
        .unwrap();
    app.tab_to(DOING);
    for (key, caption, value) in [
        ("done", "Done", "ran the tests"),
        ("next", "Next", "run the tests"),
    ] {
        let id = format!("id:wfe-field/states/check/meta/bruk/story/{key}");
        app.tab_to(&id);
        app.wait_for(&format!("text:{caption}")).unwrap();
        app.type_text(&id, value).unwrap();
    }
    app.tab_to(PART);
    app.type_text(PART, "New part").unwrap();
    app.tab_to("id:wfe-part-names");
    app.press_key("space").unwrap();
    app.wait_for("text:Quality").unwrap();
    app.press_key("enter").unwrap();
    assert_eq!(app.screen().input_text(PART).unwrap(), Some("Quality"));
    save(&mut app);
    let doc = fixture.read();
    assert_eq!(before, doc.digest());
    let meta = &doc.authored()["states"]["check"]["meta"]["bruk"];
    assert_eq!(meta["story"]["next"], "run the tests");
    assert_eq!(meta["story"]["done"], "ran the tests");
    assert_eq!(meta["part"], "Quality");
    assert!(
        !app.screen()
            .matches("id:wfe-problem/states/check/meta/bruk/part")
            .unwrap()
    );
    app.clear(PART).unwrap();
    app.type_text(PART, "New part").unwrap();
    save(&mut app);
    assert_eq!(
        fixture.read().authored()["states"]["check"]["meta"]["bruk"]["part"],
        "New part"
    );
}

#[test]
fn a_clear_removes_the_last_phrase_and_an_external_edit_prevents_overwrite() {
    let fixture = Fixture::new(SOURCE);
    let mut app = fixture.start();
    app.press("id:wfe-state-check").unwrap();
    app.clear(DOING).unwrap();
    save(&mut app);
    let cleared = SOURCE.replace(", story: {doing: 'running tests'}", "");
    assert_eq!(fixture.read().source(), cleared);
    app.type_text(DOING, "checking files").unwrap();
    let external = format!("{cleared}# Another author\n");
    fs::write(&fixture.file, &external).unwrap();
    save(&mut app);
    assert_eq!(fixture.read().source(), external);
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-external").unwrap();
    assert!(
        app.screen()
            .input_text("id:wfe-yaml")
            .unwrap()
            .unwrap()
            .contains("checking files")
    );
}

#[test]
fn show_each_problem_by_its_field_and_on_the_right_card() {
    let fixture = Fixture::new(SOURCE);
    let mut app = fixture.start();
    app.press("id:wfe-state-check").unwrap();
    app.type_text(DOING, &"x".repeat(121)).unwrap();
    app.type_text(PART, &"y".repeat(61)).unwrap();
    app.press("id:wfe-apply").unwrap();
    for path in ["story/doing", "part"] {
        app.wait_for(&format!("id:wfe-problem/states/check/meta/bruk/{path}"))
            .unwrap();
    }
    for name in ["Doing", "Part"] {
        app.wait_for(&format!(
            "id:wfe-state-check-badge >> text:/{name} · expected nonempty/"
        ))
        .unwrap();
    }
    app.press("id:wfe-toggle-source").unwrap();
    app.clear("id:wfe-yaml").unwrap();
    app.type_text("id:wfe-yaml", &SOURCE.replace("'Tests pass'", "42"))
        .unwrap();
    app.press("id:wfe-toggle-source").unwrap();
    app.press("id:wfe-state-check").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    app.wait_for("id:wfe-problem/states/check/invoke/onDone/description")
        .unwrap();
    app.wait_for("id:wfe-state-check-badge >> text:/When this happens · a description must/")
        .unwrap();
    app.clear(ROUTE).unwrap();
    app.type_text(ROUTE, "They pass").unwrap();
    save(&mut app);
    assert_eq!(
        fixture.read().source(),
        SOURCE.replace("'Tests pass'", "They pass")
    );
}

#[test]
fn a_note_on_a_shorthand_preserves_its_target_and_the_adjacent_comment() {
    let original = SOURCE.replace("{target: done, description: 'Tests pass'}", "'done'");
    let fixture = Fixture::new(SOURCE);
    let mut app = fixture.start();
    // A draft in progress may still use a bare target.
    app.press("id:wfe-toggle-source").unwrap();
    app.clear("id:wfe-yaml").unwrap();
    app.type_text("id:wfe-yaml", &original).unwrap();
    app.press("id:wfe-toggle-source").unwrap();
    app.press("id:wfe-state-check").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:wfe-field/states/check/invoke/onDone/target")
            .unwrap(),
        Some("done")
    );
    app.type_text(ROUTE, "All checks pass").unwrap();
    save(&mut app);
    assert_eq!(
        fixture.read().source(),
        original.replace("'done'", "{target: 'done', description: All checks pass}")
    );
}
