//! Apply live and persisted events through the same run view transitions.

use factory_types::{SubagentEnd, SubagentStatus};
use factory_workflows::{
    node_path::NodePath,
    run_status::RunStatusEvent,
    workflow_run::{
        QuestionRound, RunStepDetail, RunStepStatus, RunUsage, StepAgentInfo, StepGitInfo,
        StepOutputChip, StepProgressInfo, WorkflowRunViewData, running_summary,
    },
};

use crate::RunnerEvent;

/// The step callout shown while the step's agent waits for a permission answer.
const PERMISSION_CALLOUT: &str = "Waiting for your answer";

const WAIT_CALLOUT: &str = "Waiting for the workflow";

fn wait_label(wait_ms: Option<u64>) -> String {
    match wait_ms {
        None => "Waiting for an event".into(),
        Some(n) if n >= 60000 && n.is_multiple_of(60000) => format!("Waiting {} min", n / 60000),
        Some(n) if n >= 1000 && n.is_multiple_of(1000) => format!("Waiting {} s", n / 1000),
        Some(n) => format!("Waiting {n} ms"),
    }
}

// A follow-up reports cumulative usage for the same row. Replace the
// previous subtotal, including when replaying a saved wait at startup.
fn replace_usage(total: &mut RunUsage, previous: Option<RunUsage>, current: &RunUsage) {
    let previous = previous.unwrap_or_default();
    total.tokens = total
        .tokens
        .saturating_add(current.tokens.saturating_sub(previous.tokens));
    total.spent_micros = total
        .spent_micros
        .saturating_add(current.spent_micros.saturating_sub(previous.spent_micros));
    total.estimated_micros = total.estimated_micros.saturating_add(
        current
            .estimated_micros
            .saturating_sub(previous.estimated_micros),
    );
    total.cost_is_estimate |= current.cost_is_estimate;
    total.cost_unreported |= current.cost_unreported;
}

fn end_machine_wait(view: &mut WorkflowRunViewData) {
    view.machine_wait = None;
    for step in &mut view.steps {
        if step
            .next_callout
            .as_ref()
            .is_some_and(|(title, _)| title == WAIT_CALLOUT)
        {
            step.next_callout = None;
        }
    }
}

/// Rebuilds the view of run `run_number` of `workflow_name` in `project_name` from its history
/// (BRUK-165): its events, oldest first, applied as Bruk applies them while the run goes, from the
/// view it starts with, and from a new one when it starts again (a run held before it started).
/// It reads as the run's saved view, but for its diff, whose files its history keeps without what
/// changed in them ([`RunnerEvent::for_history`]).
pub fn run_view_from_history<'e>(
    project_name: &str,
    workflow_name: &str,
    run_number: u32,
    events: impl IntoIterator<Item = &'e RunnerEvent>,
) -> WorkflowRunViewData {
    let starting = || WorkflowRunViewData::starting(project_name, workflow_name, run_number);
    let mut view = starting();
    for event in events {
        if matches!(event, RunnerEvent::RunStarted { .. }) {
            view = starting();
        }
        apply_runner_event_to_view_data(&mut view, event);
    }
    view
}

/// Applies a [`RunnerEvent`] directly onto a [`WorkflowRunViewData`] model for live UI rendering.
pub fn apply_runner_event_to_view_data(view: &mut WorkflowRunViewData, event: &RunnerEvent) {
    match event {
        RunnerEvent::Recorded { fact } => {
            view.facts.apply(&view.steps, fact);
            if matches!(
                fact.as_ref(),
                factory_workflows::run_facts::RunFact::StorageV1 { pause: Some(_) }
            ) {
                let _ = view.change_status(RunStatusEvent::PauseRequested);
            }
        }
        RunnerEvent::ChartStarted { diagram } => view.chart = Some(diagram.clone()),
        RunnerEvent::RunStarted {
            run_number,
            branch_name,
            worktree_path,
            is_isolated_worktree,
            steps,
            ..
        } => {
            view.run_number = *run_number;

            let _ = view.change_status(RunStatusEvent::Started);
            view.branch_name = branch_name.clone();
            view.worktree_name = worktree_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("worktree")
                .to_owned();
            view.subtitle = running_summary(branch_name);
            view.usage = RunUsage::default();
            view.steps = steps
                .iter()
                .enumerate()
                .map(|(idx, s)| RunStepDetail {
                    number: idx + 1,
                    step_id: s.step_id.clone(),
                    node_path: s.node_path.clone(),
                    step_kind: s.step_kind.clone(),
                    title: s.title.clone(),
                    status: RunStepStatus::Queued,
                    duration: None,
                    loop_badge: None,
                    actor_badge: s.actor_badge.clone(),
                    agent: StepAgentInfo {
                        agent_name: s.actor_badge.clone(),
                        agent_scope: None,
                        provider: "—".to_owned(),
                        model: "—".to_owned(),
                        sandbox: "—".to_owned(),
                        config: "—".to_owned(),
                        approvals: "—".to_owned(),
                    },
                    git: StepGitInfo {
                        mode_badge: if *is_isolated_worktree {
                            "Worktree".to_owned()
                        } else {
                            "Checkout".to_owned()
                        },
                        machine: "This Mac".to_owned(),
                        branch: branch_name.clone(),
                        checkout: view.worktree_name.clone(),
                        working_dir: worktree_path.display().to_string(),
                    },
                    progress: StepProgressInfo {
                        loop_label: None,
                        exit_when: None,
                        elapsed: "0:00".to_owned(),
                        tokens: "0 tok".to_owned(),
                        ..StepProgressInfo::default()
                    },
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    transcript: Vec::new(),
                    next_callout: None,
                    gate_id: None,
                    gate_choices: Vec::new(),
                    skipped_by: None,
                    question_round: None,
                })
                .collect();
        }
        RunnerEvent::StepStarted {
            step_index,
            node_path,
            step_id,
            title,
            actor_badge,
            attempt,
            max_attempts,
            agent_info,
            git_info,
        } => {
            while view.steps.len() <= *step_index {
                let num = view.steps.len() + 1;
                view.steps.push(RunStepDetail {
                    number: num,
                    step_id: String::new(),
                    node_path: NodePath::new(),
                    step_kind: String::new(),
                    title: title.clone(),
                    status: RunStepStatus::Queued,
                    duration: None,
                    loop_badge: None,
                    actor_badge: actor_badge.clone(),
                    agent: (**agent_info).clone(),
                    git: (**git_info).clone(),
                    progress: StepProgressInfo {
                        loop_label: None,
                        exit_when: None,
                        elapsed: "0:00".to_owned(),
                        tokens: "0 tok".to_owned(),
                        ..StepProgressInfo::default()
                    },
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    transcript: Vec::new(),
                    next_callout: None,
                    gate_id: None,
                    gate_choices: Vec::new(),
                    skipped_by: None,
                    question_round: None,
                });
            }
            let step = &mut view.steps[*step_index];
            if step.step_id.is_empty() {
                step.step_id = step_id.clone();
            }
            // The step that started is where its event says, whichever step the run planned at
            // its number: a loop's later attempts start steps past the ones it planned.
            step.node_path = node_path.clone();
            step.title = title.clone();
            step.actor_badge = actor_badge.clone();
            step.status = RunStepStatus::Running;
            step.agent = (**agent_info).clone();
            step.git = (**git_info).clone();
            if let (Some(a), Some(max)) = (attempt, max_attempts) {
                step.loop_badge = Some(format!("attempt {a}/{max}"));
                step.progress.loop_label = Some(format!("Attempt {a} of {max}"));
                view.attempt_summary = Some(format!("Attempt {a} of {max}"));
            }
            view.active_step_index = *step_index;
            view.active_provider_name = agent_info.provider.clone();
            let _ = view.change_status(RunStatusEvent::StepStarted);
        }
        RunnerEvent::StepSkipped {
            step_index,
            node_path,
            step_id,
            title,
            actor_badge,
            step_kind,
            branch,
        } => {
            while view.steps.len() <= *step_index {
                let number = view.steps.len() + 1;
                view.steps.push(RunStepDetail {
                    number,
                    ..RunStepDetail::default()
                });
            }
            // A step the run planned at its number is where a later step will start.
            let step = &mut view.steps[*step_index];
            *step = RunStepDetail {
                number: step.number,
                step_id: step_id.clone(),
                node_path: node_path.clone(),
                step_kind: step_kind.clone(),
                title: title.clone(),
                status: RunStepStatus::Skipped,
                actor_badge: actor_badge.clone(),
                agent: StepAgentInfo {
                    agent_name: actor_badge.clone(),
                    ..step.agent.clone()
                },
                git: step.git.clone(),
                skipped_by: Some(branch.clone()),
                ..RunStepDetail::default()
            };
        }
        RunnerEvent::TranscriptAppended {
            step_index, entry, ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.transcript.push(entry.clone());
            }
        }
        RunnerEvent::TranscriptReplaced {
            step_index,
            node_path,
            entry,
        } => {
            if let Some(step) = view.steps.get_mut(*step_index)
                && step.node_path == *node_path
                && step.replace_entry(entry)
            {
                return;
            }
            // No entry text, provider ID or path is safe in this warning.
            log::warn!(target:"bruk::workflow","workflow.transcript.unknown step_index={step_index}");
        }
        RunnerEvent::SubagentRunning {
            step_index,
            child_id,
            started_ms,
            ..
        } => {
            use factory_workflows::StepTranscriptEntry::Subagent;
            if let Some(Subagent { run, record }) =
                view.steps.get_mut(*step_index).and_then(|step| {
                    step.transcript
                        .iter_mut()
                        .rev()
                        .find(|e| matches!(e, Subagent { run, .. } if &run.child_id == child_id))
                })
                && run.status == SubagentStatus::Queued
            {
                run.status = SubagentStatus::Running;
                if let Some(record) = record {
                    record.started_ms = *started_ms;
                }
            }
        }
        RunnerEvent::SubagentTranscriptAppended {
            step_index,
            child_id,
            entry,
            ..
        } => {
            if let Some(run) = view
                .steps
                .get_mut(*step_index)
                .and_then(|step| step.subagent_mut(child_id))
            {
                run.entries.push(entry.clone());
            }
        }
        RunnerEvent::SubagentFinished {
            step_index,
            child_id,
            outcome,
            report,
            duration_ms,
            tokens_used,
            cost_micros,
            cost_is_estimate,
            tokens_unreported,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                if let Some(run) = step.subagent_mut(child_id) {
                    run.finish(&SubagentEnd {
                        status: outcome.status(),
                        report: report.clone(),
                        duration_ms: *duration_ms,
                        tokens: *tokens_used,
                        cost_micros: *cost_micros,
                        cost_is_estimate: *cost_is_estimate,
                        tokens_unreported: *tokens_unreported,
                    });
                }
                // The step's totals count its subagents as they end; its own turn adds to them
                // once it's over.
                let progress = &mut step.progress;
                progress.tokens_used = progress.tokens_used.saturating_add(*tokens_used);
                progress.cost_micros = progress.cost_micros.saturating_add(*cost_micros);
                progress.cost_is_estimate |= *cost_is_estimate && *cost_micros > 0;
                if progress.tokens_used > 0 {
                    progress.tokens = format!("{} tok", progress.tokens_used);
                }
            }
        }
        RunnerEvent::StepFinished {
            step_index,
            status,
            duration_ms,
            output_preview,
            tokens_used,
            cost_micros,
            cost_is_estimate,
            cost_unreported,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = *status;
                step.question_round = None;
                step.settle_calls(*status);
                step.duration = Some(format_duration_ms(*duration_ms));
                step.progress.elapsed = format_duration_ms(*duration_ms);
                if *tokens_used > 0 {
                    step.progress.tokens = format!("{tokens_used} tok");
                }
                // Everything the step used, its subagents' included.
                step.progress.tokens_used = *tokens_used;
                step.progress.cost_micros = *cost_micros;
                step.progress.cost_is_estimate = *cost_is_estimate && *cost_micros > 0;
                // A subagent still marked as running or queued didn't get to say how it ended.
                step.settle_subagents();
                if !output_preview.is_empty() && step.outputs.is_empty() {
                    step.outputs.push(StepOutputChip {
                        name: "output".to_owned(),
                        pending: false,
                    });
                }
            }
            let previous = view
                .steps
                .get_mut(*step_index)
                .and_then(|s| s.progress.conversation_usage.take());
            replace_usage(
                &mut view.usage,
                previous,
                &RunUsage {
                    tokens: *tokens_used,
                    spent_micros: *cost_micros,
                    cost_is_estimate: *cost_is_estimate,
                    estimated_micros: if *cost_is_estimate { *cost_micros } else { 0 },
                    cost_unreported: *cost_unreported,
                },
            );
            // Once no step runs, a gate waiting for a person shows (BRUK-175).
            view.settle_status();
        }
        RunnerEvent::StepStatusChanged {
            step_index,
            planned,
            status,
            ..
        } => {
            if let Some(plan) = planned {
                view.steps.resize_with(
                    view.steps.len().max(*step_index + 1),
                    RunStepDetail::default,
                );
                let step = &mut view.steps[*step_index];
                step.number = *step_index + 1;
                step.node_path.clone_from(&plan.node_path);
                step.step_id.clone_from(&plan.step_id);
                step.step_kind.clone_from(&plan.step_kind);
                step.title.clone_from(&plan.title);
                step.actor_badge.clone_from(&plan.actor_badge);
                step.agent.agent_name.clone_from(&plan.actor_badge);
            }
            if let Some(step) = view.steps.get_mut(*step_index) {
                if step.status == RunStepStatus::WaitingForAnswers
                    || *status == RunStepStatus::Stopped
                {
                    step.next_callout = None;
                }
                step.status = *status;
                if *status == RunStepStatus::Stopped {
                    step.settle_calls(*status);
                    step.gate_choices.clear();
                }
                if *status != RunStepStatus::WaitingForAnswers {
                    step.question_round = None;
                }
            }
            view.settle_status();
        }
        // The transcript entry sent alongside it carries the problem into the view.
        RunnerEvent::McpProblem { .. }
        | RunnerEvent::SecretProblem { .. }
        | RunnerEvent::McpServerFailed { .. }
        | RunnerEvent::McpServersReady { .. } => {}
        // Setup waits are independent of an operator pause.
        RunnerEvent::McpServersBlocked { step_index, .. }
        | RunnerEvent::SessionOpenTimedOut { step_index, .. } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Paused;
            }
            view.settle_status();
        }
        RunnerEvent::StepResumed { step_index, .. } => {
            let _ = view.change_status(RunStatusEvent::Unpaused);
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Running;
            }
        }
        RunnerEvent::MachineWaiting { wait_ms } => {
            let waiting = wait_label(*wait_ms);
            if let Some(step) = view.steps.get_mut(view.active_step_index) {
                step.next_callout = Some((
                    WAIT_CALLOUT.to_owned(),
                    format!("{waiting}. Stop Run ends the wait and stops the run."),
                ));
            }
            view.machine_wait = Some(waiting);
        }
        RunnerEvent::MachineWaitOver => end_machine_wait(view),
        RunnerEvent::PermissionRequested {
            step_index, prompt, ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.next_callout = Some((
                    PERMISSION_CALLOUT.to_owned(),
                    format!("{} Answer it in the Inbox.", prompt.question()),
                ));
            }
        }
        RunnerEvent::PermissionSettled { step_index, .. } => {
            if let Some(step) = view.steps.get_mut(*step_index)
                && step
                    .next_callout
                    .as_ref()
                    .is_some_and(|(title, _)| title == PERMISSION_CALLOUT)
            {
                step.next_callout = None;
            }
        }
        RunnerEvent::DiffUpdated { diffs } => {
            view.diffs = diffs.clone();
        }
        RunnerEvent::LaneDiffUpdated {
            block,
            block_name,
            lane,
            diffs,
        } => view.set_lane_diff(block, block_name, lane, diffs.clone()),
        RunnerEvent::QuestionsRequested {
            id,
            step_index,
            questions,
            usage,
            elapsed_ms,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::WaitingForAnswers;
                let previous = step.progress.conversation_usage.replace(usage.clone());
                replace_usage(&mut view.usage, previous, usage);
                step.next_callout = Some((
                    step.status.label().into(),
                    "Reply to the agent here or in the Inbox.".into(),
                ));
                step.question_round = Some(QuestionRound {
                    id: id.clone(),
                    questions: questions.clone(),
                });
                step.progress.tokens_used = usage.tokens;
                step.progress.tokens = format!("{} tok", usage.tokens);
                step.progress.cost_micros = usage.spent_micros;
                step.progress.cost_is_estimate = usage.cost_is_estimate;
                step.progress.elapsed = format_duration_ms(*elapsed_ms);
            }
            view.settle_status();
        }
        RunnerEvent::AnswersSaved { step_index, .. } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.question_round = None;
                if step.status == RunStepStatus::WaitingForAnswers {
                    step.status = RunStepStatus::Queued;
                    step.next_callout = None;
                }
            }
            view.settle_status();
        }
        RunnerEvent::ApprovalRequested {
            step_index,
            gate_id,
            prompt,
            choices,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::NeedsApproval;
                step.next_callout = Some(("Review required".to_owned(), prompt.clone()));
                step.gate_id = Some(gate_id.clone());
                step.gate_choices.clone_from(choices);
            }
            // The run needs approval once no other step runs (BRUK-175).
            view.settle_status();
        }
        RunnerEvent::RunHeld { report } => {
            if let Some(step) = view.steps.get_mut(report.before.index) {
                view.active_step_index = report.before.index;
                // A step the run is held before that had started never reached its agent (its
                // module was turned off as its session was about to open): it is queued again,
                // and going on starts it.
                if step.status == RunStepStatus::Running {
                    step.status = RunStepStatus::Queued;
                    step.duration = None;
                }
            }
            view.attempt_summary = None;
        }
        // The step a run failed at that can run again is the one Retry Step runs (BRUK-250).
        RunnerEvent::RunFailedAtStep { report } => {
            if report.step.index < view.steps.len() {
                view.active_step_index = report.step.index;
            }
        }
        RunnerEvent::RunResumed {
            step_index,
            branch_name,
            retried,
            ..
        } => {
            view.facts.run_error = None;
            view.facts.ended_ms = None;
            let (event, went_on) = if *retried {
                (RunStatusEvent::Retried, "Retrying a step")
            } else {
                (RunStatusEvent::Resumed, "Resumed")
            };
            let _ = view.change_status(event);
            if *step_index < view.steps.len() {
                view.active_step_index = *step_index;
            }
            view.subtitle = if branch_name.is_empty() {
                went_on.to_owned()
            } else {
                format!("{went_on} on {branch_name}")
            };
        }
        RunnerEvent::RunFinished {
            status,
            total_duration_ms,
            total_tokens,
            total_cost_micros,
            cost_is_estimate,
            estimated_cost_micros,
            cost_unreported,
            summary,
            error,
            failed_step_index,
            ..
        } => {
            if status.is_terminal() {
                view.facts.queued_reviews.clear();
            }
            if matches!(
                status,
                factory_workflows::RunExecutionState::Stopped
                    | factory_workflows::RunExecutionState::Interrupted
                    | factory_workflows::RunExecutionState::Failed
                    | factory_workflows::RunExecutionState::Succeeded
            ) {
                let reason = if *status == factory_workflows::RunExecutionState::Stopped {
                    RunStepStatus::Stopped
                } else {
                    RunStepStatus::Failed
                };
                view.settle_entries(reason);
            }
            match RunStatusEvent::ended_as(*status) {
                // A run that ends stopped stops in its view as Stop Run stops it there, its step
                // at the time included, whatever stopped it: Bruk quitting, Stop Run on a held
                // run, or the run itself, the run view's own Stop Run too, though the step it
                // stopped may have finished, or another started, since. Its view then reads the
                // same rebuilt from its history (BRUK-165).
                Some(RunStatusEvent::Stopped) => {
                    if view.change_status(RunStatusEvent::Stopped).is_ok() {
                        view.stop_current_step();
                    }
                }
                Some(end) => {
                    let _ = view.change_status(end);
                }
                None => log::warn!(
                    target: "bruk::workflow",
                    "workflow.run.status_refused run_number={} state={:?} ended_as={status:?}",
                    view.run_number,
                    view.execution_state
                ),
            }
            if *status != factory_workflows::RunExecutionState::Paused {
                end_machine_wait(view);
            }
            view.total_elapsed = format_duration_ms(*total_duration_ms);
            view.usage = RunUsage {
                tokens: *total_tokens,
                spent_micros: *total_cost_micros,
                cost_is_estimate: *cost_is_estimate,
                estimated_micros: *estimated_cost_micros,
                cost_unreported: *cost_unreported,
            };
            view.subtitle = summary.clone();
            if *status == factory_workflows::RunExecutionState::Failed {
                if let (Some(index), Some(error)) = (failed_step_index, error)
                    && let Some(step) = view.steps.get_mut(*index)
                {
                    step.record_failure(&view.workflow_name, error);
                    if let Some(last) = step.transcript.last_mut()
                        && last.id().is_none()
                    {
                        *last.metadata() = view.facts.failure.take();
                    }
                    view.active_step_index = *index;
                } else {
                    view.restore_legacy_step_failure();
                    view.facts.run_error = error.clone();
                }
            }
        }
    }
}

fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let mins = secs / 60;
    let rem = secs % 60;
    format!("{mins}:{rem:02}")
}

#[cfg(test)]
mod tests;
