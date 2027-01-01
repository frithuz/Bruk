//! Issue steps: a comment on the run's issue, and its labels and status, through the project's
//! issue source.

use std::{sync::Arc, time::Instant};

use factory_module_api::issues::{WorkTarget, issue_reference};
use factory_workflows::{
    definitions::{CommentOnIssueStepDef, SetIssueStatusStepDef},
    node_path::NodePath,
    workflow_run::{RunStepStatus, StepAgentInfo, StepTranscriptEntry},
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, current_git_info,
    step_outputs, truncate_for_prompt,
};
use crate::{RunIssueSource, RunnerError, RunnerEvent};

impl Step for CommentOnIssueStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        comment_on_issue(env, self, input).into()
    }
}

impl Step for SetIssueStatusStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        set_issue_status(env, self, input).into()
    }
}

/// Only an ad hoc run can skip an issue step. A missing connection must never
/// redirect a saved run to another tracker with the same issue number.
fn issue_target(
    request: &crate::WorkflowRunRequest,
    step_index: usize,
) -> Result<Option<(&RunIssueSource, WorkTarget)>, RunnerError> {
    let Some(key) = &request.work_key else {
        log::info!(target: "bruk::workflow",
            "workflow.step.issue_skipped run_id={} step_index={step_index} reason=no_linked_item",
            request.run_id.escape_debug());
        return Ok(None);
    };
    let source = request
        .issue_source
        .as_ref()
        .filter(|source| source.source_id == key.source_id);
    log::info!(target: "bruk::workflow",
        "workflow.step.issue_target run_id={} step_index={step_index} project_id={} source={} kind={} number={} provider={}",
        request.run_id.escape_debug(), request.project_id, key.source_id.as_str().escape_debug(),
        key.kind.as_str(), key.number,
        source.map_or("-", |s| s.id.as_str()).escape_debug());
    let source = source.ok_or_else(|| {
        RunnerError::Process(format!(
            "The original issue source '{}' is no longer configured for this project",
            key.source_id.as_str()
        ))
    })?;
    Ok(Some((source, key.target())))
}

fn comment_on_issue(
    env: &mut StepEnv<'_>,
    step: &CommentOnIssueStepDef,
    input: &StepInput<'_>,
) -> Result<StepOutput, RunnerError> {
    let step_index = input.index;
    let node_path = &input.path;
    let started = Instant::now();
    let body = env.redactor.redact(&step.body);
    let target = issue_target(env.request, step_index);

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "Issue source".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(issue_step_info(&target, "Issue comment")),
        git_info: Box::new(current_git_info(env)),
    });

    let outcome = match target {
        Err(err) => Err(err),
        Ok(Some((source, item))) => {
            issue_source_host(env, step_index, node_path, source).and_then(|host| {
                let cancel = env.control.agent_cancel();
                match input.machine {
                    Some((_, dispatch)) => {
                        let module = dispatch.module.as_ref().ok_or_else(|| {
                            RunnerError::Process("Missing the original issue source module".into())
                        })?;
                        host.comment_for_module_operation(
                            (&source.id, module),
                            &source.project,
                            item,
                            &body,
                            dispatch.id,
                            cancel,
                        )
                    }
                    None => host.comment_on_issue(&source.id, &source.project, item, &body, cancel),
                }
                .map(|()| {
                    format!(
                        "Posted comment on {} in {}",
                        run_issue(env, item.number),
                        source.name
                    )
                })
                .map_err(|err| match err {
                    factory_modules::HostError::Module(
                        factory_module_api::ModuleError::Interrupted,
                    ) if input.machine.is_some() => RunnerError::OperationInterrupted,
                    err => RunnerError::Process(env.redactor.redact(&err.to_string())),
                })
            })
        }
        Ok(None) => Ok(format!("Comment prepared (no linked issue): {body}")),
    };

    // A lost reply leaves the dispatch pending. Only recovery can finish
    // this row or take the workflow's error transition.
    if matches!(outcome, Err(RunnerError::OperationInterrupted)) {
        return Err(RunnerError::OperationInterrupted);
    }
    let msg = finish_issue_step(env, step_index, node_path, started, outcome)?;
    Ok(StepOutput {
        outputs: step_outputs(&step.id, 0, &msg, "", &msg),
        capture: StepOutputCapture {
            output: msg,
            ..Default::default()
        },
    })
}

/// Changes the labels of the run's issue, and moves it to a status when the step names one. It
/// gives the steps after it no outputs.
fn set_issue_status(
    env: &mut StepEnv<'_>,
    step: &SetIssueStatusStepDef,
    input: &StepInput<'_>,
) -> Result<StepOutput, RunnerError> {
    let step_index = input.index;
    let node_path = &input.path;
    let started = Instant::now();
    let target = issue_target(env.request, step_index);
    let status = step
        .status
        .as_deref()
        .map(str::trim)
        .filter(|status| !status.is_empty())
        .map(str::to_owned);

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "Issue source".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(issue_step_info(
            &target,
            if status.is_some() {
                "Labels and status"
            } else {
                "Labels"
            },
        )),
        git_info: Box::new(current_git_info(env)),
    });

    let outcome = match target {
        Err(err) => Err(err),
        Ok(Some((source, item))) => {
            issue_source_host(env, step_index, node_path, source).and_then(|host| {
                let cancel = env.control.agent_cancel();
                let mut failures = Vec::new();
                if (!step.add_labels.is_empty() || !step.remove_labels.is_empty())
                    && let Err(err) = host.update_issue_labels(
                        &source.id,
                        &source.project,
                        item,
                        &step.add_labels,
                        &step.remove_labels,
                        cancel,
                    )
                {
                    failures.push(err.to_string());
                }
                if let Some(status) = &status
                    && let Err(err) =
                        host.set_issue_status(&source.id, &source.project, item, status, cancel)
                {
                    failures.push(format!("couldn't move it to '{status}': {err}"));
                }
                if failures.is_empty() {
                    let issue = run_issue(env, item.number);
                    Ok(match &status {
                        Some(status) => format!(
                            "Updated {issue} in {} and moved it to '{status}'",
                            source.name
                        ),
                        None => format!("Updated labels on {issue} in {}", source.name),
                    })
                } else {
                    Err(RunnerError::Process(
                        env.redactor.redact(&failures.join("; ")),
                    ))
                }
            })
        }
        Ok(None) => Ok("No linked issue; labels unchanged".to_owned()),
    };

    finish_issue_step(env, step_index, node_path, started, outcome)?;
    Ok(StepOutput::default())
}

/// How the run's issue, numbered `issue_no`, is named: its source's key (`MKT-12`), or else
/// `#<number>`.
fn run_issue(env: &StepEnv<'_>, issue_no: u32) -> String {
    issue_reference(issue_no, env.request.issue_key.as_deref())
}

/// The host that provides the run's issue source, telling the step's transcript while it waits
/// for the host to start.
fn issue_source_host(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    source: &RunIssueSource,
) -> Result<Arc<factory_modules::ModuleHost>, RunnerError> {
    env.request
        .agent_modules
        .wait_for_issue_source(
            &source.id,
            || {
                let _ = env.tx.send(RunnerEvent::TranscriptAppended {
                    step_index,
                    node_path: node_path.clone(),
                    entry: StepTranscriptEntry::Notice {
                        record: None,
                        message: factory_modules::STARTING_AGENTS.to_owned(),
                    },
                });
            },
            &|| env.control.is_stopped(),
        )
        .map_err(|err| match err {
            factory_modules::NoHost::Stopped => RunnerError::Stopped,
            factory_modules::NoHost::Unavailable(reason) => RunnerError::Process(reason),
            factory_modules::NoHost::NotProvided(why) => RunnerError::Process(why.to_string()),
        })
}

/// What an issue step shows about where it acts.
fn issue_step_info(
    target: &Result<Option<(&RunIssueSource, WorkTarget)>, RunnerError>,
    config: &str,
) -> StepAgentInfo {
    let source = match target {
        Ok(Some((source, _))) => Some(*source),
        _ => None,
    };
    StepAgentInfo {
        agent_name: source.map_or_else(|| "Issue source".to_owned(), |s| s.name.clone()),
        agent_scope: None,
        provider: source.map_or_else(|| "—".to_owned(), |s| format!("{} module", s.module_name)),
        model: "—".to_owned(),
        sandbox: "—".to_owned(),
        config: config.to_owned(),
        approvals: "Auto".to_owned(),
    }
}

fn finish_issue_step(
    env: &mut StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    started: Instant,
    outcome: Result<String, RunnerError>,
) -> Result<String, RunnerError> {
    let duration_ms = started.elapsed().as_millis() as u64;
    let (status, preview) = match &outcome {
        Ok(msg) => (RunStepStatus::Done, truncate_for_prompt(msg, 240)),
        Err(err) => (RunStepStatus::Failed, err.to_string()),
    };
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status,
        duration_ms,
        output_preview: preview,
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    outcome
}
