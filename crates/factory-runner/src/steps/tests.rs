//! Each kind of step, run on its own: from a step environment and its definition, with no
//! workflow walked around it.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use factory_secrets::{RunSecretsCache, SecretRedactor};
use factory_types::{
    CommandPath, GateChoice, IssueSourceAuthMode, ResolvedCommandPath,
    child_process::{LoginShellPathError, bruk_path},
};
use factory_workflows::{
    definitions::{
        ApprovalGateStepDef, CommentOnIssueStepDef, ModuleStepDef, OpenPullRequestStepDef,
        SetIssueStatusStepDef, ShellCommandStepDef,
    },
    node_path::NodePath,
    step_context::TemplateContext,
    workflow_run::{RunStepStatus, StepTranscriptEntry},
};
use tempfile::TempDir;

use super::{PathSource, RunUsageTotals, Step, StepEnv, StepInput, StepResult};
use crate::{
    GateDecision, RunControlHandle, RunnerError, RunnerEvent, WorkflowRunRequest,
    git::RunDiffBase,
    tests::{api_key_resolver, git_ok, repo_with_origin, tool_only_request, write_fake_cli},
};

/// Where [`run_alone`] says a step is in its workflow, as the runner would.
pub(crate) fn alone_at() -> NodePath {
    "block/step".parse().expect("a node path")
}

/// Runs `step` on its own in the project checkout of `request`, as the run's step `index` at
/// [`alone_at`], in the attempt `attempt` of a loop of 3 when it has one, rendering its templates
/// with `template`. `on_event` sees each event as it comes, with the run's control. Returns how
/// the step ended, what the run had used once it had, and the step's events, every one of which
/// that is about the step names the place it was given, whatever kind of step it is (BRUK-164).
pub(crate) fn run_alone(
    request: &WorkflowRunRequest,
    step: &(impl Step + Sync),
    index: usize,
    attempt: Option<u32>,
    template: &TemplateContext,
    mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> (StepResult, RunUsageTotals, Vec<RunnerEvent>) {
    let control = RunControlHandle::new();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let control = &control;
        let runner = scope.spawn(move || {
            let command_path = request.command_path.resolve();
            let mut env = StepEnv {
                request,
                command_path: &command_path,
                control: control.clone(),
                tx: &tx,
                working_dir: request.project_root.clone(),
                lane: None,
                branch_name: &request.default_branch,
                is_isolated_worktree: false,
                shared_working_dir: false,
                diff_base: RunDiffBase::default(),
                secrets_cache: RunSecretsCache::new(),
                redactor: SecretRedactor::empty(),
                run_secrets: Vec::new(),
                usage: RunUsageTotals::default(),
            };
            let input = StepInput {
                index,
                path: alone_at(),
                attempt,
                max_attempts: attempt.map(|_| 3),
                template,
            };
            let result = step.run(&mut env, &input);
            (result, env.usage)
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut events = Vec::new();
        // The step's thread owns the sender, so the channel disconnects once the step has ended.
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => {
                    on_event(control, &event);
                    events.push(event);
                }
                // A sender the step left behind kept the channel open after it ended.
                Err(mpsc::RecvTimeoutError::Timeout) if runner.is_finished() => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    control.stop();
                    panic!("the step didn't finish within 60s: {events:#?}");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let (result, usage) = runner.join().expect("the step panicked");
        events.extend(rx.try_iter());
        for event in &events {
            if let Some(path) = event.node_path() {
                assert_eq!(*path, alone_at(), "{event:?}");
            }
        }
        (result, usage, events)
    })
}

/// What the steps render with: the run's inputs and nothing else.
pub(crate) fn inputs(inputs: &[(&str, &str)]) -> TemplateContext {
    TemplateContext {
        inputs: inputs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        ..TemplateContext::default()
    }
}

/// Each step that started, by its number, with the loop attempt it ran in.
pub(crate) fn started(events: &[RunnerEvent]) -> Vec<(usize, Option<u32>)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStarted {
                step_index,
                attempt,
                ..
            } => Some((*step_index, *attempt)),
            _ => None,
        })
        .collect()
}

/// Each step that finished, by its number, with how.
pub(crate) fn finished(events: &[RunnerEvent]) -> Vec<(usize, RunStepStatus)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepFinished {
                step_index, status, ..
            } => Some((*step_index, *status)),
            _ => None,
        })
        .collect()
}

fn output<'o>(outputs: &'o BTreeMap<String, String>, key: &str) -> Option<&'o str> {
    outputs.get(key).map(String::as_str)
}

/// A run with no module host, an issue source or secrets, in `dir`.
fn request(dir: &TempDir) -> WorkflowRunRequest {
    tool_only_request(dir.path(), Vec::new(), dir.path().join("rt"))
}

fn shell_step(id: &str, name: &str, command: &str) -> ShellCommandStepDef {
    ShellCommandStepDef {
        id: id.to_owned(),
        name: name.to_owned(),
        command: command.to_owned(),
        env: BTreeMap::new(),
        on_failure: None,
        writes: None,
    }
}

/// A shell step runs on its own as the step it's given to be, with its templates rendered from
/// the scope it's given, and gives back what the steps after it read.
#[test]
fn a_shell_step_runs_on_its_own_and_gives_back_what_the_steps_after_it_read() {
    let dir = TempDir::new().unwrap();
    let mut step = shell_step("greet", "Greet", "printf 'hi %s' \"$NAME\"");
    step.env
        .insert("NAME".to_owned(), "{{ inputs.name }}".to_owned());

    let (result, usage, events) = run_alone(
        &request(&dir),
        &step,
        3,
        None,
        &inputs(&[("name", "Bruk")]),
        |_, _| {},
    );

    let given = result.outcome.expect("it ran");
    assert_eq!(given.capture.exit_code, 0);
    assert_eq!(given.capture.output, "hi Bruk");
    assert_eq!(output(&given.outputs, "greet.stdout"), Some("hi Bruk"));
    assert_eq!(output(&given.outputs, "greet.exit_code"), Some("0"));
    assert!(result.settings_change.is_none());
    assert_eq!(usage, RunUsageTotals::default());
    assert_eq!(started(&events), [(3, None)]);
    assert_eq!(finished(&events), [(3, RunStepStatus::Done)]);
}

/// A shell step's actor in the run view is one short line of the command it ran, rendered: a
/// script's first line, or a long line's first 42 characters, as the workflow editor and the
/// Workflows page show it.
#[test]
fn a_shell_steps_actor_is_one_short_line_of_its_rendered_command() {
    let dir = TempDir::new().unwrap();
    let request = request(&dir);
    let actor = |events: &[RunnerEvent]| {
        events
            .iter()
            .find_map(|event| match event {
                RunnerEvent::StepStarted { actor_badge, .. } => Some(actor_badge.clone()),
                _ => None,
            })
            .expect("the step started")
    };

    let script = shell_step("check", "Check", "echo {{ inputs.name }}\necho done\n");
    let (_, _, events) = run_alone(
        &request,
        &script,
        0,
        None,
        &inputs(&[("name", "Bruk")]),
        |_, _| {},
    );
    assert_eq!(actor(&events), "Shell · echo Bruk…");

    let long = shell_step(
        "long",
        "Long",
        "true --one --two --three --four --five --six",
    );
    let (_, _, events) = run_alone(&request, &long, 0, None, &inputs(&[]), |_, _| {});
    assert_eq!(
        actor(&events),
        "Shell · true --one --two --three --four --five --s…"
    );
}

/// A shell step that fails fails the run outside a loop, and inside one gives back how it went for
/// the loop to judge.
#[test]
fn a_failing_shell_step_fails_on_its_own_unless_a_loop_judges_it() {
    let dir = TempDir::new().unwrap();
    let request = request(&dir);
    let step = shell_step("check", "Check", "echo broken >&2; exit 3");

    let (result, _, events) = run_alone(&request, &step, 0, None, &inputs(&[]), |_, _| {});
    let err = result.outcome.unwrap_err();
    assert!(
        matches!(&err, RunnerError::Process(reason) if reason == "shell step 'Check' exited with status 3"),
        "{err:?}"
    );
    assert_eq!(finished(&events), [(0, RunStepStatus::Failed)]);

    let (result, _, events) = run_alone(&request, &step, 4, Some(2), &inputs(&[]), |_, _| {});
    let given = result.outcome.expect("the loop judges it");
    assert_eq!(given.capture.exit_code, 3);
    assert_eq!(given.capture.stderr, "broken");
    assert_eq!(output(&given.outputs, "check.exit_code"), Some("3"));
    assert_eq!(started(&events), [(4, Some(2))]);
    assert_eq!(finished(&events), [(4, RunStepStatus::Failed)]);
}

/// A login shell's `PATH` as the run read it when it started: a folder with a fake `pnpm`, which
/// Bruk's own `PATH` lacks, then the system's. Returns it as the run's `command_path` and joined.
fn login_shell_with_pnpm(dir: &TempDir) -> (CommandPath, String) {
    let bin = dir.path().join("login-bin");
    fs::create_dir_all(&bin).unwrap();
    let pnpm = bin.join("pnpm");
    fs::write(&pnpm, "#!/bin/sh\necho \"pnpm $*\"\n").unwrap();
    fs::set_permissions(&pnpm, fs::Permissions::from_mode(0o755)).unwrap();
    let dirs = vec![bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
    let joined = std::env::join_paths(&dirs).unwrap().into_string().unwrap();
    (CommandPath::Given(Ok(dirs)), joined)
}

/// What the step inspector shows of a shell step's sandbox and config.
fn shell_card(events: &[RunnerEvent]) -> (String, String) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepStarted { agent_info, .. } => {
                Some((agent_info.sandbox.clone(), agent_info.config.clone()))
            }
            _ => None,
        })
        .expect("the step started")
}

/// The notices in the step's transcript.
fn notices(events: &[RunnerEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::Notice { message },
                ..
            } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// The `PATH` a shell step's command ran with, and what its card and transcript said of it.
fn path_of_shell_step(
    request: &WorkflowRunRequest,
    step_path: Option<&str>,
) -> (String, String, Vec<String>) {
    let mut step = shell_step("path", "Path", "printf '%s' \"$PATH\"");
    if let Some(path) = step_path {
        step.env.insert("PATH".to_owned(), path.to_owned());
    }
    let (result, _, events) = run_alone(request, &step, 0, None, &inputs(&[]), |_, _| {});
    let path = result.outcome.expect("it ran").capture.output;
    (path, shell_card(&events).1, notices(&events))
}

fn unreadable_login_shell() -> CommandPath {
    CommandPath::Given(Err(LoginShellPathError {
        shell: PathBuf::from("/bin/zsh"),
        reason: "it timed out after 10s".to_owned(),
    }))
}

#[test]
fn shell_steps_use_the_configured_socket_unless_the_project_or_step_sets_one() {
    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    let (_, resolver) = api_key_resolver("fake-api-key-123456789");
    request.secret_resolver = Some(resolver.clone());
    request.ssh_auth_sock = Some("/configured.sock".to_owned());
    let mut step = shell_step("socket", "Socket", r#"echo "$SSH_AUTH_SOCK""#);
    let socket = |step: &ShellCommandStepDef| {
        let (result, _, _) = run_alone(&request, step, 0, None, &inputs(&[]), |_, _| {});
        result.outcome.unwrap().capture.stdout
    };
    assert_eq!(socket(&step), "/configured.sock");

    let mut snapshot = (*resolver.snapshot()).clone();
    snapshot.project_plain_env.insert(
        request.project_id,
        BTreeMap::from([("SSH_AUTH_SOCK".to_owned(), "/project.sock".to_owned())]),
    );
    resolver.update_snapshot(snapshot);
    assert_eq!(socket(&step), "/project.sock");

    step.env
        .insert("SSH_AUTH_SOCK".to_owned(), "/step.sock".to_owned());
    assert_eq!(socket(&step), "/step.sock");
}

#[test]
fn shell_steps_only_receive_the_projects_gh_token() {
    const AMBIENT: &str = "fake-ambient-token-123456789";
    const PROJECT: &str = "fake-project-token-987654321";
    // Give the runner a known inherited token without changing other tests' environment.
    if std::env::var("GH_TOKEN").as_deref() != Ok(AMBIENT) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("shell_steps_only_receive_the_projects_gh_token")
            .env("GH_TOKEN", AMBIENT)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    let absent = shell_step("absent", "Absent", r#"test -z "${GH_TOKEN+x}""#);
    for resolver in [None, Some(api_key_resolver("fake-api-key-123456789").1)] {
        request.secret_resolver = resolver;
        let (result, _, _) = run_alone(&request, &absent, 0, None, &inputs(&[]), |_, _| {});
        result.outcome.expect("no inherited token");
    }

    request.secret_resolver = Some(crate::tests::project_secret_resolver("GH_TOKEN", PROJECT).1);
    let show = shell_step("show", "Show", r#"echo "$GH_TOKEN"; echo "$GH_TOKEN" >&2"#);
    let (result, _, events) = run_alone(&request, &show, 0, None, &inputs(&[]), |_, _| {});
    let capture = result.outcome.unwrap().capture;
    assert_eq!(capture.stdout, "[secret:GH_TOKEN]");
    assert_eq!(capture.stderr, "[secret:GH_TOKEN]");
    let shown = format!("{events:?}");
    assert!(!shown.contains(PROJECT));
    assert!(!shown.contains(AMBIENT));
}

/// With the project inheriting the host's `PATH`, a shell step runs with the login shell's, so it
/// finds the tools Bruk's own `PATH` lacks when Bruk was opened from Finder. A `PATH` among the
/// project's variables wins over it, and one in the step's `env:` wins over both (BRUK-225). The
/// step's card says it runs with Bruk's environment, without a sandbox, and which `PATH` it has.
#[test]
fn a_shell_step_gets_the_login_shells_path_unless_the_project_or_the_step_sets_one() {
    let dir = TempDir::new().unwrap();
    let (login, login_path) = login_shell_with_pnpm(&dir);
    let mut request = request(&dir);
    request.command_path = login;

    let test = shell_step("test", "Test", "pnpm test");
    let (result, _, events) = run_alone(&request, &test, 0, None, &inputs(&[]), |_, _| {});
    assert_eq!(
        result.outcome.expect("pnpm was found").capture.output,
        "pnpm test"
    );
    assert_eq!(
        shell_card(&events),
        (
            "None".to_owned(),
            "Bruk's environment · login shell PATH".to_owned()
        )
    );
    assert!(notices(&events).is_empty(), "{:?}", notices(&events));

    assert_eq!(
        path_of_shell_step(&request, None),
        (
            login_path.clone(),
            "Bruk's environment · login shell PATH".to_owned(),
            Vec::new()
        )
    );

    request
        .project_env
        .insert("PATH".to_owned(), "/project/bin:/usr/bin:/bin".to_owned());
    assert_eq!(
        path_of_shell_step(&request, None),
        (
            "/project/bin:/usr/bin:/bin".to_owned(),
            "Bruk's environment · project's PATH".to_owned(),
            Vec::new()
        )
    );

    assert_eq!(
        path_of_shell_step(&request, Some("/step/bin:/usr/bin:/bin")),
        (
            "/step/bin:/usr/bin:/bin".to_owned(),
            "Bruk's environment · step's PATH".to_owned(),
            Vec::new()
        )
    );
}

/// When the login shell's `PATH` can't be read, a shell step runs with Bruk's own and says why,
/// unless the project sets a `PATH` of its own. A project that doesn't inherit the host's `PATH`
/// gives its shell steps Bruk's own and says nothing of the login shell (BRUK-225).
#[test]
fn a_shell_step_keeps_bruks_path_and_says_why_when_the_login_shell_cant_be_read() {
    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    request.command_path = unreadable_login_shell();

    assert_eq!(
        path_of_shell_step(&request, None),
        (
            bruk_path(),
            "Bruk's environment · Bruk's PATH".to_owned(),
            vec![format!(
                "Commands run with Bruk's own PATH ({}) because Bruk couldn't read PATH from the login shell `/bin/zsh`: it timed out after 10s",
                bruk_path()
            )]
        )
    );
    let (_, _, said) = path_of_shell_step(&request, Some("/step/bin:/usr/bin:/bin"));
    assert!(said.is_empty(), "{said:?}");
    request
        .project_env
        .insert("PATH".to_owned(), "/project/bin:/usr/bin:/bin".to_owned());
    let (_, _, said) = path_of_shell_step(&request, None);
    assert!(said.is_empty(), "{said:?}");

    request.project_env.clear();
    request.command_path = CommandPath::Bruk;
    assert_eq!(
        path_of_shell_step(&request, None),
        (
            bruk_path(),
            "Bruk's environment · Bruk's PATH".to_owned(),
            Vec::new()
        )
    );
}

/// A shell step whose command isn't found (exit 127) says which `PATH` the shell looked on, and,
/// when the project doesn't inherit the login shell's, where to turn that on.
#[test]
fn a_command_the_shell_cant_find_says_which_path_it_looked_on() {
    let dir = TempDir::new().unwrap();
    let (login, login_path) = login_shell_with_pnpm(&dir);
    let mut request = request(&dir);
    request.command_path = login;
    let step = shell_step("test", "Test", "bruk-missing-tool run");

    let (result, _, events) = run_alone(&request, &step, 2, Some(1), &inputs(&[]), |_, _| {});
    assert_eq!(
        result
            .outcome
            .expect("the loop judges it")
            .capture
            .exit_code,
        127
    );
    assert_eq!(
        notices(&events),
        [format!(
            "Exit 127 means the shell couldn't find a command. It looked on your login shell's PATH: {login_path}"
        )]
    );

    request.command_path = CommandPath::Bruk;
    let (result, _, events) = run_alone(&request, &step, 0, None, &inputs(&[]), |_, _| {});
    let err = result.outcome.unwrap_err();
    assert!(
        matches!(&err, RunnerError::Process(reason) if reason == "shell step 'Test' exited with status 127"),
        "{err:?}"
    );
    assert_eq!(
        notices(&events),
        [format!(
            "Exit 127 means the shell couldn't find a command. Inherit host PATH and toolchain shims is off in Project Settings › Environment, so it looked on Bruk's own PATH: {}",
            bruk_path()
        )]
    );

    let mut step = step;
    step.env
        .insert("PATH".to_owned(), "/step/bin:/usr/bin:/bin".to_owned());
    let (_, _, events) = run_alone(&request, &step, 0, Some(1), &inputs(&[]), |_, _| {});
    assert_eq!(
        notices(&events),
        [
            "Exit 127 means the shell couldn't find a command. It looked on the PATH the step's env: sets: /step/bin:/usr/bin:/bin"
        ]
    );
}

/// An agent step's session gets the run's login shell `PATH` for the processes its agent starts,
/// and the commands they run; a `PATH` among the project's variables goes with the session's
/// variables, which win over it (BRUK-225).
#[test]
fn an_agent_session_gets_the_login_shells_path() {
    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    let login = ResolvedCommandPath::login_shell("/opt/homebrew/bin:/usr/bin:/bin");

    let session = super::agent::session_environment(&request, &login, None);
    assert_eq!(session.path(), Some("/opt/homebrew/bin:/usr/bin:/bin"));
    let session =
        super::agent::session_environment(&request, &ResolvedCommandPath::default(), None);
    assert_eq!(session.path(), None);

    request
        .project_env
        .insert("PATH".to_owned(), "/project/bin".to_owned());
    let session = super::agent::session_environment(&request, &login, None);
    assert_eq!(
        session.plain_vars().get("PATH").map(String::as_str),
        Some("/project/bin")
    );
}

/// An approval gate runs on its own: it asks in the Inbox under its own number, waits for the
/// answer, and gives back the note it was approved with.
#[test]
fn an_approval_gate_runs_on_its_own_and_gives_back_the_note_it_was_approved_with() {
    let dir = TempDir::new().unwrap();
    let gate = ApprovalGateStepDef {
        id: "review".to_owned(),
        name: "Review".to_owned(),
        prompt: "Ship {{ inputs.name }}?".to_owned(),
        choices: Default::default(),
        on_failure: None,
    };
    let mut asked = Vec::new();

    let (result, _, events) = run_alone(
        &request(&dir),
        &gate,
        5,
        None,
        &inputs(&[("name", "Bruk")]),
        |control, event| {
            if let RunnerEvent::ApprovalRequested {
                gate_id,
                step_index,
                prompt,
                ..
            } = event
            {
                asked.push((gate_id.clone(), *step_index, prompt.clone()));
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::Approve {
                        note: Some("ship it".to_owned()),
                    }
                ));
            }
        },
    );

    assert_eq!(
        asked,
        [("gate-run-tools-5".to_owned(), 5, "Ship Bruk?".to_owned())]
    );
    let given = result.outcome.expect("it was approved");
    assert_eq!(given.capture.exit_code, 0);
    assert_eq!(output(&given.outputs, "review.output"), Some("ship it"));
    assert_eq!(output(&given.outputs, "review.choice"), Some("approve"));
    assert_eq!(output(&given.outputs, "review.exit_code"), Some("0"));
    assert_eq!(finished(&events), [(5, RunStepStatus::Done)]);
    assert!(events.iter().any(|event| matches!(
        event,
        RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::UserSteering { message },
            ..
        } if message == "Approved: ship it"
    )));
}

/// A gate with choices of its own (BRUK-171) offers them in the Inbox in place of Approve and
/// Request Changes, which it doesn't take, nor a choice it doesn't have; once someone picks one, it
/// gives the choice's id as its `choice` and their note as its `output`.
#[test]
fn an_approval_gate_with_choices_takes_only_its_own_and_gives_back_the_one_picked() {
    let dir = TempDir::new().unwrap();
    let choices = vec![
        GateChoice {
            id: "agent".to_owned(),
            label: "Send to an agent".to_owned(),
            files: Vec::new(),
        },
        GateChoice {
            id: "myself".to_owned(),
            label: "I'll resolve it".to_owned(),
            files: Vec::new(),
        },
    ];
    let gate = ApprovalGateStepDef {
        id: "decide".to_owned(),
        name: "Decide".to_owned(),
        prompt: "What now?".to_owned(),
        choices: choices.clone().into(),
        on_failure: None,
    };
    let mut offered = Vec::new();

    let (result, _, events) = run_alone(
        &request(&dir),
        &gate,
        2,
        None,
        &inputs(&[]),
        |control, event| {
            if let RunnerEvent::ApprovalRequested {
                gate_id, choices, ..
            } = event
            {
                offered.clone_from(choices);
                for refused in [
                    GateDecision::Approve { note: None },
                    GateDecision::RequestChanges { note: None },
                    GateDecision::Choice {
                        id: "nobody".to_owned(),
                        note: None,
                    },
                ] {
                    assert!(
                        !control.resolve_gate(gate_id, refused.clone()),
                        "{refused:?}"
                    );
                }
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::Choice {
                        id: "myself".to_owned(),
                        note: Some(" On it. ".to_owned()),
                    }
                ));
            }
        },
    );

    assert_eq!(offered, choices);
    let given = result.outcome.expect("a choice was picked");
    assert_eq!(given.capture.exit_code, 0);
    assert_eq!(output(&given.outputs, "decide.choice"), Some("myself"));
    assert_eq!(output(&given.outputs, "decide.output"), Some("On it."));
    assert_eq!(finished(&events), [(2, RunStepStatus::Done)]);
    assert!(events.iter().any(|event| matches!(
        event,
        RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::UserSteering { message },
            ..
        } if message == "Chose \"I'll resolve it\": On it."
    )));
}

/// Request Changes fails a gate (BRUK-171): outside a loop with the note as its error; directly
/// in one with exit code 1, `request_changes` as its `choice` and the note as its `output`, for the
/// loop's exit conditions to judge, in the attempt its card says (BRUK-172).
#[test]
fn request_changes_fails_a_gate_with_its_note_and_in_a_loop_gives_its_choice() {
    let dir = TempDir::new().unwrap();
    let gate = ApprovalGateStepDef {
        id: "review".to_owned(),
        name: "Review".to_owned(),
        prompt: "Ship it?".to_owned(),
        choices: Default::default(),
        on_failure: None,
    };
    let request_changes = |control: &RunControlHandle, event: &RunnerEvent| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            assert!(control.resolve_gate(
                gate_id,
                GateDecision::RequestChanges {
                    note: Some("Fix the typo".to_owned()),
                }
            ));
        }
    };

    let (result, _, events) = run_alone(
        &request(&dir),
        &gate,
        0,
        None,
        &inputs(&[]),
        request_changes,
    );
    let err = result.outcome.unwrap_err();
    assert!(
        matches!(&err, RunnerError::Process(reason) if reason == "Fix the typo"),
        "{err:?}"
    );
    assert_eq!(finished(&events), [(0, RunStepStatus::Failed)]);
    assert_eq!(started(&events), [(0, None)]);

    let (result, _, events) = run_alone(
        &request(&dir),
        &gate,
        3,
        Some(1),
        &inputs(&[]),
        request_changes,
    );
    let given = result.outcome.expect("the loop judges it");
    assert_eq!(given.capture.exit_code, 1);
    assert_eq!(
        output(&given.outputs, "review.choice"),
        Some("request_changes")
    );
    assert_eq!(
        output(&given.outputs, "review.output"),
        Some("Fix the typo")
    );
    assert_eq!(output(&given.outputs, "review.exit_code"), Some("1"));
    assert_eq!(finished(&events), [(3, RunStepStatus::Failed)]);
    // In a review loop, its card says which round it waits in (BRUK-172).
    assert_eq!(started(&events), [(3, Some(1))]);
    assert!(events.iter().any(|event| matches!(
        event,
        RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::UserSteering { message },
            ..
        } if message == "Requested changes: Fix the typo"
    )));
}

/// Issue steps run on their own; with no linked issue they change nothing and say so, and only the
/// comment gives the steps after it an output.
#[test]
fn issue_steps_run_on_their_own_and_change_nothing_without_a_linked_issue() {
    let dir = TempDir::new().unwrap();
    let request = request(&dir);
    let comment = CommentOnIssueStepDef {
        id: "note".to_owned(),
        name: "Note".to_owned(),
        body: "{{ inputs.name }} is done".to_owned(),
        on_failure: None,
    };
    let status = SetIssueStatusStepDef {
        id: "label".to_owned(),
        name: "Label".to_owned(),
        add_labels: vec!["done".to_owned()],
        remove_labels: Vec::new(),
        status: None,
        on_failure: None,
    };

    let (result, _, events) = run_alone(
        &request,
        &comment,
        1,
        None,
        &inputs(&[("name", "Bruk")]),
        |_, _| {},
    );
    let given = result.outcome.expect("it ran");
    assert_eq!(
        output(&given.outputs, "note.output"),
        Some("Comment prepared (no linked issue): Bruk is done")
    );
    assert_eq!(finished(&events), [(1, RunStepStatus::Done)]);

    let (result, _, events) = run_alone(&request, &status, 2, None, &inputs(&[]), |_, _| {});
    let given = result.outcome.expect("it ran");
    assert!(given.outputs.is_empty(), "{:?}", given.outputs);
    assert_eq!(finished(&events), [(2, RunStepStatus::Done)]);
}

/// A module step runs on its own, and fails saying why when no module host runs its type.
#[test]
fn a_module_step_runs_on_its_own_and_fails_without_a_module_to_run_it() {
    let dir = TempDir::new().unwrap();
    let step = ModuleStepDef {
        id: "notify".to_owned(),
        name: "Notify".to_owned(),
        uses: "acme.chat/post".to_owned(),
        with: BTreeMap::new(),
        on_failure: None,
    };

    let (result, _, events) = run_alone(&request(&dir), &step, 2, None, &inputs(&[]), |_, _| {});

    let err = result.outcome.unwrap_err();
    assert!(
        matches!(&err, RunnerError::ModuleStep(reason) if reason.starts_with("step 'Notify' failed: ")),
        "{err:?}"
    );
    assert_eq!(started(&events), [(2, None)]);
    assert_eq!(finished(&events), [(2, RunStepStatus::Failed)]);
}

/// A pull request step runs on its own, and when the project's token is to be used and none is
/// picked, says where to pick one before it calls git or `gh`, in its transcript too
/// (BRUK-249).
#[test]
fn a_pull_request_step_runs_on_its_own_and_says_where_to_pick_its_token() {
    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    let (_store, resolver) = api_key_resolver("value");
    request.github_auth_mode = IssueSourceAuthMode::PersonalToken;
    request.secret_resolver = Some(resolver);
    let step = OpenPullRequestStepDef {
        id: "pr".to_owned(),
        name: "Open PR".to_owned(),
        title: "Fix status".to_owned(),
        body: "Body".to_owned(),
        draft: None,
        on_failure: None,
    };

    let (result, _, events) = run_alone(&request, &step, 6, None, &inputs(&[]), |_, _| {});

    let err = result.outcome.unwrap_err();
    assert!(
        matches!(&err, RunnerError::Secret(reason) if reason.contains("Project Settings › General › Pull requests")),
        "{err:?}"
    );
    assert_eq!(started(&events), [(6, None)]);
    assert_eq!(notices(&events), [err.to_string()]);
    assert!(commands(&events).is_empty(), "{:?}", commands(&events));
    assert_eq!(finished(&events), [(6, RunStepStatus::Failed)]);
}

fn pr_step() -> OpenPullRequestStepDef {
    OpenPullRequestStepDef {
        id: "pr".to_owned(),
        name: "Open PR".to_owned(),
        title: "Fix status".to_owned(),
        body: "Body".to_owned(),
        draft: None,
        on_failure: None,
    }
}

/// Each command in the steps' transcripts, with how it ended.
fn commands(events: &[RunnerEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                entry:
                    StepTranscriptEntry::ToolCall {
                        target,
                        status_text,
                        ..
                    },
                ..
            } => Some((target.clone(), status_text.clone())),
            _ => None,
        })
        .collect()
}

/// Why a step that failed for want of a command failed.
fn process_failure(result: StepResult) -> String {
    match result.outcome {
        Err(RunnerError::Process(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

/// What a pull request step that can't find `gh` says before it says where it looked.
const GH_NOT_FOUND: &str = "GitHub CLI ('gh') was not found on PATH. Install it from https://cli.github.com and sign in with `gh auth login`.";

/// With the project inheriting the host's `PATH`, a pull request step finds `gh` on the login
/// shell's, as a shell step finds its commands there, and runs it with that `PATH`: Bruk opened
/// from the Finder has only the system's folders on its own, which miss a Homebrew `gh`
/// (BRUK-229).
#[test]
fn a_pull_request_step_finds_gh_on_the_login_shells_path() {
    let dir = TempDir::new().unwrap();
    let (origin, repo) = repo_with_origin(dir.path());
    git_ok(&repo, &["checkout", "--quiet", "-b", "fix-status"]);
    let bin = dir.path().join("login-bin");
    let gh_log = dir.path().join("gh.log");
    write_fake_cli(
        &bin,
        "gh",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$PATH\" \"$@\" >> '{}'\necho https://github.com/acme/repo/pull/9\n",
            gh_log.display()
        ),
    );
    let dirs = vec![bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
    let login_path = std::env::join_paths(&dirs).unwrap().into_string().unwrap();
    let mut request = tool_only_request(&repo, Vec::new(), dir.path().join("rt"));
    request.command_path = CommandPath::Given(Ok(dirs));

    let (result, _, events) = run_alone(&request, &pr_step(), 0, None, &inputs(&[]), |_, _| {});

    let given = result.outcome.expect("gh was found");
    assert_eq!(given.capture.output, "https://github.com/acme/repo/pull/9");
    let called = fs::read_to_string(&gh_log).unwrap();
    let called: Vec<&str> = called.lines().collect();
    assert_eq!(called[..3], [login_path.as_str(), "pr", "create"]);
    assert_eq!(
        git_ok(&origin, &["rev-parse", "--verify", "--quiet", "fix-status"]).len(),
        40
    );
    assert_eq!(finished(&events), [(0, RunStepStatus::Done)]);
    assert!(notices(&events).is_empty(), "{:?}", notices(&events));
}

/// A pull request step that can't find `gh` says which `PATH` it looked on, before it commits or
/// pushes anything, as a shell step whose command isn't found does: the login shell's, or a
/// `PATH` among the project's variables, which wins over it (BRUK-229). Its transcript says so
/// too (BRUK-249).
#[test]
fn a_pull_request_step_that_cant_find_gh_says_which_path_it_looked_on() {
    let dir = TempDir::new().unwrap();
    let empty = dir.path().join("empty-bin");
    fs::create_dir_all(&empty).unwrap();
    let empty_path = empty.display().to_string();
    let mut request = request(&dir);
    request.command_path = CommandPath::Given(Ok(vec![empty.clone()]));
    let failure = |request: &WorkflowRunRequest| {
        let (result, _, events) = run_alone(request, &pr_step(), 0, None, &inputs(&[]), |_, _| {});
        assert_eq!(finished(&events), [(0, RunStepStatus::Failed)]);
        assert!(commands(&events).is_empty(), "{:?}", commands(&events));
        let reason = process_failure(result);
        assert_eq!(notices(&events), [reason.as_str()]);
        reason
    };

    assert_eq!(
        failure(&request),
        format!("{GH_NOT_FOUND} The step looked on your login shell's PATH: {empty_path}")
    );

    request
        .project_env
        .insert("PATH".to_owned(), empty_path.clone());
    request.command_path = CommandPath::Bruk;
    assert_eq!(
        failure(&request),
        format!("{GH_NOT_FOUND} The step looked on the project's PATH variable: {empty_path}")
    );
}

/// A pull request step that looks for `gh` on Bruk's own `PATH` says so, and why: with the
/// login shell's off, where to turn it on, and when the login shell couldn't be read, its
/// transcript says why first, as a shell step's does (BRUK-229).
#[test]
fn a_pull_request_step_on_bruks_own_path_says_why_it_looked_there() {
    assert_eq!(
        super::pull_request::gh_not_found(PathSource::Bruk, "/usr/bin:/bin:/usr/sbin:/sbin"),
        format!(
            "{GH_NOT_FOUND} Inherit host PATH and toolchain shims is off in Project Settings › Environment, so the step looked on Bruk's own PATH: /usr/bin:/bin:/usr/sbin:/sbin"
        )
    );
    assert_eq!(
        super::pull_request::gh_not_found(PathSource::BrukUnread, "/usr/bin:/bin"),
        format!(
            "{GH_NOT_FOUND} The step looked on Bruk's own PATH, since your login shell's couldn't be read: /usr/bin:/bin"
        )
    );

    // Bruk's own `PATH` (the tests') may hold a `gh`, but the folder the step runs in isn't a
    // repository, so it fails either way.
    let dir = TempDir::new().unwrap();
    let mut request = request(&dir);
    request.command_path = unreadable_login_shell();
    let (result, _, events) = run_alone(&request, &pr_step(), 0, None, &inputs(&[]), |_, _| {});
    assert!(result.outcome.is_err());
    assert_eq!(
        notices(&events).first(),
        Some(&format!(
            "Commands run with Bruk's own PATH ({}) because Bruk couldn't read PATH from the login shell `/bin/zsh`: it timed out after 10s",
            bruk_path()
        ))
    );
}

/// A pull request step run on the default branch says in its transcript why it can't open a pull
/// request from it, after the `git rev-parse` that found the branch, and pushes nothing
/// (BRUK-249).
#[test]
fn a_pull_request_step_on_the_default_branch_says_why_in_its_transcript() {
    let dir = TempDir::new().unwrap();
    let (_origin, repo) = repo_with_origin(dir.path());
    let bin = dir.path().join("login-bin");
    let gh_log = dir.path().join("gh.log");
    write_fake_cli(
        &bin,
        "gh",
        &format!("#!/bin/sh\necho called >> '{}'\n", gh_log.display()),
    );
    let mut request = tool_only_request(&repo, Vec::new(), dir.path().join("rt"));
    request.command_path = CommandPath::Given(Ok(vec![
        bin,
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ]));

    let (result, _, events) = run_alone(&request, &pr_step(), 0, None, &inputs(&[]), |_, _| {});

    let reason = process_failure(result);
    assert!(
        reason.starts_with("Can't open a pull request from 'main'."),
        "{reason}"
    );
    assert_eq!(
        commands(&events),
        [(
            "git rev-parse --abbrev-ref HEAD".to_owned(),
            "exit 0".to_owned()
        )]
    );
    assert_eq!(notices(&events), [reason]);
    assert_eq!(finished(&events), [(0, RunStepStatus::Failed)]);
    assert!(!gh_log.exists(), "gh was called on the default branch");
}
