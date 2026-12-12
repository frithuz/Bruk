//! Pull request steps: the run's branch, its changes committed in the run's own worktree, pushed
//! to `origin`, and a pull request opened on it with `gh pr create`, the `gh` on the `PATH` the
//! run's shell steps get (BRUK-229). Each `git` and `gh` command shows in the step's transcript
//! as a shell step's command does, and so does why the step failed when no command says it
//! (BRUK-249).

use std::{
    borrow::Cow,
    ffi::OsStr,
    time::{Duration, Instant},
};

use secrecy::{ExposeSecret, SecretString};

use factory_github::github::{GH_DEBUG_ENV_VARS, GitHubAuth, GitHubError, resolve_gh_binary};
use factory_types::{ChildCommand, ChildError, ChildOutput, IssueSourceAuthMode};
use factory_workflows::{
    definitions::OpenPullRequestStepDef,
    node_path::NodePath,
    workflow_run::{
        RunStepStatus, StepAgentInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone,
    },
};

use super::{
    PathSource, Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult,
    current_git_info, output_lines, report_command_path_problem, run_entry, step_outputs,
};
use crate::{
    RunnerError, RunnerEvent,
    git::{git_command, git_output},
};

/// How long the `git push` that opens a pull request may take. It waits on the remote, and one
/// that stops answering would otherwise hold the run until someone stops it.
const GIT_PUSH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long `gh pr create` may take, for the same reason as [`GIT_PUSH_TIMEOUT`].
const GH_PR_CREATE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

impl Step for OpenPullRequestStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        open_pull_request(env, self, input).into()
    }
}

fn open_pull_request(
    env: &mut StepEnv<'_>,
    step: &OpenPullRequestStepDef,
    input: &StepInput<'_>,
) -> Result<StepOutput, RunnerError> {
    let step_index = input.index;
    let node_path = &input.path;
    let ctx = input.template;
    let started = Instant::now();

    let rendered_title = env.redactor.redact(&ctx.render(&step.title));
    let title = if rendered_title.trim().is_empty() {
        format!(
            "{} (run #{})",
            env.request.workflow.name, env.request.run_number
        )
    } else {
        rendered_title.trim().to_owned()
    };
    let mut body = env.redactor.redact(&ctx.render(&step.body));
    if env.request.link_pr_closes_issue
        && let Some(issue_no) = env.request.work_key.as_ref().map(|key| key.number)
        && !body.contains(&format!("#{issue_no}"))
    {
        body.push_str(&format!("\n\nCloses #{issue_no}"));
    }

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "GitHub PR".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(StepAgentInfo {
            agent_name: "Pull Request".to_owned(),
            agent_scope: None,
            provider: "gh CLI".to_owned(),
            model: "—".to_owned(),
            sandbox: "—".to_owned(),
            config: "gh pr create".to_owned(),
            approvals: "Auto".to_owned(),
        }),
        git_info: Box::new(current_git_info(env)),
    });
    report_command_path_problem(env, step_index, node_path);

    let resolved_auth = match resolve_github_auth(env) {
        Ok(auth) => auth,
        Err(reason) => {
            let reason = StepCommands::new(env, step_index, node_path).failing(reason);
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Failed,
                duration_ms: started.elapsed().as_millis() as u64,
                output_preview: reason.clone(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            return Err(RunnerError::Secret(reason));
        }
    };
    let commands = StepCommands::new(env, step_index, node_path);
    let pr_result = create_pull_request(&commands, step, &title, &body, resolved_auth.as_ref())
        .map(|opened| PullRequest {
            url: env.redactor.redact(&opened.url),
            ..opened
        })
        .map_err(|err| env.redactor.redact(&err));
    // A step that runs again after it opened its pull request (Retry Step, BRUK-250) takes that one.
    if let Ok(PullRequest {
        url,
        already_open: true,
    }) = &pr_result
    {
        commands.notice(&format!(
            "A pull request for this branch is open already: {url}"
        ));
    }
    let pr_result = pr_result.map(|opened| opened.url);

    let duration_ms = started.elapsed().as_millis() as u64;
    if pr_result.is_err() && env.control.is_stopped() {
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
    let pr_result = pr_result.map_err(RunnerError::Process);
    match pr_result {
        Ok(url) => {
            let outputs = step_outputs(&step.id, 0, &url, "", &url);
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Done,
                duration_ms,
                output_preview: url.clone(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Ok(StepOutput {
                capture: StepOutputCapture {
                    stdout: url.clone(),
                    output: url,
                    ..Default::default()
                },
                outputs,
            })
        }
        Err(err) => {
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Failed,
                duration_ms,
                output_preview: err.to_string(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(err)
        }
    }
}

/// The pull request an Open pull request step opened, or found open already.
struct PullRequest {
    /// Its URL, as `gh` printed it.
    url: String,
    /// `gh pr create` found one open for the branch already, and the step takes it.
    already_open: bool,
}

/// Pushes the run's branch and opens the pull request with `gh pr create`, returning what `gh`
/// printed (the pull request's URL), or why it couldn't, unredacted. `gh` is looked for first,
/// so a step that can't find it commits and pushes nothing. Stopping the run ends whichever call
/// is running, and the two that wait on GitHub have deadlines. When `gh` won't open another for
/// the branch because one is open already, as when the step runs again after it opened one
/// (Retry Step, BRUK-250), it takes that one. Each command shows in the step's transcript.
fn create_pull_request(
    commands: &StepCommands<'_, '_>,
    step: &OpenPullRequestStepDef,
    title: &str,
    body: &str,
    auth: Option<&GitHubAuth>,
) -> Result<PullRequest, String> {
    let env = commands.env;
    let (path_source, path) = gh_path(env);
    let Ok(gh_bin) = resolve_gh_binary(Some(OsStr::new(&path))) else {
        return Err(commands.failing(gh_not_found(path_source, &path)));
    };
    let branch = push_run_branch_for_pr(commands, title)?;
    let mut args = vec!["pr", "create", "--head", branch.as_str(), "--title", title];
    let base = env.request.default_branch.trim();
    if !base.is_empty() {
        args.extend(["--base", base]);
    }
    if step.draft.unwrap_or(env.request.open_prs_as_draft) {
        args.push("--draft");
    }
    // The transcript leaves out the body, which can run to many lines.
    let shown = format!("{} --body …", command_line("gh", &args));
    // It runs with the `PATH` it was found on, for the `git` it runs and for a toolchain shim
    // that looks for its tool there.
    let mut command = ChildCommand::new(gh_bin)
        .current_dir(&env.working_dir)
        .env("PATH", &path)
        .env("GH_PROMPT_DISABLED", "1")
        .args(&args)
        .args(["--body", body])
        .timeout(GH_PR_CREATE_TIMEOUT)
        .new_session();
    for var in GH_DEBUG_ENV_VARS {
        command = command.env_remove(var);
    }
    if let Some(GitHubAuth::PersonalToken(tok)) = auth {
        command = command.env("GH_TOKEN", tok);
    }
    let result = command.run_with_cancel(env.control.agent_cancel());
    let mut entry = commands.entry(&shown, &result);
    let opened = match result {
        Err(err) => Err(format!("failed to run gh pr create: {err}")),
        Ok(output) if output.success() => Ok(PullRequest {
            url: output.stdout_text().trim().to_owned(),
            already_open: false,
        }),
        Ok(output) => {
            let stderr = output.stderr_text().trim().to_owned();
            match open_pull_request_url(&stderr) {
                Some(url) => {
                    // Not a failure: the step takes the one open already.
                    if let StepTranscriptEntry::ToolCall {
                        status_tone,
                        expanded,
                        ..
                    } = &mut entry
                    {
                        *status_tone = ToolStatusTone::Neutral;
                        *expanded = false;
                    }
                    Ok(PullRequest {
                        url,
                        already_open: true,
                    })
                }
                None => Err(stderr),
            }
        }
    };
    commands.append(entry);
    opened
}

/// The URL of the pull request `gh pr create` found open for the branch already, from why it
/// wouldn't open another (`a pull request for branch "x" into branch "main" already exists:`,
/// then the URL); `None` for any other error.
fn open_pull_request_url(stderr: &str) -> Option<String> {
    if !stderr.contains("already exists") {
        return None;
    }
    stderr
        .split_whitespace()
        .rev()
        .find(|word| word.starts_with("https://") || word.starts_with("http://"))
        .map(str::to_owned)
}

/// The `PATH` `gh` is looked for on and runs with, and where it comes from: the one a shell step
/// gets (BRUK-229), so a `PATH` among the project's variables, else the run's, which is the login
/// shell's when the project inherits it and else Bruk's own. Opened from the Finder, Bruk's own
/// has only the system's folders, which miss a Homebrew `gh`.
fn gh_path(env: &StepEnv<'_>) -> (PathSource, String) {
    match env.request.project_env.get("PATH") {
        Some(path) => (PathSource::Project, path.clone()),
        None => (PathSource::of(false, false, env), env.command_path.path()),
    }
}

/// What a pull request step that couldn't find `gh` on `path` fails with: that it isn't there,
/// and which `PATH` it looked on, as a shell step whose command wasn't found says.
pub(super) fn gh_not_found(source: PathSource, path: &str) -> String {
    format!(
        "{} {}: {path}",
        GitHubError::GhNotFoundOnPath,
        source.looked_on("the step")
    )
}

/// Gets the run's branch onto `origin` so `gh pr create` has a head to open the pull request
/// from, and returns the branch name. In the run's own worktree, outstanding changes (the diff
/// the review gate approved) are committed first; the user's own checkout is never committed to.
/// Stopping the run ends whichever `git` call is running. Each call shows in the step's
/// transcript.
fn push_run_branch_for_pr(commands: &StepCommands<'_, '_>, title: &str) -> Result<String, String> {
    let env = commands.env;
    let dir = env.working_dir.as_path();
    let git = |args: &[&str]| {
        git_output(
            commands.run(&command_line("git", args), &git_command(dir, args)),
            args,
        )
    };
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    let base = env.request.default_branch.trim();
    if branch == "HEAD" || branch == base {
        return Err(commands.failing(format!(
            "Can't open a pull request from '{branch}'. Turn on isolated worktrees in Project \
             Settings, or check out a feature branch first."
        )));
    }
    if env.is_isolated_worktree && !git(&["status", "--porcelain"])?.is_empty() {
        git(&["add", "-A"])?;
        git(&["commit", "--quiet", "-m", title])?;
    }
    let push_args = ["push", "--quiet", "-u", "origin", &branch];
    let mut push = git_command(dir, &push_args).timeout(GIT_PUSH_TIMEOUT);
    if let Some(sock) = env
        .request
        .ssh_auth_sock
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push = push.env("SSH_AUTH_SOCK", sock);
    }
    git_output(
        commands.run(&command_line("git", &push_args), &push),
        &push_args,
    )?;
    Ok(branch)
}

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
