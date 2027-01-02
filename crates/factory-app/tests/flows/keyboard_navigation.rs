//! Bounded navigation in a Native Shell command list with a controlled order.

use crate::common::*;
use nsh_base::CommandItem;
use nsh_core::prelude::*;
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

#[component]
fn Commands() -> impl IntoElement {
    let selected = signal(SharedString::from("None selected"));
    view()
        .child(
            nsh_base::command()
                .search_accessibility_label("Find")
                .auto_focus(true)
                .items(|| {
                    ["First", "Second", "Inserted", "Target"]
                        .map(|name| CommandItem::new(name, name))
                        .to_vec()
                })
                .on_select(move |id: &SharedString| selected.set(id.clone())),
        )
        .child(text(move || selected.get()))
}

#[test]
fn navigate_from_the_current_highlight_without_activating_it() {
    let mut config = EngineConfig::new(nsh_testing::windowed_root::<Commands>());
    on_a_mac(&mut config);
    let mut app = App::new(Headless::start(config).unwrap());
    let field = "label:Find";
    let target = "role:option[Target]";
    app.wait_for(field).unwrap();
    app.press_key("down").unwrap();
    assert_eq!(app.highlight_to(field, target, 4).unwrap(), 2);
    assert_eq!(app.highlight_to(field, target, 4).unwrap(), 0);
    assert_eq!(
        app.screen().active_descendant(field).unwrap(),
        Some(app.screen().id(target).unwrap())
    );
    let err = app
        .highlight_to(field, "role:option[Absent]", 2)
        .unwrap_err();
    for detail in [field, "Absent", "Second", "2 × down"] {
        assert!(err.contains(detail), "{err}");
    }
    assert!(app.screen().shows("None selected"));
}

use crate::run_page::{self as page, activity, inbox, review, route, timeline};
use factory_workflows::{RunExecutionState as State, RunStepStatus};
use tempfile::TempDir;

fn activate(app: &mut App, target: &str) {
    app.tab_to(target);
    app.press_key("space").unwrap();
}

fn read_details(app: &mut App, origin: &str) {
    app.press_key("alt+mod+right").unwrap();
    app.wait_for("id:rp-step-details").unwrap();
    assert!(app.has_focus_ring("id:rp-step-details"));
    Layout::of(app.screen()).assert_inside("id:rp-step-details", "id:wf-inspector-panel");
    app.press_key("alt+mod+left").unwrap();
    assert!(app.has_focus_ring(origin), "{origin}");
}

#[test]
fn one_switcher_stop_then_a_step_its_inspector_and_the_same_step() {
    let mut run = page::story_fixture();
    let dir = page::setup(run.clone());
    let mut app = page::start(&dir);
    app.tab_to("id:rp-context");
    app.assert_focus_after("tab", "id:rp-story");
    app.assert_focus_after("right", "id:rp-route");
    app.assert_focus_after("right", "id:rp-timeline");
    app.assert_focus_after("tab", "id:rp-activity");
    app.press_key("mod+1").unwrap();
    let link = "id:rp-right-now-step";
    activate(&mut app, link);
    app.wait_for("id:rp-step-details >> text:Implement fix")
        .unwrap();
    run.steps[1]
        .transcript
        .push(activity::call("Check invoices", 1));
    page::refresh(&mut app, &dir, run);
    assert!(app.has_focus_ring(link));
    read_details(&mut app, link);
    app.press_key("alt+mod+i").unwrap();
    assert!(!app.screen().matches("id:wf-inspector-panel").unwrap());
    read_details(&mut app, link);
}

#[test]
fn route_selection_pins_its_part_and_manual_folds_keep_the_heading_focused() {
    let mut run = route::feature();
    let red = route::stop(&run, "red");
    let dir = page::setup(run.clone());
    let mut app = page::start(&dir);
    app.press_key("mod+2").unwrap();
    activate(&mut app, &red);
    route::advance(&mut run, "refactor/refactor", "Simplify the feature");
    page::refresh(&mut app, &dir, run);
    assert!(app.has_focus_ring(&red));
    route::part(&app, 1, true);
    read_details(&mut app, &red);
    let part = "id:rp-part-toggle >> nth=1";
    app.shift_tab_to(part);
    app.press_key("space").unwrap();
    route::part(&app, 1, false);
    assert!(app.has_focus_ring(part));
    app.press_key("enter").unwrap();
    route::part(&app, 1, true);
    assert!(app.has_focus_ring(part));
}

#[test]
fn move_between_stacked_intervals_without_moving_to_another_try_on_update() {
    let mut run = timeline::busy();
    let dir = page::setup(run.clone());
    let mut app = page::start(&dir);
    app.press_key("mod+3").unwrap();
    app.tab_to("id:rp-time-bar >> nth=0");
    let target = "id:rp-time-bar >> nth=1";
    app.assert_focus_after("tab", target);
    app.press_key("space").unwrap();
    run.execution_state = State::Running;
    run.facts.ended_ms = None;
    run.steps[1].status = RunStepStatus::Running;
    page::refresh(&mut app, &dir, run);
    assert!(app.has_focus_ring(target));
    read_details(&mut app, target);
    app.assert_focus_after("shift+tab", "id:rp-time-bar >> nth=0");
}

#[test]
fn keyboard_back_from_activity_restores_an_inbox_edit_and_the_original_request() {
    let dir = TempDir::new().unwrap();
    let mut app = inbox::start_report(&dir);
    app.press_key("mod+i").unwrap();
    inbox::open_change(&mut app);
    let input = "id:change-review-note";
    app.tab_to(input);
    app.press_key("e").unwrap();
    app.press_key("escape").unwrap();
    assert_eq!(app.screen().input_text(input).unwrap(), Some("e"));
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(input).unwrap();
    app.press_key("o").unwrap();
    assert_eq!(app.screen().input_text(input).unwrap(), Some("eo"));
    app.shift_tab_to("id:rp-back");
    app.press_key("enter").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    assert!(app.has_focus_ring("id:inbox-look-at-change"));
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("eo")
    );
    app.press_key("mod+enter").unwrap();
    review::result(&dir, &mut app);
}

#[test]
fn steering_keeps_plain_keys_and_the_selected_address_across_a_view_change() {
    let mut run = page::in_progress();
    let dir = page::setup(run.clone());
    let mut app = page::start(&dir);
    let input = "id:wf-run-steer-input";
    app.tab_to(input);
    for key in ["e", "o", "1", "2", "3", "4", "5"] {
        app.press_key(key).unwrap();
    }
    run.steps[0]
        .transcript
        .push(activity::call("Read totals", 1));
    page::refresh(&mut app, &dir, run);
    app.press_key("x").unwrap();
    app.press_key("mod+2").unwrap();
    page::selected(&app, "route");
    assert_eq!(app.screen().input_text(input).unwrap(), Some("eo12345x"));
    app.tab_to(input);
    app.press_key("enter").unwrap();
    assert_eq!(app.screen().input_text(input).unwrap(), Some(""));
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log-entry >> text:/eo12345x/").unwrap();
}

#[test]
fn pause_resume_and_stop_from_the_keyboard_while_a_review_is_open() {
    let dir = TempDir::new().unwrap();
    let mut app = page::launch(&dir, review::REVIEW);
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+.").unwrap();
    let id = wait_for_run_saved(&mut app, 1, State::Paused);
    app.wait_for("id:wf-held-message").unwrap();
    app.press_key("mod+.").unwrap();
    app.wait_for_gone("id:wf-held-message", RUN_WAIT).unwrap();
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+shift+.").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Stopped), id);
}

#[test]
fn answer_a_live_question_even_when_switching_views_between_fields() {
    crate::agent_modules_flows::with_question(|app| {
        activate(app, "id:rp-right-now-step");
        let answer = "id:wf-run-answer-0";
        assert!(app.has_focus_ring(answer));
        app.press_key("e").unwrap();
        assert_eq!(app.screen().input_text(answer).unwrap(), Some("e"));
        activate(app, "id:wf-run-suggestion-0-0");
        app.press_key("mod+3").unwrap();
        assert_eq!(app.screen().input_text(answer).unwrap(), Some("main"));
        activate(app, "id:wf-run-send-answers");
    });
}

#[test]
fn mark_read_edit_remove_and_send_a_revision_then_approve_the_new_occurrence() {
    crate::agent_modules_flows::review_notes::with_review(|app| {
        app.wait_for("text:0 of 1 part seen").unwrap();
        activate(app, "id:rp-seen");
        app.wait_for("text:1 of 1 part seen").unwrap();
        assert!(app.has_focus_ring("id:rp-seen"));
        app.shift_tab_to("id:rp-fold-part");
        app.press_key("enter").unwrap();
        activate(app, "id:rp-add-note");
        app.press_key("e").unwrap();
        activate(app, "id:rp-remove-note");
        assert!(app.has_focus_ring("id:rp-add-note"));
        app.press_key("space").unwrap();
        for key in ["f", "i", "x"] {
            app.press_key(key).unwrap();
        }
        app.wait_for("id:rp-change-decision >> text:1 section note")
            .unwrap();
        activate(app, "id:change-decline");
        app.wait_for("id:rp-change-decision >> text:/fix/").unwrap();
        activate(app, "id:rp-change-decision >> id:review-send");
        app.press_key("mod+1").unwrap();
        app.wait_for_within("id:review-row-3", RUN_WAIT).unwrap();
        app.press_key("mod+enter").unwrap();
    });
}

#[test]
fn child_completes_offscreen_then_opens_with_one_activation_and_continuous_copy() {
    crate::agent_modules_flows::with_child_result(|app, release| {
        app.wait_for_within("id:rp-activity >> text:101 tool calls", RUN_WAIT)
            .unwrap();
        app.press_key("mod+f").unwrap();
        app.wait_for("id:fixture-find >> text:0").unwrap();
        activate(app, "id:rp-activity");
        app.wait_for("id:rp-log-entry >> text:File 99").unwrap();
        assert!(
            !app.screen()
                .matches("id:rp-log-entry >> text:Child results")
                .unwrap()
        );
        app.press_key("end").unwrap();
        let last = (0..app.screen().count("id:rp-log-entry").unwrap())
            .map(|i| format!("id:rp-log-entry >> nth={i}"))
            .find(|row| app.has_focus_ring(row))
            .unwrap();
        let focused = app.screen().id(&last).unwrap();
        release();
        wait_for_run_saved(app, 1, State::Succeeded);
        let rows = || {
            (0..app.screen().count("id:rp-log-entry").unwrap())
                .map(|i| format!("id:rp-log-entry >> nth={i}"))
        };
        assert!(
            rows().any(|row| app.screen().id(&row).unwrap() == focused && app.has_focus_ring(&row))
        );
        app.press_key("home").unwrap();
        app.wait_for("id:rp-log-entry >> text:Child results")
            .unwrap();
        for _ in 0..4 {
            if (0..app.screen().count("id:rp-log-entry").unwrap())
                .map(|i| format!("id:rp-log-entry >> nth={i}"))
                .any(|s| {
                    app.has_focus_ring(&s) && activity::name(app, &s).contains("Child results")
                })
            {
                break;
            }
            app.press_key("down").unwrap();
        }
        app.press_key("enter").unwrap();
        app.wait_for("id:rp-result-pages >> text:first").unwrap();
        app.tab_to("id:rp-output");
        app.press_key("end").unwrap();
        app.wait_for_within("id:rp-result-pages >> text:last", RUN_WAIT)
            .unwrap();
        app.shift_tab_to("id:rp-copy-output");
        app.press_key("space").unwrap();
        app.wait_for_within("Copied.", RUN_WAIT).unwrap();
        let text = app.screen().clipboard().unwrap();
        assert!(
            text.starts_with("first\n")
                && text.contains("aaa\nmiddle\nbbb")
                && text.ends_with("\nlast\n")
        );
        app.press_key("escape").unwrap();
        assert!(app.has_focus_ring("id:rp-activity"));
        app.press_key("mod+4").unwrap();
        app.press_key("mod+f").unwrap();
        app.wait_for("id:fixture-find >> text:1").unwrap();
        assert!(app.has_focus_ring("id:rp-find"));
        app.press_key("e").unwrap();
        assert!(app.has_focus_ring("id:rp-find"));
        // Escape first ends native field editing, leaving the page in place.
        app.press_key("escape").unwrap();
        assert_eq!(app.screen().input_text("id:rp-find").unwrap(), Some("e"));
    });
}

#[test]
fn review_shortcuts_stay_on_the_selected_request_and_keep_rejected_text() {
    let dir = TempDir::new().unwrap();
    let mut app = inbox::start_report(&dir);
    app.press_key("mod+5").unwrap();
    let new = review::worktree(&dir.path().join("project")).join("later");
    std::fs::write(&new, "different").unwrap();
    app.tab_to("id:change-review-note");
    app.press_key("x").unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for("id:rp-change-decision >> text:/fresh review/")
        .unwrap();
    assert_eq!(
        app.screen().input_text("id:change-review-note").unwrap(),
        Some("x")
    );
    std::fs::remove_file(new).unwrap();
    app.press_key("mod+enter").unwrap();
    review::result(&dir, &mut app);
    app.wait_for("id:rp-change-decision >> text:This review has already been answered.")
        .unwrap();
    assert!(app.has_focus_ring("id:rp-decision-heading"));

    let dir = TempDir::new().unwrap();
    let mut app = page::launch(&dir, review::PARALLEL);
    app.wait_for("id:rp-request >> nth=1 >> text:/Your review is needed/")
        .unwrap();
    activate(&mut app, "id:rp-request >> nth=1");
    app.wait_for("id:review-row-1").unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for_gone("id:rp-request >> nth=1", RUN_WAIT)
        .unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for("id:rp-request >> nth=0").unwrap();
    assert!(app.has_focus_ring("id:rp-request >> nth=0"));
    app.press_key("space").unwrap();
    app.tab_to("id:rp-review-note");
    app.press_key("mod+enter").unwrap();
    review::result(&dir, &mut app);
    assert!(app.has_focus_ring("id:rp-step-details"));
}

#[test]
fn terminal_decline_and_authored_choice_do_not_offer_section_revisions() {
    let end = review::REVIEW.replace("{target: review, reenter: true}", "{target: done}");
    for custom in [false, true] {
        let definition = if custom {
            end.replace("prompt: Read the migration instructions.", "prompt: Choose., choices: [{id: ship, label: Ship it}, {id: keep, label: Keep this}]")
        } else {
            end.clone()
        };
        let temp = TempDir::new().unwrap();
        let mut app = page::launch(&temp, &definition);
        app.wait_for("id:rp-review-note").unwrap();
        app.press_key("mod+5").unwrap();
        app.wait_for("id:change-review-note").unwrap();
        assert!(!app.screen().matches("id:rp-add-note").unwrap());
        let expected = if custom {
            app.tab_to("id:change-review-note");
            app.press_key("o").unwrap();
            app.press_key("k").unwrap();
            activate(&mut app, "id:change-choice-keep");
            "keep"
        } else {
            app.wait_for("id:change-decline >> text:Decline and end run")
                .unwrap();
            activate(&mut app, "id:change-decline");
            "request_changes"
        };
        let r = review::result(&temp, &mut app);
        assert!(
            r.facts
                .route
                .outcomes
                .iter()
                .any(|o| o.choice.as_deref() == Some(expected))
        );
        if custom {
            assert!(r.steps[0].transcript.iter().any(|e| matches!(e, factory_workflows::StepTranscriptEntry::UserSteering { message, .. } if message == "Chose \"Keep this\": ok")));
        }
    }
}

#[test]
fn a_live_filter_removing_the_focused_call_keeps_the_results_under_the_keyboard() {
    let mut run = page::in_progress();
    run.steps[0].transcript = vec![activity::call("One", 1), activity::call("Two", 2)];
    let dir = page::setup(run.clone());
    let mut app = page::start(&dir);
    activate(&mut app, "id:rp-current-call");
    app.wait_for("Showing 2 of 2 entries").unwrap();
    app.assert_focus_after("home", "id:rp-log-entry >> nth=0");
    let factory_workflows::StepTranscriptEntry::ToolCall { status_tone, .. } =
        &mut run.steps[0].transcript[0]
    else {
        unreachable!()
    };
    *status_tone = factory_workflows::ToolStatusTone::Success;
    page::refresh(&mut app, &dir, run);
    app.wait_for("Showing 1 of 2 entries").unwrap();
    assert!(app.has_focus_ring("id:rp-activity-heading"));
    app.assert_focus_after("down", "id:rp-log-entry");
    assert!(activity::name(&app, "id:rp-log-entry").contains("Two"));
}
