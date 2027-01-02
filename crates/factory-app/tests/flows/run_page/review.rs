use super::*;
use crate::common::wait_for_run_saved;

pub(crate) const REVIEW: &str = r#"id: release
meta: {bruk: {name: Release}}
initial: review
states:
  review:
    meta: {bruk: {name: Check the release}}
    invoke:
      id: decision
      src: bruk.gate
      input: {prompt: Read the migration instructions.}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'approve'"}}
          target: done
        - {target: review, reenter: true}
  done: {type: final}
"#;

pub(crate) fn result(temp: &TempDir, app: &mut App) -> WorkflowRunViewData {
    let id = wait_for_run_saved(app, 1, RunExecutionState::Succeeded);
    ProjectDatabase::open(temp.path().join("factory.db"))
        .unwrap()
        .get_workflow_run_by_id(&id)
        .unwrap()
        .unwrap()
        .view
}

#[test]
fn repeated_review_has_an_empty_note_and_competing_approval_shortcuts_submit_once() {
    let temp = TempDir::new().unwrap();
    let mut app = launch(&temp, REVIEW);
    app.wait_for("id:rp-review-note").unwrap();
    app.wait_for("Read the migration instructions.").unwrap();
    app.wait_for("The workflow asks for this decision again.")
        .unwrap();
    app.type_text("id:rp-review-note", "First draft").unwrap();
    app.press("id:rp-decline").unwrap();
    app.wait_for("id:review-row-1").unwrap();
    app.wait_for("id:rp-review-note").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("")
    );
    app.type_text("id:rp-review-note", "Second draft").unwrap();
    app.press_key("alt+mod+g").unwrap();
    let view = result(&temp, &mut app);
    let gates = view
        .steps
        .iter()
        .filter(|s| s.gate_id.is_some())
        .collect::<Vec<_>>();
    assert_eq!(gates.len(), 2);
    assert_ne!(gates[0].gate_id, gates[1].gate_id);
    assert_eq!(view.facts.changes.gates.len(), 2);
    assert_eq!(
        view.facts
            .route
            .outcomes
            .iter()
            .filter_map(|o| o.choice.as_deref())
            .collect::<Vec<_>>(),
        ["request_changes", "approve"]
    );
    for (step, expected) in gates.into_iter().zip(["First draft", "Second draft"]) {
        assert!(serde_json::to_string(step).unwrap().contains(expected));
    }
}

pub(crate) fn worktree(project: &std::path::Path) -> std::path::PathBuf {
    let list = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(project)
        .output()
        .unwrap();
    assert!(list.status.success());
    String::from_utf8(list.stdout)
        .unwrap()
        .lines()
        .filter_map(|s| s.strip_prefix("worktree "))
        .next_back()
        .unwrap()
        .into()
}

#[test]
fn an_unreported_file_edit_blocks_approval_and_keeps_the_original_draft() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    crate::agent_modules_flows::init_repo(&project);
    let mut app = launch(&temp, REVIEW);
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    let file = worktree(&project).join("new-file");
    std::fs::write(&file, "outside the runner").unwrap();
    app.type_text("id:rp-review-note", "Please verify").unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for("id:review-feedback >> text:The checkout changed after this request. Restore the reviewed version or start a new run for a fresh review.").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("Please verify")
    );
    std::fs::remove_file(file).unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    let view = result(&temp, &mut app);
    assert!(
        serde_json::to_string(&view.steps[0])
            .unwrap()
            .contains("Please verify")
    );
}

#[test]
fn approval_shortcut_stays_on_the_selected_parallel_request() {
    let temp = TempDir::new().unwrap();
    let mut app = launch(&temp, PARALLEL);
    app.wait_for("id:rp-request >> nth=1 >> text:/Your review is needed/")
        .unwrap();
    app.press("id:rp-request >> nth=0").unwrap();
    app.wait_for("id:review-row-0").unwrap();
    app.type_text("id:rp-review-note", "First note").unwrap();
    app.press("id:rp-request >> nth=1").unwrap();
    app.wait_for("id:review-row-1").unwrap();
    app.type_text("id:rp-review-note", "Second note").unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for_gone("id:rp-request >> nth=1", crate::common::RUN_WAIT)
        .unwrap();
    app.press_key("mod+enter").unwrap();
    app.press("id:rp-request >> nth=0").unwrap();
    app.wait_for("id:review-row-0").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("First note")
    );
    app.press_key("mod+enter").unwrap();
    let view = result(&temp, &mut app);
    for (i, note) in ["First note", "Second note"].into_iter().enumerate() {
        assert!(
            serde_json::to_string(&view.steps[i])
                .unwrap()
                .contains(note)
        );
    }
}

pub(crate) const PARALLEL: &str = r#"id: release
meta: {bruk: {name: Release}}
initial: checks
states:
  checks:
    type: parallel
    states:
      policy:
        initial: terms
        states:
          terms:
            invoke: {id: terms, src: bruk.gate, input: {prompt: Check the terms.}, onDone: {target: done}}
          done: {type: final}
      design:
        initial: color
        states:
          color:
            invoke: {id: color, src: bruk.gate, input: {prompt: Check the color.}, onDone: {target: done}}
          done: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;
