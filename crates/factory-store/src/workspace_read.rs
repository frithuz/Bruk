//! What modules with the `workspace_read` capability read of Bruk's window (BRUK-83): the selected
//! project, the run open in the run view, its selected step, a step's output and the run's changes.
//!
//! Modules read it from worker threads, so the window keeps a copy of what it shows where they can
//! reach it ([`window`]), taken on the UI thread: right before Bruk calls a module (to draw a view,
//! handle one of its controls or run a command), and shortly after what the window shows changes
//! ([`watch_window_for_module_views`]). The copy keeps the run view's own data; turning it into
//! the snapshots modules get happens on their thread, when they ask.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use factory_module_api::{
    ModuleError,
    commands::RunState,
    services::{
        DiffFile, DiffSnapshot, MAX_DIFF_BYTES, MAX_STEP_OUTPUT_BYTES, ProjectSnapshot,
        RunSnapshot, StepBinding, StepLane, StepOutput, StepOutputEntry, StepOutputName,
        StepSnapshot, StepState, WorkspaceReadService,
    },
};
use factory_workflows::{
    DiffLineKind, EditorSelection, RunExecutionState, RunStepDetail, RunStepStatus,
    StepTranscriptEntry, WorkflowRunViewData,
};
use nsh_core::prelude::*;

use crate::{
    runs::view::run_views,
    shell::{ActiveView, active_view},
    state::core,
    workflow_editor::workflow_editors,
};

/// How long after the window changes its copy is taken again, so a run's stream of events takes
/// one copy for a burst rather than one each.
const RECAPTURE_DELAY: Duration = Duration::from_millis(150);

#[derive(Default)]
struct Shown {
    project: Option<ProjectSnapshot>,
    run: Option<Arc<WorkflowRunViewData>>,
    /// The selected step's index in the run.
    selected_step: Option<usize>,
}

/// The copy of what Bruk's window shows that modules read, behind the host's capability check.
#[derive(Default)]
pub(crate) struct WindowSnapshot {
    shown: Mutex<Shown>,
}

/// This Bruk's copy, which its module host reads: each Bruk open in the process (tests open
/// several) has its own window.
#[derive(Clone, Default)]
struct Window(Arc<WindowSnapshot>);

/// This Bruk's copy of what its window shows, for its module host. Call it on the UI thread.
pub(crate) fn window() -> Arc<WindowSnapshot> {
    global::<Window>().with_untracked(|window| Arc::clone(&window.0))
}

impl WindowSnapshot {
    fn with<T>(&self, f: impl FnOnce(&Shown) -> T) -> T {
        f(&self.shown.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set(&self, shown: Shown) {
        *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = shown;
    }
}

/// Copies what the window shows now into [`window`]. Call it on the UI thread.
pub(crate) fn capture_window() {
    let project = core().with_untracked(|core| {
        core.selected_project
            .and_then(|id| core.factory.project(id))
            .map(|project| {
                ProjectSnapshot::new(project.id, project.name.clone(), project.root_path.clone())
                    .with_default_branch(project.default_branch.clone())
                    .with_description(project.description.clone())
            })
    });
    let (run, selected_step) = core().with_untracked(|core| {
        run_views().with_untracked(|views| {
            if views.active_workflow_run_key.0.is_empty() {
                return (None, None);
            }
            let run = views.active_workflow_run_clone(core);
            if run.is_empty() {
                return (None, None);
            }
            let selected = (!run.steps.is_empty())
                .then(|| views.workflow_run_selected_step.min(run.steps.len() - 1));
            (Some(Arc::new(run)), selected)
        })
    });
    window().set(Shown {
        project,
        run,
        selected_step,
    });
}

/// What, changing, makes the window draw modules' views again: the selected project, the page,
/// the run open in the run view, its selected step, where the run is, and the step selected in the
/// Workflow Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectionKey {
    project: Option<u64>,
    view: ActiveView,
    run: (String, String),
    selected_step: usize,
    run_state: Option<RunExecutionState>,
    active_step: Option<usize>,
    editor_step: Option<String>,
}

fn selection_key() -> SelectionKey {
    let project = core().with(|core| core.selected_project);
    let view = active_view();
    let (run, selected_step, run_state, active_step) = core().with(|core| {
        run_views().with(|views| {
            let state = views.active_workflow_run_open_state(core);
            let active = views
                .workflow_runs_detail
                .get(&views.active_workflow_run_key)
                .map(|run| run.active_step_index);
            (
                views.active_workflow_run_key.clone(),
                views.workflow_run_selected_step,
                state,
                active,
            )
        })
    });
    let editor_step = workflow_editors().with(|editors| {
        let doc = editors
            .workflow_editors
            .get(&editors.active_workflow_editor_key)?;
        match &doc.selected {
            EditorSelection::Step(id) => Some(id.clone()),
            _ => None,
        }
    });
    SelectionKey {
        project,
        view,
        run,
        selected_step,
        run_state,
        active_step,
        editor_step,
    }
}

/// Keeps the copy of the window modules read up to date as the window changes, and draws the modules' views that show
/// again when the selected project, page, run, step or the run's progress changes. Call it once
/// per window, from inside it.
pub fn watch_window_for_module_views() {
    capture_window();
    let last = Rc::new(RefCell::new(None::<SelectionKey>));
    // Whether this window's copy is due to be taken again already. Each window keeps its own, so
    // windows on the same engine thread (tests open several) don't put off each other's.
    let recapture_pending = Rc::new(Cell::new(false));
    effect(move || {
        let key = selection_key();
        // Every change to a run's view, so the copy follows the run as it goes.
        run_views().with(|_| ());
        let changed = last.borrow().as_ref() != Some(&key);
        *last.borrow_mut() = Some(key);
        if changed {
            capture_window();
            crate::module_views::redraw_shown_module_views();
            return;
        }
        if recapture_pending.replace(true) {
            return;
        }
        let pending = Rc::clone(&recapture_pending);
        Owner::detached().run(|| {
            set_timeout(RECAPTURE_DELAY, move || {
                pending.set(false);
                capture_window();
            })
        });
    });
}

fn run_state(state: RunExecutionState) -> RunState {
    match state {
        RunExecutionState::Running => RunState::Running,
        RunExecutionState::Paused => RunState::Paused,
        RunExecutionState::NeedsApproval => RunState::NeedsApproval,
        RunExecutionState::Succeeded => RunState::Succeeded,
        RunExecutionState::Failed => RunState::Failed,
        RunExecutionState::Stopped => RunState::Stopped,
        RunExecutionState::Frozen => RunState::Frozen,
        RunExecutionState::NeedsSignIn => RunState::NeedsSignIn,
        RunExecutionState::TimedOut => RunState::TimedOut,
        RunExecutionState::SettingsChanged => RunState::SettingsChanged,
        RunExecutionState::MergeConflict => RunState::MergeConflict,
    }
}

fn step_state(status: RunStepStatus) -> StepState {
    match status {
        RunStepStatus::Done => StepState::Done,
        RunStepStatus::Running => StepState::Running,
        RunStepStatus::Paused => StepState::Paused,
        RunStepStatus::NeedsApproval => StepState::NeedsApproval,
        RunStepStatus::Queued => StepState::Queued,
        RunStepStatus::Failed => StepState::Failed,
        RunStepStatus::Stopped => StepState::Stopped,
        RunStepStatus::TimedOut => StepState::TimedOut,
        RunStepStatus::NeedsSignIn => StepState::NeedsSignIn,
        RunStepStatus::Skipped => StepState::Skipped,
    }
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn step_snapshot(index: usize, step: &RunStepDetail, run: &WorkflowRunViewData) -> StepSnapshot {
    let mut snapshot = StepSnapshot::new(index + 1, step.title.clone(), step_state(step.status));
    if let Some(id) = non_empty(&step.step_id) {
        snapshot = snapshot.with_id(id);
    }
    if let Some(kind) = step.kind() {
        snapshot = snapshot.with_kind(kind);
    }
    if let Some(agent) = non_empty(&step.agent.agent_name) {
        snapshot = snapshot.with_agent(agent);
    }
    if let Some(provider) = non_empty(&step.agent.provider) {
        snapshot = snapshot.with_provider(provider);
    }
    if let Some(model) = non_empty(&step.agent.model) {
        snapshot = snapshot.with_model(model);
    }
    if let Some(duration) = step.duration.as_deref().and_then(non_empty) {
        snapshot = snapshot.with_duration(duration);
    }
    for input in &step.inputs {
        snapshot = snapshot.with_input(StepBinding::new(input.name.clone(), input.source.clone()));
    }
    for output in &step.outputs {
        snapshot = snapshot.with_output(StepOutputName::new(output.name.clone(), output.pending));
    }
    // The lane of a parallel block it runs in (BRUK-175).
    if let Some((block, lane)) = run.diagram.lane_of(&step.node_path) {
        snapshot = snapshot.with_lane(StepLane::new(block.to_string(), lane));
    }
    snapshot
}

fn run_snapshot(run: &WorkflowRunViewData) -> RunSnapshot {
    let mut snapshot = RunSnapshot::new(
        run.project_name.clone(),
        run.workflow_name.clone(),
        run.run_number,
        run_state(run.execution_state),
    )
    .with_elapsed(run.total_elapsed.clone())
    .with_cost_micros(run.usage.spent_micros)
    .with_cost_is_estimate(run.usage.cost_is_estimate)
    .with_cost_unreported(run.usage.cost_unreported);
    if let Some(branch) = non_empty(&run.branch_name) {
        snapshot = snapshot.with_branch(branch);
    }
    if let Some(worktree) = non_empty(&run.worktree_name) {
        snapshot = snapshot.with_worktree(worktree);
    }
    if !run.steps.is_empty() {
        snapshot = snapshot.with_current_step(run.active_step_index.min(run.steps.len() - 1) + 1);
    }
    for (index, step) in run.steps.iter().enumerate() {
        // Several at once in parallel blocks' lanes (BRUK-175).
        if step.status == RunStepStatus::Running {
            snapshot = snapshot.with_running_step(index + 1);
        }
        snapshot = snapshot.with_step(step_snapshot(index, step, run));
    }
    snapshot
}

fn output_entry(entry: &StepTranscriptEntry) -> Option<StepOutputEntry> {
    Some(match entry {
        StepTranscriptEntry::AgentTurn { body, .. } => {
            StepOutputEntry::AgentMessage { text: body.clone() }
        }
        StepTranscriptEntry::ToolCall {
            verb,
            target,
            status_text,
            output_lines,
            ..
        } => StepOutputEntry::ToolCall {
            verb: verb.clone(),
            target: target.clone(),
            status: status_text.clone(),
            output: output_lines
                .iter()
                .map(|line| {
                    let mut text = String::new();
                    if let Some(badge) = &line.badge {
                        text.push_str(badge);
                        text.push(' ');
                    }
                    text.push_str(&line.text);
                    if let Some(suffix) = &line.muted_suffix {
                        text.push(' ');
                        text.push_str(suffix);
                    }
                    text
                })
                .collect(),
        },
        StepTranscriptEntry::UserSteering { message } => StepOutputEntry::Steering {
            message: message.clone(),
        },
        StepTranscriptEntry::McpProblem { problem } => StepOutputEntry::Notice {
            message: problem.title(),
        },
        StepTranscriptEntry::SecretProblem { problem } => StepOutputEntry::Notice {
            message: problem.title(),
        },
        StepTranscriptEntry::Notice { message } => StepOutputEntry::Notice {
            message: message.clone(),
        },
        // A subagent's run reads as a call of it, with its report as what it gave back.
        StepTranscriptEntry::Subagent { run } => StepOutputEntry::ToolCall {
            verb: "Subagent".to_owned(),
            target: run.label(),
            status: run.status_line(),
            output: run.report.lines().map(str::to_owned).collect(),
        },
        StepTranscriptEntry::SubagentWait { wait } => StepOutputEntry::Notice {
            message: format!("Waited for subagents: {}", wait.headline()),
        },
        #[allow(unreachable_patterns)]
        _ => return None,
    })
}

fn entry_len(entry: &StepOutputEntry) -> usize {
    match entry {
        StepOutputEntry::AgentMessage { text } => text.len(),
        StepOutputEntry::ToolCall {
            verb,
            target,
            status,
            output,
        } => {
            verb.len() + target.len() + status.len() + output.iter().map(String::len).sum::<usize>()
        }
        StepOutputEntry::Steering { message } | StepOutputEntry::Notice { message } => {
            message.len()
        }
        _ => 0,
    }
}

/// Step `index`'s output, its newest entries first to go in, up to [`MAX_STEP_OUTPUT_BYTES`].
pub(crate) fn step_output(index: usize, step: &RunStepDetail) -> StepOutput {
    let entries: Vec<StepOutputEntry> = step.transcript.iter().filter_map(output_entry).collect();
    let mut kept = 0;
    let mut budget = MAX_STEP_OUTPUT_BYTES;
    for entry in entries.iter().rev() {
        let len = entry_len(entry);
        if len > budget {
            break;
        }
        budget -= len;
        kept += 1;
    }
    let skip = entries.len() - kept;
    let mut output = StepOutput::new(index + 1).with_truncated(skip > 0);
    for entry in entries.into_iter().skip(skip) {
        output = output.with_entry(entry);
    }
    output
}

/// The run's changes, every file's path and counts, and their patches up to [`MAX_DIFF_BYTES`].
pub(crate) fn run_diff(run: &WorkflowRunViewData) -> DiffSnapshot {
    let mut snapshot = DiffSnapshot::new();
    let mut budget = MAX_DIFF_BYTES;
    let mut truncated = false;
    for change in &run.diffs {
        let mut patch = String::new();
        if !change.hunk_header.is_empty() {
            patch.push_str(&change.hunk_header);
            patch.push('\n');
        }
        for line in &change.lines {
            patch.push(match line.kind {
                DiffLineKind::Added => '+',
                DiffLineKind::Removed => '-',
                DiffLineKind::Context => ' ',
            });
            patch.push_str(&line.text);
            patch.push('\n');
        }
        if patch.len() > budget {
            truncated = true;
            patch.clear();
        } else {
            budget -= patch.len();
        }
        snapshot = snapshot.with_file(
            DiffFile::new(change.path.clone(), change.additions, change.deletions)
                .with_patch(patch),
        );
    }
    snapshot.with_truncated(truncated)
}

impl WorkspaceReadService for WindowSnapshot {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        Ok(self.with(|shown| shown.project.clone()))
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        let run = self.with(|shown| shown.run.clone());
        Ok(run.map(|run| run_snapshot(&run)))
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        let (run, selected) = self.with(|shown| (shown.run.clone(), shown.selected_step));
        Ok(run.zip(selected).and_then(|(run, index)| {
            run.steps
                .get(index)
                .map(|step| step_snapshot(index, step, &run))
        }))
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        let run = self.with(|shown| shown.run.clone());
        Ok(run.and_then(|run| {
            let index = step.checked_sub(1)?;
            run.steps
                .get(index)
                .map(|detail| step_output(index, detail))
        }))
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        let run = self.with(|shown| shown.run.clone());
        Ok(run.map(|run| run_diff(&run)))
    }
}

#[cfg(test)]
mod tests {
    use factory_workflows::{
        DiffFileChange, DiffLine, StepAgentInfo, StepIoBinding, StepOutputChip, TerminalBadgeTone,
        TerminalLine, ToolStatusTone,
    };

    use super::*;

    fn run() -> WorkflowRunViewData {
        let mut run = WorkflowRunViewData::empty("api-gateway", "Release prep");
        run.run_number = 42;
        run.execution_state = RunExecutionState::Running;
        run.branch_name = "bruk/release-prep".into();
        run.total_elapsed = "4:02".into();
        run.active_step_index = 1;
        run.usage.spent_micros = 840_000;
        run.steps = vec![
            RunStepDetail {
                title: "Plan".into(),
                status: RunStepStatus::Done,
                ..RunStepDetail::default()
            },
            RunStepDetail {
                title: "Implement".into(),
                step_id: "implement".into(),
                step_kind: "agent_task".into(),
                status: RunStepStatus::Running,
                agent: StepAgentInfo {
                    agent_name: "implementer".into(),
                    provider: "Claude".into(),
                    ..StepAgentInfo::default()
                },
                inputs: vec![StepIoBinding {
                    name: "plan".into(),
                    source: "steps.plan.outputs.plan".into(),
                }],
                outputs: vec![StepOutputChip {
                    name: "summary".into(),
                    pending: true,
                }],
                transcript: vec![
                    StepTranscriptEntry::AgentTurn {
                        badge: "Cl".into(),
                        attempt_banner: None,
                        body: "Changing the router.".into(),
                    },
                    StepTranscriptEntry::ToolCall {
                        verb: "Ran".into(),
                        target: "cargo test".into(),
                        status_text: "Passed".into(),
                        status_tone: ToolStatusTone::Success,
                        output_lines: vec![TerminalLine {
                            badge: Some("PASS".into()),
                            badge_tone: TerminalBadgeTone::Pass,
                            text: "router::tests".into(),
                            muted_suffix: Some("(3 tests)".into()),
                        }],
                        expanded: false,
                    },
                    StepTranscriptEntry::UserSteering {
                        message: "Keep the old route.".into(),
                    },
                ],
                ..RunStepDetail::default()
            },
        ];
        run.diffs = vec![DiffFileChange {
            path: "src/router.rs".into(),
            additions: 1,
            deletions: 1,
            hunk_header: "@@ -1,2 +1,2 @@".into(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    text: "mod router;".into(),
                },
                DiffLine {
                    kind: DiffLineKind::Removed,
                    text: "fn old() {}".into(),
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "fn route() {}".into(),
                },
            ],
        }];
        run
    }

    #[test]
    fn the_run_view_becomes_the_snapshots_modules_read() {
        let window = WindowSnapshot::default();
        assert_eq!(window.active_run().unwrap(), None);
        assert_eq!(window.selected_step().unwrap(), None);
        assert_eq!(window.run_diff().unwrap(), None);

        window.set(Shown {
            project: Some(ProjectSnapshot::new(7, "api-gateway", "/tmp/api")),
            run: Some(Arc::new(run())),
            selected_step: Some(1),
        });
        let snapshot = window.active_run().unwrap().unwrap();
        assert_eq!(snapshot.run_number, 42);
        assert_eq!(snapshot.state, RunState::Running);
        assert_eq!(snapshot.branch.as_deref(), Some("bruk/release-prep"));
        assert_eq!(snapshot.worktree, None);
        assert_eq!(snapshot.current_step, Some(2));
        assert_eq!(snapshot.cost_micros, 840_000);
        assert_eq!(snapshot.steps.len(), 2);
        assert_eq!(snapshot.steps[0].state, StepState::Done);

        let step = window.selected_step().unwrap().unwrap();
        assert_eq!(step.number, 2);
        assert_eq!(step.title, "Implement");
        assert_eq!(step.id.as_deref(), Some("implement"));
        assert_eq!(
            step.kind,
            Some(factory_module_api::steps::StepKind::AgentTask)
        );
        // A step saved before steps knew their id and kind says neither.
        assert_eq!(
            (snapshot.steps[0].id.as_deref(), &snapshot.steps[0].kind),
            (None, &None)
        );
        assert_eq!(step.agent.as_deref(), Some("implementer"));
        assert_eq!(step.provider.as_deref(), Some("Claude"));
        assert_eq!(step.inputs[0].source, "steps.plan.outputs.plan");
        assert!(step.outputs[0].pending);

        let output = window.step_output(2).unwrap().unwrap();
        assert_eq!(
            output.entries,
            [
                StepOutputEntry::AgentMessage {
                    text: "Changing the router.".into()
                },
                StepOutputEntry::ToolCall {
                    verb: "Ran".into(),
                    target: "cargo test".into(),
                    status: "Passed".into(),
                    output: vec!["PASS router::tests (3 tests)".into()],
                },
                StepOutputEntry::Steering {
                    message: "Keep the old route.".into()
                },
            ]
        );
        assert!(!output.truncated);
        assert_eq!(window.step_output(0).unwrap(), None);
        assert_eq!(window.step_output(3).unwrap(), None);

        let diff = window.run_diff().unwrap().unwrap();
        assert_eq!(diff.files[0].path, "src/router.rs");
        assert_eq!(
            diff.files[0].patch,
            "@@ -1,2 +1,2 @@\n mod router;\n-fn old() {}\n+fn route() {}\n"
        );
        assert!(!diff.truncated);
        assert_eq!(
            window.selected_project().unwrap().unwrap().name,
            "api-gateway"
        );
    }

    /// A step a branch skipped (BRUK-173) shows to modules as skipped.
    #[test]
    fn a_step_a_branch_skipped_shows_as_skipped() {
        let mut run = run();
        run.steps.push(RunStepDetail {
            number: 3,
            title: "Write docs".into(),
            status: RunStepStatus::Skipped,
            ..RunStepDetail::default()
        });
        let window = WindowSnapshot::default();
        window.set(Shown {
            project: None,
            run: Some(Arc::new(run)),
            selected_step: Some(2),
        });
        let snapshot = window.active_run().unwrap().unwrap();
        assert_eq!(snapshot.steps[2].state, StepState::Skipped);
        assert_eq!(
            window.selected_step().unwrap().unwrap().state,
            StepState::Skipped
        );
    }

    /// Steps in a parallel block's lanes (BRUK-175) say which lane, and the run which of its steps
    /// run at once.
    #[test]
    fn steps_in_lanes_say_their_lane_and_the_run_which_run_at_once() {
        use factory_workflows::graph::{
            BlockKind, DiagramBlock, DiagramItem, DiagramLane, DiagramStep, WorkflowDiagram,
        };
        let path = |text: &str| text.parse::<factory_workflows::NodePath>().unwrap();
        let mut run = run();
        run.steps[0].node_path = path("plan");
        run.steps[0].status = RunStepStatus::Running;
        run.steps[1].node_path = path("checks/lint/lint");
        run.steps[1].status = RunStepStatus::Running;
        let step = |at: &str| {
            DiagramItem::Step(DiagramStep {
                path: path(at),
                title: at.into(),
                step_kind: "shell_command".into(),
                actor_badge: "Shell".into(),
                on_failure: None,
            })
        };
        run.diagram = WorkflowDiagram {
            items: vec![
                step("plan"),
                DiagramItem::Block(DiagramBlock {
                    path: path("checks"),
                    title: "Checks".into(),
                    kind: BlockKind::Parallel {
                        join: factory_workflows::JoinMode::All,
                        on_lane_failure: None,
                        lanes: vec![
                            DiagramLane { id: "lint".into() },
                            DiagramLane { id: "test".into() },
                        ],
                    },
                    rows: vec![
                        vec![step("checks/lint/lint")],
                        vec![step("checks/test/test")],
                    ],
                    pick: Vec::new(),
                    on_merge_conflict: Vec::new(),
                    on_failure: None,
                }),
            ],
        };
        let window = WindowSnapshot::default();
        window.set(Shown {
            project: None,
            run: Some(Arc::new(run)),
            selected_step: Some(1),
        });
        let snapshot = window.active_run().unwrap().unwrap();
        assert_eq!(snapshot.running_steps, [1, 2]);
        assert_eq!(snapshot.steps[0].lane, None);
        assert_eq!(
            snapshot.steps[1].lane,
            Some(StepLane::new("checks", "lint"))
        );
        assert_eq!(
            window.selected_step().unwrap().unwrap().lane,
            Some(StepLane::new("checks", "lint"))
        );
    }

    #[test]
    fn long_outputs_and_diffs_keep_to_their_limits() {
        let mut big = run();
        big.steps[1].transcript = (0..10)
            .map(|i| StepTranscriptEntry::AgentTurn {
                badge: String::new(),
                attempt_banner: None,
                body: format!("{i}{}", "x".repeat(MAX_STEP_OUTPUT_BYTES / 4)),
            })
            .collect();
        let output = step_output(1, &big.steps[1]);
        assert!(output.truncated);
        assert!(output.entries.len() < 10);
        // The newest entries are the ones kept.
        assert!(matches!(
            output.entries.last(),
            Some(StepOutputEntry::AgentMessage { text }) if text.starts_with('9')
        ));

        big.diffs = (0..3)
            .map(|i| DiffFileChange {
                path: format!("file{i}.txt"),
                additions: 1,
                deletions: 0,
                hunk_header: String::new(),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Added,
                    text: "y".repeat(MAX_DIFF_BYTES / 2),
                }],
            })
            .collect();
        let diff = run_diff(&big);
        assert!(diff.truncated);
        assert_eq!(diff.files.len(), 3, "every file is listed");
        assert!(diff.files[2].patch.is_empty());
    }
}
