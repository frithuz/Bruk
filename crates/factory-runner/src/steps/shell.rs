//! Shell steps: one command, run with `/bin/sh` in the run's working directory, in a session of
//! its own and without a sandbox, with Bruk's environment, the run's `PATH` (the login shell's
//! when the project inherits it, BRUK-225), and the project's plain variables and "Agent and
//! steps" secrets over them.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use factory_types::{ChildCommand, ChildError, SSH_AUTH_SOCK_ENV};
use factory_workflow_runtime::audit::{Observation, sha256};
use factory_workflows::{
    definitions::ShellCommandStepDef,
    workflow_run::{RunStepStatus, StepAgentInfo, StepTranscriptEntry},
    workflows_overview::shell_step_actor,
};

use super::{
    PathSource, Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult,
    current_git_info, emit_live_diffs, report_command_path_problem, report_secret_problem,
    run_entry, step_outputs, truncate_for_prompt,
};
use crate::{RunnerError, RunnerEvent};

impl Step for ShellCommandStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        run_shell_step(env, self, input).into()
    }
}

pub(super) fn base_command(
    request: &crate::WorkflowRunRequest,
    dir: &std::path::Path,
    path: &factory_types::ResolvedCommandPath,
    shell_env_remove: &BTreeSet<String>,
) -> ChildCommand {
    // Its own session and process group, so Stop and quitting end what the command started too,
    // and a command that would prompt on the terminal Bruk was started from fails instead.
    let mut command = ChildCommand::new("/bin/sh")
        .arg("-c")
        .current_dir(dir)
        .new_session();
    for key in shell_env_remove {
        command = command.env_remove(key);
    }
    // Project variables and the step's `env:` take precedence over both defaults.
    if let Some(sock) = &request.ssh_auth_sock
        && !shell_env_remove.contains(SSH_AUTH_SOCK_ENV)
    {
        command = command.env(SSH_AUTH_SOCK_ENV, sock);
    }
    if let Some(path) = &path.login_shell
        && !shell_env_remove.contains("PATH")
    {
        command = command.env("PATH", path);
    }
    command
}

fn run_shell_step(
    env: &mut StepEnv<'_>,
    step: &ShellCommandStepDef,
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
    let rendered_cmd = step.command.clone();
    // Untrusted text reaches the command only as data, through variables it reads.
    let step_env: BTreeMap<&str, String> = step
        .env
        .iter()
        .map(|(name, value)| (name.as_str(), value.clone()))
        .collect();
    let path_source = PathSource::of(
        step_env.contains_key("PATH"),
        env.request.project_env.contains_key("PATH"),
        env,
    );

    let announce = |env: &StepEnv<'_>| {
        let _ = env.tx.send(RunnerEvent::StepStarted {
            step_index,
            node_path: node_path.clone(),
            step_id: step.id.clone(),
            title: step.name.clone(),
            actor_badge: shell_step_actor(&env.redactor.redact(&rendered_cmd)),
            attempt,
            max_attempts,
            agent_info: Box::new(StepAgentInfo {
                agent_name: "Shell".to_owned(),
                agent_scope: None,
                provider: "Local shell".to_owned(),
                model: "sh".to_owned(),
                // The command runs as Bruk does, whatever the project's sandbox mode.
                sandbox: "None".to_owned(),
                config: format!("Bruk's environment · {}", path_source.card_label()),
                approvals: "Auto".to_owned(),
            }),
            git_info: Box::new(current_git_info(env)),
        });
        if !step_env.contains_key("PATH") {
            report_command_path_problem(env, step_index, node_path);
        }
    };
    // Strip inherited credentials before applying project variables and AgentAndSteps secrets.
    // In particular, a project can supply its own GH_TOKEN, even though Bruk's is private.
    let (shell_env, shell_env_remove) = if let Some(resolver) = env.request.secret_resolver.as_ref()
    {
        let resolved = resolver.resolve_for_execution(
            env.request.project_id,
            &mut env.secrets_cache,
            env.control.cancellation_token(),
        );
        env.redact_resolved(&resolved);
        if !resolved.failures.is_empty() {
            announce(env);
            let mut msgs = Vec::new();
            for failure in resolved.failures.values() {
                let problem = failure.to_problem(Some(env.request.project_id));
                msgs.push(problem.title());
                report_secret_problem(env, step_index, node_path, &step.name, problem);
            }
            let summary = msgs.join("; ");
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Failed,
                duration_ms: started.elapsed().as_millis() as u64,
                output_preview: truncate_for_prompt(&summary, 240),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            return Err(RunnerError::Secret(format!(
                "shell step '{}' cannot run due to secret failure: {summary}",
                step.name
            )));
        }
        (
            resolved.agent_and_steps_env(),
            resolved.strip_from_child_env.clone(),
        )
    } else {
        (
            env.request.project_env.clone(),
            BTreeSet::from(["GH_TOKEN".to_owned()]),
        )
    };

    announce(env);
    #[allow(unused_mut)]
    let mut command = base_command(
        env.request,
        &env.working_dir,
        env.command_path,
        &shell_env_remove,
    );
    #[cfg(unix)]
    if let Some((work, _)) = input.machine {
        command = command.inherit_lease(
            crate::recovery::shell_lease(env.request, work).map_err(RunnerError::Process)?,
        );
    }
    // A project checkout can itself be a linked worktree. Only the runner knows whether
    // this is the run's own checkout. Neither project nor step variables can assert that.
    let run_branch = if env.is_isolated_worktree
        && env.working_dir == env.request.runtime_root().join(crate::RUN_WORKTREE_DIR)
        && !env.working_dir.is_symlink()
        && env.working_dir.join(".git").is_file()
    {
        env.branch_name
    } else {
        ""
    };
    let command = command
        .envs(&shell_env)
        .envs(&step_env)
        .env("BRUK_RUN_BRANCH", run_branch);
    #[cfg(test)]
    let command = match env.control.test_hooks.shell_drain_timeout {
        Some(drain_timeout) => command.drain_timeout(drain_timeout),
        None => command,
    };
    let audit = input.audit(env);
    let mut area = step
        .artifacts
        .as_ref()
        .filter(|spec| !spec.outputs.is_empty())
        .map(super::artifacts::OutputArea::new)
        .transpose()?;
    let mut command = command;
    if let Some(inputs) = input
        .machine
        .and_then(|(_, dispatch)| dispatch.files.inputs.as_ref())
    {
        command = super::artifacts::expose(env, command, "BRUK_INPUT_DIR", inputs);
    }
    if audit.is_some() || area.is_some() {
        let dispatch =
            super::revision::capture(env, Observation::new("shell.dispatch", "shell", "unknown"));
        if let Some(area) = &mut area {
            command = area.prepare(env, command, &dispatch);
        }
        if let Some(audit) = &audit {
            audit.record(dispatch)?;
        }
    }
    let operation = super::operation::Operation::start(env, input, &rendered_cmd);
    let result = match (&audit, super::publication::script(&rendered_cmd)) {
        (Some(audit), Some(script)) if !run_branch.is_empty() => super::publication::publish(
            env, &command, script, audit, &operation,
        )
        .inspect_err(|error| operation.failed(env, &error.to_string(), env.control.is_stopped()))?,
        _ => operation
            .observe(command)
            .arg(&rendered_cmd)
            .run_with_cancel(env.control.agent_cancel()),
    };
    let output = match result {
        Ok(output) => output,
        Err(ChildError::Cancelled) => {
            operation.result(env, "stopped", None, vec![]);
            return Err(RunnerError::Stopped);
        }
        Err(err) => {
            let stopped = matches!(err, ChildError::TimedOut { .. }) || env.control.is_stopped();
            let reason = env
                .redactor
                .redact(&format!("failed to run shell command: {err}"));
            operation.failed(env, &reason, stopped);
            return Err(RunnerError::Process(reason));
        }
    };
    if output.output_incomplete {
        log::warn!(target: "bruk::workflow",
            "workflow.step.shell_output_incomplete run_id={} step_index={} invoke_id={} reason=pipe_drain_incomplete",
            env.request.run_id,
            step_index,
            step.id,
        );
    }
    let mut duration_ms = started.elapsed().as_millis() as u64;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = env
        .redactor
        .redact(&String::from_utf8_lossy(&output.stdout));
    let stderr = env
        .redactor
        .redact(&String::from_utf8_lossy(&output.stderr));
    let successful = output.success();
    drop(output.stdout);
    drop(output.stderr);
    let observed_code = output.status.code().filter(|_| !env.control.is_stopped());
    operation.finish(
        env,
        run_entry(operation.target.clone(), observed_code, &stdout, &stderr),
        observed_code,
        observed_code.is_some() && !output.output_incomplete,
    );
    // 127 is the shell's "command not found": say which PATH it looked on.
    if exit_code == COMMAND_NOT_FOUND {
        let source = PathSource::of(
            step_env.contains_key("PATH"),
            shell_env.contains_key("PATH"),
            env,
        );
        let path = step_env
            .get("PATH")
            .or_else(|| shell_env.get("PATH"))
            .cloned()
            .unwrap_or_else(|| env.command_path.path());
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            node_path: node_path.clone(),
            entry: StepTranscriptEntry::Notice {
                record: None,
                message: env.redactor.redact(&not_found_notice(source, &path)),
            },
        });
    }

    // Preserve the execution contract of lines().join("\\n") without
    // allocating one string per line in either the preview or result.
    let normalize = |mut text: String| {
        if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
        if text.contains("\r\n") {
            text.replace("\r\n", "\n")
        } else {
            text
        }
    };
    let stdout_str = normalize(stdout);
    let stderr_str = normalize(stderr);
    let combined = if stderr_str.is_empty() {
        stdout_str.clone()
    } else if stdout_str.is_empty() {
        stderr_str.clone()
    } else {
        format!("{stdout_str}\n{stderr_str}")
    };
    if let Some(audit) = &audit {
        let mut fact = Observation::new(
            "shell.result",
            "shell",
            if successful { "confirmed" } else { "failed" },
        );
        if let Some(code) = observed_code {
            fact = fact.field("exit_code", code.to_string());
        }
        if !combined.is_empty() && !output.output_incomplete {
            fact = fact.field("report_sha256", sha256(&combined));
        }
        audit.record(super::revision::capture(env, fact))?;
    }
    let mut outputs = step_outputs(&step.id, exit_code, &stdout_str, &stderr_str, &combined);
    let artifact = area
        .map(|area| {
            let result = area.capture(env, input, None);
            duration_ms = started.elapsed().as_millis() as u64;
            result
        })
        .transpose();
    emit_live_diffs(env);

    let step_status = if env.control.is_stopped() {
        RunStepStatus::Stopped
    } else if artifact.is_err() {
        RunStepStatus::Failed
    } else {
        RunStepStatus::Done
    };
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status: step_status,
        duration_ms,
        output_preview: match &artifact {
            Err(error) => error.to_string(),
            _ => truncate_for_prompt(&combined, 240),
        },
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&output.status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    log::info!(target: "bruk::workflow",
        "workflow.step.shell_finished run_id={} step_index={} invoke_id={} status={step_status:?} exit_code={exit_code} signal={signal:?} duration_ms={duration_ms}",
        env.request.run_id,
        step_index,
        step.id,
    );

    if env.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    if let Some(versions) = artifact? {
        outputs.extend(versions);
    }
    Ok(StepOutput {
        capture: StepOutputCapture {
            exit_code,
            stdout: stdout_str,
            stderr: stderr_str,
            output: combined,
        },
        outputs,
    })
}

/// The exit code `/bin/sh` gives when it can't find a command.
const COMMAND_NOT_FOUND: i32 = 127;

/// What a step whose command wasn't found says of the `PATH` it ran with.
fn not_found_notice(source: PathSource, path: &str) -> String {
    format!(
        "Exit 127 means the shell couldn't find a command. {}: {path}",
        source.looked_on("it")
    )
}
