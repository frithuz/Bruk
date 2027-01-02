use super::*;
use crate::common::{RUN_WAIT, wait_for_run_saved};

pub(crate) fn start_report(temp: &TempDir) -> App {
    crate::agent_modules_flows::init_repo(&temp.path().join("project"));
    let mut app = launch(temp, &change::report());
    app.wait_for("id:review-row-1").unwrap();
    app
}

pub(crate) fn open_change(app: &mut App) {
    app.wait_for("id:inbox-look-at-change").unwrap();
    app.tab_to("id:inbox-look-at-change");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-back >> text:Back to Inbox").unwrap();
    app.wait_for("id:change-approve").unwrap();
    app.wait_for("id:fixture-selection >> text:/Gate/").unwrap();
}

#[test]
fn back_from_activity_returns_to_the_exact_request_then_a_second_occurrence_starts_empty() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press_key("mod+2").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    app.type_text("id:inbox-note-input", "Ship").unwrap();
    open_change(&mut app);
    assert_eq!(
        app.screen().input_text("id:change-review-note").unwrap(),
        Some("Ship")
    );
    app.type_text("id:change-review-note", " it").unwrap();
    app.press_key("alt+mod+e").unwrap();
    app.wait_for("id:rp-change-file >> text:report.txt")
        .unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:No files changed in this snapshot.")
        .unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("id:rp-change-command").unwrap();
    app.tab_to("id:rp-change-command");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-open-entry >> text:/echo done/ >> nth=0")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-change-file >> text:report.txt")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    assert!(app.has_focus_ring("id:inbox-look-at-change"));
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("Ship it")
    );
    app.press("id:inbox-request-changes").unwrap();
    app.wait_for("id:rp-route-stop-0").unwrap();
    selected(&app, "route");
    app.wait_for("id:rp-request >> nth=0").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:review-row-2").unwrap();
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("")
    );
    open_change(&mut app);
    app.wait_for("id:rp-change-decision >> id:review-row-2")
        .unwrap();
    app.press_key("alt+mod+g").unwrap();
    let run = review::result(&temp, &mut app);
    assert_ne!(run.steps[1].gate_id, run.steps[2].gate_id);
    assert_eq!(
        run.facts
            .route
            .outcomes
            .iter()
            .filter_map(|o| o.choice.as_deref())
            .collect::<Vec<_>>(),
        ["request_changes", "approve"]
    );
    selected(&app, "route");
    assert!(!app.screen().matches("id:rp-back").unwrap());
}

#[test]
fn the_oldest_review_opens_its_background_run_even_after_the_next_run_has_started() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press_key("mod+alt+n").unwrap();
    app.wait_for("id:review-row-1 >> text:/Run #2/").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-detail-pane >> text:/Run #1/ >> nth=0")
        .unwrap();
    open_change(&mut app);
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("project · Run #1"));
    app.press("id:change-approve").unwrap();
    review::result(&temp, &mut app);
    app.press_key("mod+i").unwrap();
    app.wait_for("id:review-row-1 >> text:/Run #2/").unwrap();
    open_change(&mut app);
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("project · Run #2"));
    app.press_key("mod+enter").unwrap();
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
}

#[test]
fn verified_empty_git_review_still_allows_a_decision_in_inbox() {
    let temp = TempDir::new().unwrap();
    crate::agent_modules_flows::init_repo(&temp.path().join("project"));
    let mut app = launch(
        &temp,
        r#"id: release
meta: {bruk: {name: Release}}
initial: draft
states:
  draft:
    invoke:
      id: brush
      src: bruk.shell
      input:
        command: 'echo "Final plan" > "$BRUK_OUTPUT_DIR/plan"'
        artifacts: {outputs: {plan: {path: plan, media_type: text/markdown}}}
      onDone: {target: review}
  review:
    invoke:
      id: check
      src: bruk.gate
      input:
        prompt: Check the plan
        artifacts: {inputs: {plan: {from: steps.brush.artifacts.plan, media_type: text/markdown}}}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    app.tab_to("role:button[Preview plan · v1]");
    app.press_key("space").unwrap();
    app.wait_for("text:/Final plan/").unwrap();
    assert!(!app.screen().matches("id:inbox-look-at-change").unwrap());
    app.press("id:inbox-approve-review").unwrap();
    app.wait_for("id:rp-story").unwrap();
    review::result(&temp, &mut app);
}

#[test]
fn concurrent_gates_do_not_take_each_others_selection_draft_or_notification() {
    let temp = TempDir::new().unwrap();
    let mut app = launch(&temp, review::PARALLEL);
    app.wait_for("id:rp-request >> nth=1 >> text:/Your review is needed/")
        .unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    let first = usize::from(app.screen().matches("id:review-row-1").unwrap());
    let second = 1 - first;
    app.type_text("id:inbox-note-input", "Earlier").unwrap();
    app.tab_to("id:inbox-look-at-change");
    app.press_key("up").unwrap();
    app.wait_for(&format!("id:review-row-{second}")).unwrap();
    open_change(&mut app);
    app.wait_for(&format!("id:rp-change-decision >> id:review-row-{second}"))
        .unwrap();
    app.type_text("id:change-review-note", "Later").unwrap();
    app.press("id:change-approve").unwrap();
    app.wait_for_gone("id:rp-request >> nth=1", RUN_WAIT)
        .unwrap();
    app.wait_for("id:rp-request >> nth=0").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for(&format!("id:review-row-{first}")).unwrap();
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("Earlier")
    );
    app.press("id:inbox-approve-review").unwrap();
    let r = review::result(&temp, &mut app);
    for (row, text) in [(first, "Earlier"), (second, "Later")] {
        assert!(serde_json::to_string(&r.steps[row]).unwrap().contains(text));
    }
}

#[test]
fn arriving_after_restart_preserves_a_held_review_and_returns_to_the_paused_run() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    app.type_text("id:inbox-note-input", "Reviewed on hold")
        .unwrap();
    open_change(&mut app);
    app.press("id:wf-header-pause").unwrap();
    let id = wait_for_run_saved(&mut app, 1, RunExecutionState::Paused);
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    app.poll_until("the saved review", RUN_WAIT, |_| {
        !db.review_drafts().unwrap().is_empty()
    })
    .unwrap();
    drop(app);
    let mut app = saved(path.clone(), id.clone());
    app.wait_for("id:rp-story").unwrap();
    app.press_key("mod+alt+b").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("Reviewed on hold")
    );
    open_change(&mut app);
    app.wait_for("id:rp-change-file >> text:report.txt")
        .unwrap();
    app.press("id:change-approve").unwrap();
    app.wait_for("id:wf-inspector-panel >> text:Saved for resume")
        .unwrap();
    assert!(!app.screen().matches("id:change-approve").unwrap());
    assert!(db.review_drafts().unwrap().is_empty());
    drop(app);
    let mut app = saved(path, id.clone());
    app.wait_for("id:rp-story").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-held-open-run").unwrap();
    assert!(!app.screen().matches("id:inbox-look-at-change").unwrap());
    assert!(!app.screen().shows("Waiting for review"));
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for("id:wf-header-pause").unwrap();
    app.press("id:wf-header-pause").unwrap();
    assert_eq!(
        wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
        id
    );
}

#[test]
fn a_review_answered_on_another_surface_becomes_read_only_without_losing_its_diff() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press_key("mod+5").unwrap();
    app.wait_for("id:change-approve").unwrap();
    app.press_key("alt+mod+g").unwrap();
    review::result(&temp, &mut app);
    app.wait_for("id:rp-change-decision >> text:This review has already been answered.")
        .unwrap();
    app.wait_for("id:rp-change-file >> text:report.txt")
        .unwrap();
    assert!(!app.screen().matches("id:change-approve").unwrap());
    assert!(!app.screen().matches("id:wf-approve-gate-btn").unwrap());
}

#[test]
fn an_invalidated_inbox_approval_does_not_dismiss_the_request_or_move_the_draft() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    app.type_text("id:inbox-note-input", "Check the totals")
        .unwrap();
    let new = review::worktree(&temp.path().join("project")).join("later");
    std::fs::write(&new, "changed").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    app.wait_for("id:review-feedback >> text:/fresh review/")
        .unwrap();
    open_change(&mut app);
    assert_eq!(
        app.screen().input_text("id:change-review-note").unwrap(),
        Some("Check the totals")
    );
    std::fs::remove_file(new).unwrap();
    app.press("id:change-approve").unwrap();
    let run = review::result(&temp, &mut app);
    assert!(
        serde_json::to_string(&run.steps[1])
            .unwrap()
            .contains("Check the totals")
    );
}

#[test]
fn resuming_a_waiting_gate_keeps_new_checkout_files_out_of_its_inbox_summary() {
    let temp = TempDir::new().unwrap();
    let mut app = start_report(&temp);
    app.press("id:wf-header-pause").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Paused);
    let new = review::worktree(&temp.path().join("project")).join("later.txt");
    std::fs::write(&new, "newer work").unwrap();
    app.wait_for("id:wf-held-message").unwrap();
    app.press("id:wf-header-pause").unwrap();
    app.wait_for_gone("id:wf-held-message", RUN_WAIT).unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    app.wait_for("id:inbox-detail-pane >> text:report.txt")
        .unwrap();
    assert!(!app.screen().shows("later.txt"));
    open_change(&mut app);
    app.wait_for("text:The checkout changed after this review was requested.")
        .unwrap();
    assert!(!app.screen().shows("later.txt"));
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("id:rp-change-file >> text:later.txt").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("id:change-approve").unwrap();
    std::fs::remove_file(new).unwrap();
    app.press("id:change-approve").unwrap();
    review::result(&temp, &mut app);
}
