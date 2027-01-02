use super::*;

fn show(r: WorkflowRunViewData) -> (TempDir, App) {
    let dir = setup(r);
    let mut app = start(&dir);
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-change-file").unwrap();
    (dir, app)
}

fn files(n: usize) -> WorkflowRunViewData {
    let mut r = edited_run();
    let changes = &mut r.facts.changes;
    let saved = &mut changes.latest.as_mut().unwrap().files;
    saved.clear();
    let points = (1..=49).chain([223]).collect::<Vec<u32>>();
    for i in 0..n {
        let version = format!("version-{i}");
        let (file, patch) = edited("write", &format!("src/{i}.rs"), &version, &points);
        changes.patches.insert(version, patch);
        saved.push(file);
    }
    r
}

#[test]
fn expand_the_rest_without_moving_focus_or_the_button() {
    let (_dir, mut app) = show(files(1));
    let more = "id:patch-more";
    app.wait_for("text:Show all 100 changed lines").unwrap();
    assert_eq!(app.screen().count("id:patch-line").unwrap(), 15);
    assert!(!app.screen().matches("text:/version-0 line 223/").unwrap());
    app.tab_to(more);
    let before = Layout::of(app.screen()).edges(more);
    Layout::of(app.screen()).assert_inside(more, "id:rp-change-scroll");
    let id = app.screen().id(more).unwrap();
    app.press_key("space").unwrap();
    app.wait_for("text:Show fewer lines").unwrap();
    assert_eq!(app.screen().count("id:patch-line").unwrap(), 100);
    assert_eq!(id, app.screen().id(more).unwrap());
    assert_eq!(before.top, Layout::of(app.screen()).edges(more).top);
    assert!(app.has_focus_ring(more));
    app.wait_for("text:173 unchanged lines").unwrap();
    for pos in [1, 25, 223] {
        for (text, action) in [("old", "Removed"), ("version-0", "Added")] {
            let label = app
                .screen()
                .accessibility(Some(&format!("text:/{text} line {pos}$/")))
                .unwrap()
                .unwrap()
                .name;
            assert_eq!(label, format!("{action} at line {pos}, {text} line {pos}"));
        }
    }
    app.press_key("enter").unwrap();
    app.wait_for("text:Show all 100 changed lines").unwrap();
    assert!(app.has_focus_ring(more));
}

#[test]
fn short_files_show_in_full_and_generated_files_fold() {
    let mut r = edited_run();
    let changes = &mut r.facts.changes;
    let saved = &mut changes.latest.as_mut().unwrap().files;
    let (mut file, mut patch) = edited("write", "sub/Cargo.lock", "lock", &[1]);
    file.file.before_mode = None;
    file.file.deletions = 0;
    Arc::make_mut(&mut patch).remove(0);
    changes.patches.insert("lock".into(), patch);
    saved.push(file);
    let (_dir, mut app) = show(r);
    app.wait_for("text:New file · 1 added · 0 removed").unwrap();
    app.wait_for("text:221 unchanged lines").unwrap();
    assert!(!app.screen().matches("id:patch-more").unwrap());
    assert!(!app.screen().matches("text:/lock line 1/").unwrap());
    app.press("id:diff-trigger-sub/Cargo.lock").unwrap();
    app.wait_for("text:/lock line 1/").unwrap();
    app.press("id:rp-toggle-files").unwrap();
    assert!(!app.screen().matches("id:patch-line").unwrap());
    app.press("id:rp-back").unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-toggle-files >> text:Expand all")
        .unwrap();
    app.press("id:rp-toggle-files").unwrap();
    assert_eq!(app.screen().count("id:patch-line").unwrap(), 5);
}

#[test]
fn long_lines_scroll_sideways_only_inside_the_file() {
    let mut r = edited_run();
    let patch = r.facts.changes.patches.get_mut("v1").unwrap();
    Arc::make_mut(patch)[1].text = format!("long start {} the end\n", "0123456789".repeat(500));
    let (_dir, mut app) = show(r);
    let code = "text:/long start/";
    let block = "id:patch-block";
    let layout = Layout::of(app.screen());
    layout.assert_within_sides(block, "id:rp-change-scroll");
    let x = layout.edges(block);
    let width = layout.edges(code).width();
    assert!(width > x.width() * 10.);
    app.tab_to(block);
    app.press_key("right").unwrap();
    let layout = Layout::of(app.screen());
    assert_eq!(x.left, layout.edges(block).left);
    assert!(layout.edges(code).left < x.left - 100.);
    app.press_key("end").unwrap();
    assert!(Layout::of(app.screen()).edges(code).right <= x.right + 1.);
    app.press_key("home").unwrap();
    assert!(Layout::of(app.screen()).edges(code).left >= x.left);
}

#[test]
fn never_label_a_truncated_patch_as_complete() {
    for present in [false, true] {
        let mut r = edited_run();
        let patches = &mut r.facts.changes.patches;
        if present {
            Arc::make_mut(patches.get_mut("v1").unwrap()).pop();
        } else {
            patches.clear();
        }
        let (_dir, mut app) = show(r);
        app.wait_for("text:The complete patch isn’t available for this version.")
            .unwrap();
        app.wait_for("text:/Counts incomplete/").unwrap();
        assert!(!app.screen().matches("id:patch-line").unwrap());
        assert!(!app.screen().matches("id:patch-more").unwrap());
    }
}

#[test]
fn the_saved_final_patch_survives_tool_output_expiry_and_restart() {
    let dir = TempDir::new().unwrap();
    crate::agent_modules_flows::init_repo(&dir.path().join("project"));
    let mut app = launch(
        &dir,
        r#"id: release
meta: {bruk: {name: Release}}
initial: write
states:
  write:
    invoke:
      id: write_report
      src: bruk.shell
      input: {command: 'seq 1 223 > report.txt && echo written', writes: true}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let id = crate::common::wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    drop(app);
    let db = dir.path().join("factory.db");
    assert!(
        ProjectDatabase::open(&db)
            .unwrap()
            .sweep_tool_output(factory_types::current_unix_seconds() + 120 * 86400)
            .unwrap()
            > 0
    );
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&db, factory_runner::LocalRunner);
        store::open_workflow_run_by_id(&id);
    });
    app.wait_for("id:rp-headline").unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("text:Show all 223 changed lines").unwrap();
    app.press("id:patch-more").unwrap();
    assert_eq!(app.screen().count("id:patch-line").unwrap(), 223);
    app.wait_for("text:/223  \\+  223$/").unwrap();
}

#[test]
#[ignore = "release timing on the baseline machine"]
fn open_two_hundred_files_with_twenty_thousand_changed_lines() {
    let dir = setup(files(200));
    let mut app = start(&dir);
    let now = std::time::Instant::now();
    app.press_key("mod+5").unwrap();
    app.wait_for("id:diff-trigger-src/199.rs").unwrap();
    let duration = now.elapsed();
    eprintln!("Open 200 files with 20,000 changed lines in {duration:?}");
    assert_eq!(app.screen().count("id:patch-line").unwrap(), 3000);
    assert!(duration.as_secs_f64() < 1.);
}
