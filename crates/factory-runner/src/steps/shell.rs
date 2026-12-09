//! Shell steps: one command, run with `/bin/sh` in the run's working directory, in a session of
//! its own and without a sandbox, with Bruk's environment, the run's `PATH` (the login shell's
//! when the project inherits it, BRUK-225), and the project's plain variables and "Agent and
//! steps" secrets over them.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use factory_types::{ChildCommand, ChildError};
use factory_workflows::{
    definitions::ShellCommandStepDef,
    workflow_run::{
        RunStepStatus, StepAgentInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone,
    },
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, current_git_info,
    emit_live_diffs, report_command_path_problem, report_secret_problem, step_outputs,
    truncate_for_prompt,
};
use crate::{RunnerError, RunnerEvent};

impl Step for ShellCommandStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        run_shell_step(env, self, input).into()
    }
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
        template: ctx,
    } = *input;
    let started = Instant::now();
    let rendered_cmd = ctx.render(&step.command);
    // Untrusted text reaches the command only as data, through variables it reads.
    let step_env: BTreeMap<&str, String> = step
        .env
        .iter()
        .map(|(name, value)| (name.as_str(), ctx.render(value)))
        .collect();
    let path_source = PathSource::of(
        step_env.contains_key("PATH"),
        env.request.project_env.contains_key("PATH"),
        env,
    );

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: format!("Shell · {}", truncate_for_prompt(&rendered_cmd, 42)),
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

    // Shell steps receive plain project vars + `AgentAndSteps` secrets ONLY, and explicitly strip
    // excluded, unshared, undelivered, `Internal`, `GH_TOKEN`, and `OP_*` vars (§7).
    let (shell_env, shell_env_remove) = if let Some(resolver) = env.request.secret_resolver.as_ref()
    {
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
        env.redact_resolved(&resolved);
        (
            resolved.agent_and_steps_env(),
            resolved.strip_from_child_env.clone(),
        )
    } else {
        (env.request.project_env.clone(), BTreeSet::new())
    };

    // Its own session and process group, so Stop and quitting end what the command started too,
    // and a command that would prompt on the terminal Bruk was started from fails instead.
    let mut command = ChildCommand::new("/bin/sh")
        .arg("-c")
        .arg(&rendered_cmd)
        .current_dir(&env.working_dir)
        .new_session();
    for key in &shell_env_remove {
        command = command.env_remove(key);
    }
    // The login shell's PATH, under the project's variables and the step's `env:`, which win.
    if let Some(path) = &env.command_path.login_shell
        && !shell_env_remove.contains("PATH")
    {
        command = command.env("PATH", path);
    }
    let command = command.envs(&shell_env).envs(&step_env);
    #[cfg(test)]
    let command = match env.request.test_hooks.shell_drain_timeout {
        Some(drain_timeout) => command.drain_timeout(drain_timeout),
        None => command,
    };
    let output = match command.run_with_cancel(env.control.agent_cancel()) {
        Ok(output) => output,
        Err(ChildError::Cancelled) => return Err(RunnerError::Stopped),
        Err(err) => {
            return Err(RunnerError::Process(format!(
                "failed to run shell command: {err}"
            )));
        }
    };
    if output.output_incomplete {
        log::warn!(
            "workflow.step.shell_output_incomplete run_id={} step_index={} step={:?} reason=pipes_held_open_after_exit",
            env.request.run_id,
            step_index,
            step.name,
        );
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    let stdout_lines = output_lines(&output.stdout);
    let stderr_lines = output_lines(&output.stderr);

    let exit_code = output.status.code().unwrap_or(-1);
    let redacted_stdout_lines: Vec<String> = stdout_lines
        .iter()
        .map(|l| env.redactor.redact(l))
        .collect();
    let redacted_stderr_lines: Vec<String> = stderr_lines
        .iter()
        .map(|l| env.redactor.redact(l))
        .collect();
    let stdout_str = redacted_stdout_lines.join("\n");
    let stderr_str = redacted_stderr_lines.join("\n");

    let mut terminal_lines: Vec<TerminalLine> = redacted_stdout_lines
        .iter()
        .take(80)
        .map(|line| TerminalLine {
            badge: None,
            badge_tone: TerminalBadgeTone::Info,
            text: line.clone(),
            muted_suffix: None,
        })
        .collect();
    for err_line in redacted_stderr_lines.iter().take(40) {
        terminal_lines.push(TerminalLine {
            badge: Some("ERR".to_owned()),
            badge_tone: TerminalBadgeTone::Fail,
            text: err_line.clone(),
            muted_suffix: None,
        });
    }

    let _ = env.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        node_path: node_path.clone(),
        entry: StepTranscriptEntry::ToolCall {
            verb: "Run".to_owned(),
            target: env.redactor.redact(&rendered_cmd),
            status_text: if exit_code == 0 {
                "exit 0".to_owned()
            } else {
                format!("exit {exit_code}")
            },
            status_tone: if exit_code == 0 {
                ToolStatusTone::Success
            } else {
                ToolStatusTone::Error
            },
            output_lines: terminal_lines,
            expanded: exit_code != 0,
        },
    });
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
                message: env.redactor.redact(&not_found_notice(source, &path)),
            },
        });
    }

    let combined = if stderr_str.is_empty() {
        stdout_str.clone()
    } else if stdout_str.is_empty() {
        stderr_str.clone()
    } else {
        format!("{stdout_str}\n{stderr_str}")
    };
    let outputs = step_outputs(&step.id, exit_code, &stdout_str, &stderr_str, &combined);
    emit_live_diffs(env);

    let step_status = if env.control.is_stopped() {
        RunStepStatus::Stopped
    } else if exit_code == 0 {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };

    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status: step_status,
        duration_ms,
        output_preview: truncate_for_prompt(&combined, 240),
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    log::info!(
        "workflow.step.shell_finished run_id={} step_index={} step={:?} status={step_status:?} exit_code={exit_code} duration_ms={duration_ms}",
        env.request.run_id,
        step_index,
        step.name,
    );

    if env.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    // Inside a loop (`attempt.is_some()`), non-zero exit codes are evaluated by loop exit conditions!
    if exit_code != 0 && attempt.is_none() {
        return Err(RunnerError::Process(format!(
            "shell step '{}' exited with status {exit_code}",
            step.name
        )));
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

/// Where a shell step's `PATH` comes from: the first of these that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathSource {
    /// The step's `env:`.
    Step,
    /// The project's variables.
    Project,
    /// The login shell's, which the run read when it started.
    LoginShell,
    /// Bruk's own, because the project doesn't inherit the login shell's.
    Bruk,
    /// Bruk's own, because the login shell's couldn't be read.
    BrukUnread,
}

impl PathSource {
    fn of(in_step: bool, in_project: bool, env: &StepEnv<'_>) -> Self {
        if in_step {
            Self::Step
        } else if in_project {
            Self::Project
        } else if env.command_path.login_shell.is_some() {
            Self::LoginShell
        } else if env.command_path.wants_login_shell() {
            Self::BrukUnread
        } else {
            Self::Bruk
        }
    }

    /// What the step inspector's Config row says of it.
    fn card_label(self) -> &'static str {
        match self {
            Self::Step => "step's PATH",
            Self::Project => "project's PATH",
            Self::LoginShell => "login shell PATH",
            Self::Bruk | Self::BrukUnread => "Bruk's PATH",
        }
    }
}

/// What a step whose command wasn't found says of the `PATH` it ran with.
fn not_found_notice(source: PathSource, path: &str) -> String {
    let looked = match source {
        PathSource::Step => "It looked on the PATH the step's env: sets",
        PathSource::Project => "It looked on the project's PATH variable",
        PathSource::LoginShell => "It looked on your login shell's PATH",
        PathSource::Bruk => {
            "Inherit host PATH and toolchain shims is off in Project Settings › Environment, so it looked on Bruk's own PATH"
        }
        PathSource::BrukUnread => {
            "It looked on Bruk's own PATH, since your login shell's couldn't be read"
        }
    };
    format!("Exit 127 means the shell couldn't find a command. {looked}: {path}")
}

/// A finished child's output as lines, with bytes that aren't UTF-8 replaced rather than ending
/// the output there.
fn output_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}
