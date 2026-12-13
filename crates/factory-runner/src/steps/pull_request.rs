use std::borrow::Cow;

use secrecy::{ExposeSecret, SecretString};

use factory_github::github::GitHubAuth;
use factory_types::{ChildCommand, ChildError, ChildOutput, IssueSourceAuthMode};
use factory_workflows::{
    node_path::NodePath,
    workflow_run::{StepTranscriptEntry, TerminalBadgeTone, TerminalLine, ToolStatusTone},
};

use super::{StepEnv, output_lines, run_entry};
use crate::RunnerEvent;

/// Where an Open pull request step's commands show: each in its transcript as a shell step's
/// command does, redacted as its error is (BRUK-249).
struct StepCommands<'a, 'e> {
    env: &'a StepEnv<'e>,
    step_index: usize,
    node_path: &'a NodePath,
}

impl<'a, 'e> StepCommands<'a, 'e> {
    fn new(env: &'a StepEnv<'e>, step_index: usize, node_path: &'a NodePath) -> Self {
        Self {
            env,
            step_index,
            node_path,
        }
    }

    /// Runs `command`, which `shown` names, until it ends or the run is stopped, shows it in
    /// the transcript, and says how it ended.
    fn run(&self, shown: &str, command: &ChildCommand) -> Result<ChildOutput, ChildError> {
        let result = command.run_with_cancel(self.env.control.agent_cancel());
        self.append(self.entry(shown, &result));
        result
    }

    /// The `Run` entry for the command `shown` names, which ended with `result`: its exit
    /// code and what it printed, or why it couldn't run or finish.
    fn entry(&self, shown: &str, result: &Result<ChildOutput, ChildError>) -> StepTranscriptEntry {
        let redactor = &self.env.redactor;
        let target = redactor.redact(shown);
        let output = match result {
            Ok(output) => output,
            Err(err) => {
                let status_text = match err {
                    ChildError::Cancelled => "stopped",
                    ChildError::TimedOut { .. } => "timed out",
                    _ => "error",
                };
                let output_lines = match err {
                    ChildError::Cancelled => Vec::new(),
                    _ => vec![TerminalLine {
                        badge: Some("ERR".to_owned()),
                        badge_tone: TerminalBadgeTone::Fail,
                        text: redactor.redact(&err.to_string()),
                        muted_suffix: None,
                    }],
                };
                return StepTranscriptEntry::ToolCall {
                    verb: "Run".to_owned(),
                    target,
                    status_text: status_text.to_owned(),
                    status_tone: ToolStatusTone::Error,
                    output_lines,
                    expanded: true,
                };
            }
        };
        let redacted = |bytes: &[u8]| -> Vec<String> {
            output_lines(bytes)
                .iter()
                .map(|line| redactor.redact(line))
                .collect()
        };
        run_entry(
            target,
            output.status.code().unwrap_or(-1),
            &redacted(&output.stdout),
            &redacted(&output.stderr),
        )
    }

    fn append(&self, entry: StepTranscriptEntry) {
        let _ = self.env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: self.step_index,
            node_path: self.node_path.clone(),
            entry,
        });
    }

    /// Shows `message` in the transcript as a notice, redacted.
    fn notice(&self, message: &str) {
        self.append(StepTranscriptEntry::Notice {
            message: self.env.redactor.redact(message),
        });
    }

    /// Says in the transcript why the step fails, for a failure no command's output there says,
    /// as when it can't find `gh` or runs on the default branch, and gives the reason back.
    fn failing(&self, reason: String) -> String {
        self.notice(&reason);
        reason
    }
}

/// `program` and its `args` as the transcript shows them, as a shell would take them: an
/// argument with anything in it but letters, digits and `-_./:=@%+,` is single-quoted.
fn command_line(program: &str, args: &[&str]) -> String {
    let mut line = program.to_owned();
    for arg in args {
        line.push(' ');
        line.push_str(&shell_quoted(arg));
    }
    line
}

fn shell_quoted(arg: &str) -> Cow<'_, str> {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
    if plain {
        Cow::Borrowed(arg)
    } else {
        Cow::Owned(format!("'{}'", arg.replace('\'', r"'\''")))
    }
}

/// The project's GitHub sign-in for the pull request: the token Bruk was given, the `gh` CLI's
/// own, or the project's Personal Access Token, resolved now and added to the run's redactor; or
/// why the token couldn't be had.
fn resolve_github_auth(env: &mut StepEnv<'_>) -> Result<Option<GitHubAuth>, String> {
    if let Some(auth) = env.request.github_auth.as_ref() {
        if let GitHubAuth::PersonalToken(tok) = auth
            && !tok.trim().is_empty()
        {
            env.redact_internal(&SecretString::from(tok.clone()));
        }
        return Ok(Some(auth.clone()));
    }
    match env.request.github_auth_mode {
        IssueSourceAuthMode::GitHubCli => Ok(Some(GitHubAuth::GitHubCli)),
        IssueSourceAuthMode::PersonalToken => {
            let Some(resolver) = env.request.secret_resolver.as_ref() else {
                return Ok(None);
            };
            let Some(pat_id) = env.request.github_pat_secret_id.as_ref() else {
                return Err(
                    "GitHub Personal Access Token is not selected in Project Settings › General › Pull requests".to_owned(),
                );
            };
            match resolver.resolve_internal(pat_id, env.control.cancellation_token()) {
                Ok(secret) => {
                    let tok = secret.expose_secret().to_owned();
                    env.redact_internal(&secret);
                    Ok(Some(GitHubAuth::PersonalToken(tok)))
                }
                Err(failure) => {
                    let problem = failure.to_problem(Some(env.request.project_id));
                    let msg = problem.title();
                    let _ = env.tx.send(RunnerEvent::SecretProblem {
                        step_index: None,
                        node_path: None,
                        step_title: env.request.workflow.name.clone(),
                        problem,
                    });
                    Err(msg)
                }
            }
        }
    }
}
