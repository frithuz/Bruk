//! Module steps: a step of a type a module contributes (`step.type`), run through the module host.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use factory_module_api::steps::{StepLogEntry, StepLogLevel};
use factory_modules::{SessionEnvironment, StepRunRequest};
use factory_secrets::SecretRedactor;
use factory_workflows::{
    definitions::ModuleStepDef,
    output::Stream,
    workflow_run::{
        RunStepStatus, StepAgentInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
    },
    workflows_overview::module_step_actor,
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, current_git_info,
    emit_live_diffs, report_command_path_problem, report_secret_problem, step_outputs,
    truncate_for_prompt,
};
use crate::{RunnerError, RunnerEvent};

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
        text: super::operation::preview(&redactor.redact(&entry.message), 1024),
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
        ..
    } = *input;
    let started = Instant::now();
    let uses = step.uses.trim().to_owned();
    let with = step.with.clone();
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

    let operation = super::operation::Operation::start(env, input, &uses);
    let could_not_start = |message: String| {
        operation.failed(env, &message, false);
        fail(env, message)
    };
    let host = match env.request.agent_modules.wait_for_step_type(
        &uses,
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
    ) {
        Ok(host) => host,
        Err(factory_modules::NoHost::Stopped) => {
            operation.result(env, "stopped", None, vec![]);
            return Err(RunnerError::Stopped);
        }
        Err(factory_modules::NoHost::Unavailable(reason)) => return Err(could_not_start(reason)),
        Err(factory_modules::NoHost::NotProvided(why)) => {
            return Err(could_not_start(why.to_string()));
        }
    };
    let step_type = host.step_type(&uses);
    announce(env, module_step_info(&uses, step_type.as_ref()));

    let exchange = super::artifacts::Exchange::prepare(env, input)
        .inspect_err(|err| operation.failed(env, &err.to_string(), false))?;
    let environment = exchange.environment(environment);
    let lines: Arc<Mutex<Vec<TerminalLine>>> = Arc::default();
    let log = {
        let operation = &operation;
        let lines = Arc::clone(&lines);
        let redactor = env.redactor.clone();
        move |entry: StepLogEntry| {
            let mut lines = lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let level = match entry.level {
                StepLogLevel::Error => "Error",
                StepLogLevel::Warning => "Warning",
                _ => "Info",
            };
            operation.write(Stream::Log, &[level, "  ", &entry.message, "\n"]);
            if lines.len() < 120 {
                lines.push(module_step_log_line(entry, &redactor));
            }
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
        Some((_, dispatch)) => request.with_operation_id(dispatch.id),
        None => request,
    };
    let request = match &env.telemetry {
        Some(parent) => request.with_telemetry(parent.clone()),
        None => request,
    };
    if let (Some(audit), Some(info)) = (input.audit(env), &step_type) {
        use factory_workflow_runtime::audit::{Actor, Observation};
        let module = info.module_id.to_string();
        audit
            .module(&host, &module, &env.redactor)
            .record(
                Observation::new("module.dispatch", "module", "unknown")
                    .actor(Actor::new("module", &module, "registry", "observed")),
            )
            .inspect_err(|err| operation.failed(env, &err.to_string(), false))?;
    }
    let outcome = host.run_step(&uses, request, &log, env.control.agent_cancel());
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(err) if err.is_cancelled() || env.control.is_stopped() => {
            operation.result(env, "stopped", None, lines);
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
        Err(factory_modules::HostError::Module(factory_module_api::ModuleError::Interrupted)) => {
            operation.result(env, "interrupted", None, lines);
            return Err(RunnerError::OperationInterrupted);
        }
        Err(err) => {
            let message = env.redactor.redact(&err.to_string());
            let mut lines = lines;
            lines.truncate(119);
            lines.push(TerminalLine {
                badge: Some("ERR".to_owned()),
                badge_tone: TerminalBadgeTone::Fail,
                text: super::operation::preview(&message, 2048),
                muted_suffix: None,
            });
            operation.write(Stream::Result, &[&message]);
            operation.result(env, "error", None, lines);
            log::debug!(
                "workflow.step.module_failed run_id={} step_index={step_index} invoke_id={} uses={uses} code=module_execution",
                env.request.run_id,
                step.id,
            );
            return Err(fail(env, message));
        }
    };

    let succeeded = outcome.is_success();
    let exit_code = i32::from(!succeeded);
    let summary = env.redactor.redact(&outcome.summary);
    operation.write(Stream::Summary, &[&summary]);
    for (name, value) in &outcome.outputs {
        operation.write(Stream::Values, &[name, " = ", value, "\n"]);
    }
    if env.control.is_stopped() {
        operation.result(env, "stopped", None, lines);
    } else {
        operation.result(
            env,
            if succeeded { "done" } else { "failed" },
            Some(exit_code),
            lines,
        );
    }
    let used = env.usage.count(outcome.usage.as_ref());
    let mut outputs = step_outputs(&step.id, exit_code, &summary, "", &summary);
    for (name, value) in &outcome.outputs {
        outputs.insert(format!("{}.{name}", step.id), env.redactor.redact(value));
    }
    let versions = exchange.capture(env, input, None);
    let duration_ms = started.elapsed().as_millis() as u64;
    emit_live_diffs(env);

    let status = if env.control.is_stopped() {
        RunStepStatus::Stopped
    } else if versions.is_err() {
        RunStepStatus::Failed
    } else {
        RunStepStatus::Done
    };
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status,
        duration_ms,
        output_preview: match &versions {
            Ok(_) => truncate_for_prompt(&summary, 240),
            Err(error) => error.to_string(),
        },
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    log::debug!(
        "workflow.step.module_finished run_id={} step_index={step_index} invoke_id={} uses={uses} status={status:?} outputs={} duration_ms={duration_ms} tokens={} cost_micros={} estimate={} cost_unreported={}",
        env.request.run_id,
        step.id,
        outcome.outputs.len(),
        used.tokens,
        used.cost_micros,
        used.cost_is_estimate,
        used.cost_unreported,
    );
    if env.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    outputs.extend(versions?);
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
