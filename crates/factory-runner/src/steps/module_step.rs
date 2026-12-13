//! Module steps: a step of a type a module contributes (`step.type`), run through the module host.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use factory_module_api::{
    settings::SettingsMap,
    steps::{StepLogEntry, StepLogLevel},
};
use factory_modules::{SessionEnvironment, StepRunRequest};
use factory_secrets::SecretRedactor;
use factory_workflows::{
    definitions::ModuleStepDef,
    step_context::TemplateContext,
    workflow_run::{
        RunStepStatus, StepAgentInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone,
    },
    workflows_overview::module_step_actor,
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, current_git_info,
    emit_live_diffs, report_command_path_problem, report_secret_problem, step_outputs,
    truncate_for_prompt,
};
use crate::{RunnerError, RunnerEvent};

/// A module step's `with:` with every text in it rendered, however deep. The module gets it as
/// data, never as code, so it may take untrusted text such as the issue's title.
fn render_module_step_inputs(
    with: &BTreeMap<String, serde_json::Value>,
    ctx: &TemplateContext,
) -> SettingsMap {
    fn render(value: &serde_json::Value, ctx: &TemplateContext) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => serde_json::Value::String(ctx.render(text)),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(|item| render(item, ctx)).collect())
            }
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.iter()
                    .map(|(key, item)| (key.clone(), render(item, ctx)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    with.iter()
        .map(|(key, value)| (key.clone(), render(value, ctx)))
        .collect()
}

/// What the step inspector shows about a module step: its type and the module it comes from,
/// once the host has said.
fn module_step_info(
    uses: &str,
    step_type: Option<&factory_modules::StepTypeInfo>,
) -> StepAgentInfo {
    StepAgentInfo {
        agent_name: step_type.map_or_else(|| uses.to_owned(), |info| info.descriptor.title.clone()),
        agent_scope: step_type.map(|info| format!("Module · {}", info.module_name)),
        provider: step_type.map_or_else(
            || "Module".to_owned(),
            |info| format!("{} module", info.module_name),
        ),
        model: "—".to_owned(),
        sandbox: "—".to_owned(),
        config: uses.to_owned(),
        approvals: "Auto".to_owned(),
    }
}

/// The step's log as lines of its transcript entry.
fn module_step_log_line(entry: StepLogEntry, redactor: &SecretRedactor) -> TerminalLine {
    let (badge, badge_tone) = match entry.level {
        StepLogLevel::Error => (Some("ERR".to_owned()), TerminalBadgeTone::Fail),
        StepLogLevel::Warning => (Some("WARN".to_owned()), TerminalBadgeTone::Runs),
        _ => (None, TerminalBadgeTone::Info),
    };
    TerminalLine {
        badge,
        badge_tone,
        text: redactor.redact(&entry.message),
        muted_suffix: None,
    }
}

/// Runs a step of a type a module contributes (`step.type`) through the module host, which
/// prepares and checks its inputs and removes the run's secrets from what it reports; its
/// summary and outputs become `steps.<id>.*` for the steps after it, and the usage it reports
/// counts toward the run's tokens and cost.
impl Step for ModuleStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        run_module_step(env, self, input).into()
    }
}

fn run_module_step(
    env: &mut StepEnv<'_>,
    step: &ModuleStepDef,
    input: &StepInput<'_>,
) -> Result<StepOutput, RunnerError> {
    let StepInput {
        index: step_index,
        path: ref node_path,
        attempt,
        max_attempts,
        template: ctx,
        ..
    } = *input;
    let started = Instant::now();
    let uses = step.uses.trim().to_owned();
    let with = render_module_step_inputs(&step.with, ctx);
    let announce = |env: &StepEnv<'_>, info: StepAgentInfo| {
        let _ = env.tx.send(RunnerEvent::StepStarted {
            step_index,
            node_path: node_path.clone(),
            step_id: step.id.clone(),
            title: step.name.clone(),
            actor_badge: module_step_actor(&uses),
            attempt,
            max_attempts,
            agent_info: Box::new(info),
            git_info: Box::new(current_git_info(env)),
        });
    };
    announce(env, module_step_info(&uses, None));
    report_command_path_problem(env, step_index, node_path);
    let fail = |env: &StepEnv<'_>, message: String| {
        let message = env.redactor.redact(&message);
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index,
            node_path: node_path.clone(),
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&message, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        RunnerError::ModuleStep(format!("step '{}' failed: {message}", step.name))
    };

    // The step's environment is what a shell step gets: plain project variables and "Agent and
    // steps" secrets, never Bruk's own credentials, and the run's PATH (BRUK-225). The module
    // reaches it through a token.
    let mut environment = match env.request.secret_resolver.as_ref() {
        Some(resolver) => {
            let resolved = resolver.resolve_for_execution(
                env.request.project_id,
                &mut env.secrets_cache,
                env.control.cancellation_token(),
            );
            if !resolved.failures.is_empty() {
                let mut msgs = Vec::new();
                for failure in resolved.failures.values() {
                    let problem = failure.to_problem(Some(env.request.project_id));
                    msgs.push(problem.title());
                    report_secret_problem(env, step_index, node_path, &step.name, problem);
                }
                return Err(fail(
                    env,
                    format!("its secrets couldn't be read: {}", msgs.join("; ")),
                ));
            }
            env.redact_resolved(&resolved);
            SessionEnvironment::from_resolved(&resolved)
        }
        None => env
            .request
            .project_env
            .iter()
            .fold(SessionEnvironment::new(), |vars, (name, value)| {
                vars.with_plain_var(name, value)
            }),
    };
    if let Some(sock) = env.request.ssh_auth_sock.as_deref() {
        environment = environment.with_ssh_auth_sock(sock);
    }
    if let Some(path) = env.command_path.login_shell.as_deref() {
        environment = environment.with_path(path);
    }

    let host = match env.request.agent_modules.wait_for_step_type(
        &uses,
        || {
            let _ = env.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                node_path: node_path.clone(),
                entry: StepTranscriptEntry::Notice {
                    message: factory_modules::STARTING_AGENTS.to_owned(),
                },
            });
        },
        &|| env.control.is_stopped(),
    ) {
        Ok(host) => host,
        Err(factory_modules::NoHost::Stopped) => return Err(RunnerError::Stopped),
        Err(factory_modules::NoHost::Unavailable(reason)) => return Err(fail(env, reason)),
        Err(factory_modules::NoHost::NotProvided(why)) => {
            return Err(fail(env, why.to_string()));
        }
    };
    let step_type = host.step_type(&uses);
    announce(env, module_step_info(&uses, step_type.as_ref()));

    let lines: Arc<Mutex<Vec<TerminalLine>>> = Arc::default();
    let log = {
        let lines = Arc::clone(&lines);
        let redactor = env.redactor.clone();
        move |entry: StepLogEntry| {
            let line = module_step_log_line(entry, &redactor);
            lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line);
        }
    };
    let request = StepRunRequest::new(step.id.clone(), env.working_dir.clone())
        .with_run_id(env.request.run_id.clone())
        .with_step_name(step.name.clone())
        .with_inputs(with)
        .with_project(
            Some(env.request.project_id),
            env.request.project_name.clone(),
        )
        .with_issue_number(env.request.work_key.as_ref().map(|key| key.number))
        .with_attempt(attempt)
        .with_environment(environment)
        .with_redactor(Arc::new(env.redactor.clone()));
    let request = match input.machine {
        Some((_, id)) => request.with_operation_id(*id),
        None => request,
    };
    let outcome = host.run_step(&uses, request, &log, env.control.agent_cancel());
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let transcript =
        |env: &StepEnv<'_>, status_text: &str, ok: bool, mut lines: Vec<TerminalLine>| {
            lines.truncate(120);
            let _ = env.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                node_path: node_path.clone(),
                entry: StepTranscriptEntry::ToolCall {
                    verb: "Run".to_owned(),
                    target: uses.clone(),
                    status_text: status_text.to_owned(),
                    status_tone: if ok {
                        ToolStatusTone::Success
                    } else {
                        ToolStatusTone::Error
                    },
                    output_lines: lines,
                    expanded: !ok,
                },
            });
        };

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(err) if err.is_cancelled() || env.control.is_stopped() => {
            transcript(env, "stopped", false, lines);
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Stopped,
                duration_ms,
                output_preview: String::new(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            return Err(RunnerError::Stopped);
        }
        Err(err) => {
            let message = env.redactor.redact(&err.to_string());
            let mut lines = lines;
            lines.push(TerminalLine {
                badge: Some("ERR".to_owned()),
                badge_tone: TerminalBadgeTone::Fail,
                text: message.clone(),
                muted_suffix: None,
            });
            transcript(env, "error", false, lines);
            log::warn!(
                "workflow.step.module_failed run_id={} step_index={step_index} step={:?} uses={uses} err={message}",
                env.request.run_id,
                step.name,
            );
            return Err(fail(env, message));
        }
    };

    let succeeded = outcome.is_success();
    let exit_code = i32::from(!succeeded);
    let summary = env.redactor.redact(&outcome.summary);
    transcript(
        env,
        if succeeded { "done" } else { "failed" },
        succeeded,
        lines,
    );
    let used = env.usage.count(outcome.usage.as_ref());
    let mut outputs = step_outputs(&step.id, exit_code, &summary, "", &summary);
    for (name, value) in &outcome.outputs {
        outputs.insert(format!("{}.{name}", step.id), env.redactor.redact(value));
    }
    emit_live_diffs(env);

    let status = if env.control.is_stopped() {
        RunStepStatus::Stopped
    } else if succeeded || input.machine.is_some() {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status,
        duration_ms,
        output_preview: truncate_for_prompt(&summary, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    log::info!(
        "workflow.step.module_finished run_id={} step_index={step_index} step={:?} uses={uses} status={status:?} outputs={} duration_ms={duration_ms} tokens={} cost_micros={} estimate={} cost_unreported={}",
        env.request.run_id,
        step.name,
        outcome.outputs.len(),
        used.tokens,
        used.cost_micros,
        used.cost_is_estimate,
        used.cost_unreported,
    );
    if env.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    // Inside a loop, a failed step is for the loop's exit conditions to judge.
    if !succeeded && attempt.is_none() && input.machine.is_none() {
        return Err(RunnerError::ModuleStep(format!(
            "step '{}' failed: {summary}",
            step.name
        )));
    }
    Ok(StepOutput {
        capture: StepOutputCapture {
            exit_code,
            stdout: summary.clone(),
            stderr: String::new(),
            output: summary,
        },
        outputs,
    })
}
