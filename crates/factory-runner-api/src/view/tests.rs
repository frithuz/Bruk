use std::{path::PathBuf, time::Duration};

use factory_module_api::steps::StepKind;
use factory_modules::{ChildOutcome, PermissionPrompt, PromptSettled};
use factory_types::{AgentProviderId, DiffFileChange};
use factory_workflows::{
    run_hold::{AgentStepRef, HeldStep, StepAgent},
    workflow_run::{RunExecutionState, StepTranscriptEntry},
};

use super::*;
use crate::{AgentHold, PlannedStepSummary, RunHoldReport};

fn path(text: &str) -> NodePath {
    text.parse().expect("a node path")
}

/// A subagent's run goes where its start call was, takes its entries as they come, says when a
/// queued one starts and how each ended, and counts toward the step's totals as it ends, until
/// the step's own total (its subagents' included) replaces them (BRUK-113).
#[test]
fn subagent_events_build_their_runs_and_count_toward_the_step_as_they_end() {
    use factory_types::SubagentRun;
    let mut view = WorkflowRunViewData::empty("api", "Delegate");
    let apply = |view: &mut WorkflowRunViewData, event: RunnerEvent| {
        apply_runner_event_to_view_data(view, &event);
    };
    apply(
        &mut view,
        RunnerEvent::StepStarted {
            step_index: 0,
            node_path: path("lead"),
            step_id: "lead".to_owned(),
            title: "Lead the work".to_owned(),
            actor_badge: "Claude".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        },
    );
    for (id, queued) in [("helper-1", false), ("helper-2", true)] {
        apply(
            &mut view,
            RunnerEvent::TranscriptAppended {
                step_index: 0,
                node_path: path("lead"),
                entry: StepTranscriptEntry::Subagent {
                    record: Some(Box::new(factory_workflows::transcript::EntryRecord::new(
                        factory_workflows::transcript::EntryId::new_v4(),
                    ))),
                    run: SubagentRun::started(id, "helper", "Helper", "A part.", queued),
                },
            },
        );
    }
    apply(
        &mut view,
        RunnerEvent::SubagentTranscriptAppended {
            step_index: 0,
            node_path: path("lead"),
            child_id: "helper-1".to_owned(),
            entry: StepTranscriptEntry::Notice {
                record: None,
                message: "Bruk refused something.".to_owned(),
            },
        },
    );
    let finished = |id: &str, tokens: u64| RunnerEvent::SubagentFinished {
        step_index: 0,
        node_path: path("lead"),
        subagent_id: "helper".to_owned(),
        subagent_name: "Helper".to_owned(),
        child_id: id.to_owned(),
        outcome: ChildOutcome::Finished,
        report: format!("{id} done."),
        duration_ms: Some(1_500),
        tokens_used: tokens,
        cost_micros: 10_000,
        cost_is_estimate: true,
        tokens_unreported: false,
    };
    apply(&mut view, finished("helper-1", 110));
    apply(
        &mut view,
        RunnerEvent::SubagentRunning {
            started_ms: Some(9876),
            step_index: 0,
            node_path: path("lead"),
            child_id: "helper-2".to_owned(),
        },
    );
    let step = &view.steps[0];
    assert_eq!(
        step.transcript.last().unwrap().record().unwrap().started_ms,
        Some(9876)
    );
    let helper = step.subagents().next().unwrap();
    assert_eq!(helper.status, SubagentStatus::Finished);
    assert_eq!(helper.report, "helper-1 done.");
    assert_eq!(helper.entries.len(), 1);
    assert_eq!(
        helper.status_line(),
        "finished \u{b7} 0:01 \u{b7} 110 tok \u{b7} ~$0.01"
    );
    assert_eq!(
        step.subagents().nth(1).unwrap().status,
        SubagentStatus::Running
    );
    // The step counts what its subagents used as they end.
    assert_eq!(step.progress.tokens_used, 110);
    assert_eq!(step.progress.tokens, "110 tok");
    assert_eq!(step.progress.cost_micros, 10_000);
    assert!(step.progress.cost_is_estimate);

    // Once the step is over, its total stands, and a subagent that never said how it ended is
    // stopped.
    apply(
        &mut view,
        RunnerEvent::StepFinished {
            step_index: 0,
            node_path: path("lead"),
            status: RunStepStatus::Stopped,
            duration_ms: 3_000,
            output_preview: String::new(),
            tokens_used: 1_160,
            cost_micros: 40_000,
            cost_is_estimate: false,
            cost_unreported: false,
        },
    );
    let step = &view.steps[0];
    assert_eq!(step.progress.tokens_used, 1_160);
    assert_eq!(step.progress.tokens, "1160 tok");
    assert_eq!(step.progress.cost_micros, 40_000);
    assert_eq!(
        step.subagents().nth(1).unwrap().status,
        SubagentStatus::Stopped
    );
}

/// A subagent Bruk gave up on before its agent reported its tokens counts none, and its line
/// says so rather than nothing (BRUK-160).
#[test]
fn a_subagent_given_up_on_before_it_reported_its_tokens_says_so() {
    use factory_types::SubagentRun;
    let mut view = WorkflowRunViewData::empty("api", "Delegate");
    for event in [
        RunnerEvent::StepStarted {
            step_index: 0,
            node_path: path("lead"),
            step_id: "lead".to_owned(),
            title: "Lead the work".to_owned(),
            actor_badge: "Codex".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        },
        RunnerEvent::TranscriptAppended {
            step_index: 0,
            node_path: path("lead"),
            entry: StepTranscriptEntry::Subagent {
                record: None,
                run: SubagentRun::started("helper-1", "helper", "Helper", "A part.", false),
            },
        },
        RunnerEvent::SubagentFinished {
            step_index: 0,
            node_path: path("lead"),
            subagent_id: "helper".to_owned(),
            subagent_name: "Helper".to_owned(),
            child_id: "helper-1".to_owned(),
            outcome: ChildOutcome::Stopped,
            report: "Helper was stopped before it finished.".to_owned(),
            duration_ms: Some(61_000),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            tokens_unreported: true,
        },
    ] {
        apply_runner_event_to_view_data(&mut view, &event);
    }
    let step = &view.steps[0];
    let helper = step.subagents().next().unwrap();
    assert_eq!(helper.status, SubagentStatus::Stopped);
    assert_eq!(
        helper.status_line(),
        "stopped before it reported its tokens \u{b7} 1:01"
    );
    assert_eq!(
        helper.usage_label(),
        "1:01 \u{b7} stopped before it reported its tokens"
    );
    assert_eq!(step.progress.tokens_used, 0);
}

/// A run's history saves each event as JSON tagged with its kind, and reads it back as it came
/// (BRUK-165): transcripts, questions, subagents and holds included, but for a diff, whose
/// files keep their paths and how many lines each gained and lost, without what changed in
/// them.
#[test]
fn every_event_reads_back_from_a_runs_history_as_it_came_but_a_diffs_contents() {
    use factory_types::{DiffLine, DiffLineKind};

    let claude = AgentProviderId::from_static("claude");
    let events = vec![
        RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 3,
            branch_name: "agent/fix".to_owned(),
            worktree_path: PathBuf::from("/tmp/run-1/worktree"),
            is_isolated_worktree: true,
            steps: vec![PlannedStepSummary {
                step_id: "review".to_owned(),
                node_path: path("review"),
                title: "Review".to_owned(),
                actor_badge: "Claude".to_owned(),
                step_kind: "agent_task".to_owned(),
            }],
        },
        RunnerEvent::ChartStarted {
            diagram: Default::default(),
        },
        RunnerEvent::TranscriptAppended {
            step_index: 0,
            node_path: path("review"),
            entry: StepTranscriptEntry::UserSteering {
                record: None,
                message: "Look at the tests first".to_owned(),
            },
        },
        RunnerEvent::PermissionRequested {
            step_index: 0,
            node_path: path("review"),
            step_title: "Review".to_owned(),
            provider: claude.clone(),
            prompt: PermissionPrompt {
                id: "perm-1".to_owned(),
                agent: "Claude's subagent Scout (scout-1)".to_owned(),
                tool_call_id: "t1".to_owned(),
                title: "Fetch the docs".to_owned(),
                mcp_arguments: None,
                kind: factory_module_api::agent::ToolKind::Fetch,
                network_host: Some("docs.rs".to_owned()),
                command: None,
                escapes_sandbox: false,
                working_dir: PathBuf::from("/tmp/run-1/worktree"),
                timeout: Duration::from_secs(600),
                subagent: Some(factory_modules::PromptSubagent {
                    label: "Scout (scout-1)".to_owned(),
                    parent: "Review".to_owned(),
                }),
            },
        },
        RunnerEvent::PermissionSettled {
            step_index: 0,
            node_path: path("review"),
            prompt_id: "perm-1".to_owned(),
            how: PromptSettled::TimedOut,
        },
        RunnerEvent::SubagentFinished {
            step_index: 0,
            node_path: path("review"),
            subagent_id: "scout".to_owned(),
            subagent_name: "Scout".to_owned(),
            child_id: "scout-1".to_owned(),
            outcome: ChildOutcome::Refused,
            report: "Scout couldn't start.".to_owned(),
            duration_ms: None,
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            tokens_unreported: false,
        },
        RunnerEvent::RunHeld {
            report: Box::new(RunHoldReport {
                checkout_attempts: None,
                before: HeldStep {
                    index: 0,
                    title: "Review".to_owned(),
                    path: path("review"),
                },
                blocked: AgentStepRef {
                    step_id: "review".to_owned(),
                    title: "Review".to_owned(),
                    agent: StepAgent {
                        provider: claude.clone(),
                        model: Some("opus".to_owned()),
                    },
                },
                hold: AgentHold {
                    needs_sign_in: false,
                    cause: "Claude's module is turned off".to_owned(),
                },
                ahead: Vec::new(),
                quiet: Some(Duration::from_secs(900)),
                quiet_subagents: vec!["Scout (scout-1)".to_owned()],
                signed_out: false,
                moved: None,
                settings_changed: false,
                merge_conflict: None,
                resume: None,
            }),
        },
        RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: None,
            status: RunExecutionState::TimedOut,
            total_duration_ms: 901_000,
            total_tokens: 12,
            total_cost_micros: 30,
            cost_is_estimate: true,
            estimated_cost_micros: 30,
            cost_unreported: false,
            summary: "Timed out at step 'Review'".to_owned(),
            error: None,
        },
    ];
    for event in &events {
        let json = event.to_history_json().unwrap();
        assert_eq!(
            RunnerEvent::from_history_json(&json).unwrap(),
            *event,
            "{json}"
        );
    }
    assert!(
        events
            .last()
            .unwrap()
            .to_history_json()
            .unwrap()
            .starts_with(r#"{"kind":"run_finished","#)
    );

    let diff = RunnerEvent::DiffUpdated {
        diffs: vec![DiffFileChange {
            path: "notes.txt".to_owned(),
            additions: 2,
            deletions: 1,
            hunk_header: "@@ -1 +1,2 @@".to_owned(),
            lines: vec![DiffLine {
                kind: DiffLineKind::Added,
                text: "the plan".to_owned(),
            }],
        }],
    };
    let json = diff.to_history_json().unwrap();
    assert!(!json.contains("the plan"), "{json}");
    assert_eq!(
        RunnerEvent::from_history_json(&json).unwrap(),
        RunnerEvent::DiffUpdated {
            diffs: vec![DiffFileChange {
                path: "notes.txt".to_owned(),
                additions: 2,
                deletions: 1,
                ..DiffFileChange::default()
            }],
        }
    );
}

#[test]
fn a_run_starting_counts_its_usage_from_nothing() {
    let mut view = WorkflowRunViewData::empty("repo", "Fix");
    view.usage.spent_micros = 400_000;
    view.usage.cost_unreported = true;
    let started = RunnerEvent::RunStarted {
        run_id: "run-1".to_owned(),
        run_number: 1,
        branch_name: "agent/fix".to_owned(),
        worktree_path: PathBuf::from("/tmp/run-1/worktree"),
        is_isolated_worktree: true,
        steps: Vec::new(),
    };
    apply_runner_event_to_view_data(&mut view, &started);
    assert_eq!(view.usage, RunUsage::default());
}

#[test]
fn a_run_starting_gives_each_step_its_id_and_kind() {
    let mut view = WorkflowRunViewData::empty("repo", "Fix");
    let planned = |step_id: &str, step_kind: &str| PlannedStepSummary {
        step_id: step_id.to_owned(),
        node_path: path(step_id),
        title: step_id.to_owned(),
        actor_badge: String::new(),
        step_kind: step_kind.to_owned(),
    };
    let started = RunnerEvent::RunStarted {
        run_id: "run-1".to_owned(),
        run_number: 1,
        branch_name: "agent/fix".to_owned(),
        worktree_path: PathBuf::from("/tmp/run-1/worktree"),
        is_isolated_worktree: true,
        steps: vec![
            planned("plan", "agent_task"),
            planned("test", "shell_command"),
        ],
    };
    apply_runner_event_to_view_data(&mut view, &started);
    let kinds: Vec<(&str, Option<StepKind>)> = view
        .steps
        .iter()
        .map(|step| (step.step_id.as_str(), step.kind()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("plan", Some(StepKind::AgentTask)),
            ("test", Some(StepKind::ShellCommand)),
        ]
    );

    // A planned summary saved before steps had kinds still reads.
    let old: PlannedStepSummary = serde_json::from_value(serde_json::json!({
        "step_id": "plan", "title": "Plan", "actor_badge": "Agent"
    }))
    .unwrap();
    assert_eq!(old.step_kind, "");
}

#[test]
fn a_terminal_error_belongs_to_the_originating_visit_even_if_another_started_last() {
    let mut view = WorkflowRunViewData::starting("repo", "Check", 1);
    view.steps = vec![RunStepDetail::default(); 2];
    view.active_step_index = 1;
    view.steps[0]
        .transcript
        .push(StepTranscriptEntry::AgentTurn {
            record: None,
            badge: "Claude".into(),
            attempt_banner: None,
            body: "try".into(),
        });
    let end = RunnerEvent::RunFinished {
        workflow_started: true,
        failed_step_index: Some(0),
        status: RunExecutionState::Failed,
        total_duration_ms: 100,
        total_tokens: 0,
        total_cost_micros: 0,
        cost_is_estimate: false,
        estimated_cost_micros: 0,
        cost_unreported: false,
        summary: "Failed 'Check' at step 1".into(),
        error: Some("Retry limit reached".into()),
    };
    let saved = RunnerEvent::from_history_json(&end.to_history_json().unwrap()).unwrap();
    apply_runner_event_to_view_data(&mut view, &end);
    apply_runner_event_to_view_data(&mut view, &saved);
    assert_eq!(view.active_step_index, 0);
    assert!(view.steps[1].transcript.is_empty());
    assert!(matches!(view.steps[0].transcript.as_slice(), [
        StepTranscriptEntry::AgentTurn { .. },
        StepTranscriptEntry::Failure { message, .. },
    ] if message == "Failed 'Check': Retry limit reached"));
}

#[test]
fn pausing_tracks_both_lanes_until_the_saved_end_and_resume_acknowledgements() {
    use RunExecutionState as State;
    use factory_workflows::RunStepStatus as Step;
    let mut view = WorkflowRunViewData::starting("project", "workflow", 4);
    for title in ["Compile", "Review"] {
        view.steps.push(RunStepDetail {
            title: title.into(),
            status: Step::Running,
            ..Default::default()
        });
    }
    let changed = |index, status| RunnerEvent::StepStatusChanged {
        step_index: index,
        node_path: path("job"),
        planned: None,
        status,
        output_preview: String::new(),
    };
    assert!(view.toggle_pause());
    assert!(view.footer_summary().contains("Compile, Review"));
    apply_runner_event_to_view_data(&mut view, &changed(0, Step::Done));
    assert_eq!(view.execution_state, State::Pausing);
    assert!(!view.footer_summary().contains("Compile"));
    assert!(view.footer_summary().contains("Review"));
    apply_runner_event_to_view_data(&mut view, &changed(1, Step::Done));
    assert_eq!(view.execution_state, State::Pausing);
    assert!(!view.toggle_pause());
    apply_runner_event_to_view_data(
        &mut view,
        &RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: None,
            status: State::Paused,
            total_duration_ms: 101,
            total_tokens: 12,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: "Saved".into(),
            error: None,
        },
    );
    assert_eq!(view.execution_state, State::Paused);
    apply_runner_event_to_view_data(&mut view, &changed(0, Step::Done));
    assert_eq!(view.execution_state, State::Paused);
    assert!(view.toggle_pause());
    assert_eq!(view.execution_state, State::Resuming);
    assert!(!view.toggle_pause());
    apply_runner_event_to_view_data(
        &mut view,
        &RunnerEvent::RunResumed {
            step_index: 1,
            node_path: path("job"),
            branch_name: "main".into(),
            retried: false,
        },
    );
    assert_eq!(view.execution_state, State::Running);
    assert_eq!(view.usage.tokens, 12);
    assert!(view.steps.iter().all(|step| step.status == Step::Done));
}

fn questions_requested(id: &str, questions: &[(&str, &[&str])]) -> RunnerEvent {
    RunnerEvent::QuestionsRequested {
        id: id.to_owned(),
        step_index: 0,
        node_path: path("plan"),
        step_title: "Plan".to_owned(),
        provider: AgentProviderId::from_static("claude"),
        questions: questions
            .iter()
            .map(|(question, options)| factory_types::AgentQuestion {
                question: (*question).to_owned(),
                options: options.iter().map(|option| (*option).to_owned()).collect(),
            })
            .collect(),
        usage: factory_workflows::RunUsage::default(),
        elapsed_ms: 1_000,
    }
}

fn conversation_view() -> WorkflowRunViewData {
    let mut view = WorkflowRunViewData::starting("project", "workflow", 4);
    view.steps.push(RunStepDetail {
        title: "Plan".into(),
        node_path: path("plan"),
        status: factory_workflows::RunStepStatus::Running,
        ..Default::default()
    });
    view
}

/// What the run view keeps of its steps, as the run's chat area reads it and as it is saved.
fn step_text(view: &WorkflowRunViewData) -> String {
    serde_json::to_string(&view.steps[0]).expect("a step serializes")
}

/// The open run's chat area shows the round the agent waits on (BRUK-911): which round it is, so
/// an answer from there reaches that round, each question and each suggested option. Once the
/// answers are saved the step leaves the wait, and a follow-up round shows there too.
#[test]
fn the_run_view_shows_each_question_round_with_its_options_and_follow_ups() {
    use factory_workflows::RunStepStatus as Step;
    let mut view = conversation_view();
    apply_runner_event_to_view_data(
        &mut view,
        &questions_requested(
            "round-first-911",
            &[
                (
                    "Which database should the cache use?",
                    &["Postgres-911", "SQLite-911"],
                ),
                ("Who reviews the migration?", &[]),
            ],
        ),
    );
    assert_eq!(view.steps[0].status, Step::WaitingForAnswers);
    let shown = step_text(&view);
    for expected in [
        "round-first-911",
        "Which database should the cache use?",
        "Postgres-911",
        "SQLite-911",
        "Who reviews the migration?",
    ] {
        assert!(
            shown.contains(expected),
            "the run view should show {expected:?} of the pending round, but its step was {shown}"
        );
    }

    apply_runner_event_to_view_data(
        &mut view,
        &RunnerEvent::AnswersSaved {
            id: "round-first-911".to_owned(),
            step_index: 0,
            node_path: path("plan"),
        },
    );
    assert_ne!(view.steps[0].status, Step::WaitingForAnswers);

    apply_runner_event_to_view_data(
        &mut view,
        &questions_requested(
            "round-follow-up-911",
            &[(
                "Should the old cache be dropped?",
                &["Drop-911", "Keep-911"],
            )],
        ),
    );
    assert_eq!(view.steps[0].status, Step::WaitingForAnswers);
    let shown = step_text(&view);
    for expected in [
        "round-follow-up-911",
        "Should the old cache be dropped?",
        "Drop-911",
        "Keep-911",
    ] {
        assert!(
            shown.contains(expected),
            "the run view should show {expected:?} of the follow-up round, but its step was {shown}"
        );
    }
}

/// A run saved while it waits for answers comes back after a restart with the round still in its
/// run view (BRUK-911), as it comes back in the Inbox.
#[test]
fn a_pending_question_round_comes_back_with_the_saved_run_view() {
    let mut view = conversation_view();
    apply_runner_event_to_view_data(
        &mut view,
        &questions_requested(
            "round-saved-911",
            &[(
                "Which branch should it target?",
                &["main-911", "release-911"],
            )],
        ),
    );
    let saved = serde_json::to_string(&view).expect("the view saves");
    let restored: WorkflowRunViewData = serde_json::from_str(&saved).expect("the view loads");
    assert_eq!(
        restored.steps[0].status,
        factory_workflows::RunStepStatus::WaitingForAnswers
    );
    let shown = step_text(&restored);
    for expected in [
        "round-saved-911",
        "Which branch should it target?",
        "main-911",
        "release-911",
    ] {
        assert!(
            shown.contains(expected),
            "the restored run view should show {expected:?} of the pending round, but its step was {shown}"
        );
    }
}
