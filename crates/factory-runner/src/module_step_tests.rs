//! Module steps (`step.type`) through the runner, end to end with a fake module in a real module
//! host.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use factory_config::SandboxNetworkPolicy;
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, StepTypeId,
    agent::UsageReport,
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
};
use factory_modules::{
    MemorySettings, ModuleHost, ModuleHostConfig, ModuleHostSlot, SettingsBackend,
};
use factory_types::{ExitField, ExitOperator, LoopRepeatMode, LoopWaitBetween, ProjectSandboxMode};
use factory_workflows::{
    definitions::{
        BrukCatalog, CaseWhen, ConditionDef, DefinitionOrigin, FailureHandlerDef, HandlerThen,
        LoopNodeDef, ModuleStepDef, ShellCommandStepDef, WorkflowDef, WorkflowNodeDef,
    },
    workflow_run::{
        RunExecutionState, RunStepStatus, StepTranscriptEntry, ToolStatusTone, WorkflowRunViewData,
    },
};
use serde_json::json;

use crate::{
    AgentModules, RunAccess, RunControlHandle, RunnerEvent, WorkflowRunRequest,
    apply_runner_event_to_view_data, spawn_workflow_run,
};

const API_KEY: &str = "sk_live_module_step_0123456789";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Post,
    Fail,
    LeakKey,
    WaitForStop,
    /// Answers having used 1,100 tokens of `acme/swift-1`, billed at $3.00.
    Paid,
    /// Answers having used 1,100 tokens of `acme/swift-1` without saying what they cost.
    TokensOnly,
}

struct FakePost {
    behaviour: Mutex<Behaviour>,
    requests: Mutex<Vec<StepExecRequest>>,
}

impl WorkflowStepHandler for FakePost {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message"))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        lock(&self.requests).push(request.clone());
        let attempt = request.attempt.unwrap_or(1);
        match *lock(&self.behaviour) {
            Behaviour::Post => {
                log.info(&format!(
                    "Posting to {}",
                    request.text_input("channel").unwrap_or_default()
                ));
                log.warning("The channel is muted");
                Ok(StepExecOutcome::succeeded(format!(
                    "Posted to {}",
                    request.text_input("channel").unwrap_or_default()
                ))
                .with_output("message_id", format!("m-{attempt}")))
            }
            Behaviour::Fail => Ok(StepExecOutcome::failed("Channel archived")),
            Behaviour::LeakKey => {
                let env = ctx.environment().agent_env(&request.env_token)?;
                let key = env.get("API_KEY").unwrap_or_default().to_owned();
                log.info(&format!("using {key}"));
                Ok(StepExecOutcome::succeeded(format!("Posted with {key}"))
                    .with_output("message_id", format!("id-{key}")))
            }
            Behaviour::WaitForStop => {
                assert!(
                    cancel.wait_timeout(Duration::from_secs(30)),
                    "never stopped"
                );
                Err(ModuleError::Cancelled)
            }
            Behaviour::Paid => Ok(StepExecOutcome::succeeded("Answered").with_usage(
                UsageReport::default()
                    .with_input_tokens(1_000)
                    .with_output_tokens(100)
                    .with_cost_micros(3_000_000)
                    .with_model("acme/swift-1"),
            )),
            Behaviour::TokensOnly => Ok(StepExecOutcome::succeeded("Answered").with_usage(
                UsageReport::default()
                    .with_input_tokens(1_000)
                    .with_output_tokens(100)
                    .with_model("acme/swift-1"),
            )),
        }
    }
}

struct ChatModule {
    post: Arc<FakePost>,
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "1.0.0")
            .with_capability(Capability::AgentEnvironment)
            .with_step_type(StepTypeId::from_static("post"))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::clone(&self.post) as Arc<dyn WorkflowStepHandler>]
    }
}

fn chat_host(dir: &Path, behaviour: Behaviour) -> (Arc<ModuleHost>, Arc<FakePost>) {
    chat_host_with(dir, behaviour, Arc::new(MemorySettings::new()))
}

fn chat_host_with(
    dir: &Path,
    behaviour: Behaviour,
    settings: Arc<MemorySettings>,
) -> (Arc<ModuleHost>, Arc<FakePost>) {
    let post = Arc::new(FakePost {
        behaviour: Mutex::new(behaviour),
        requests: Mutex::new(Vec::new()),
    });
    let host = ModuleHost::start(
        ModuleHostConfig::new(dir.join("modules")).with_settings(settings),
        vec![Arc::new(ChatModule {
            post: Arc::clone(&post),
        })],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (Arc::new(host), post)
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
}

fn post_step(id: &str, with: serde_json::Value) -> WorkflowNodeDef {
    module_step(id, "acme.chat/post", with)
}

fn module_step(id: &str, uses: &str, with: serde_json::Value) -> WorkflowNodeDef {
    WorkflowNodeDef::ModuleStep(ModuleStepDef {
        id: id.to_owned(),
        name: "Notify".to_owned(),
        uses: uses.to_owned(),
        with: serde_json::from_value(with).unwrap(),
        on_failure: None,
    })
}

fn shell_with_env(id: &str, command: &str, env: &[(&str, &str)]) -> WorkflowNodeDef {
    WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
        id: id.to_owned(),
        name: id.to_owned(),
        command: command.to_owned(),
        env: env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        on_failure: None,
        writes: None,
    })
}

fn request(
    repo: &Path,
    nodes: Vec<WorkflowNodeDef>,
    runtime_root: PathBuf,
    host: &Arc<ModuleHost>,
) -> WorkflowRunRequest {
    WorkflowRunRequest {
        run_id: "run-steps".to_owned(),
        run_number: 1,
        project_id: 7,
        project_name: "repo".to_owned(),
        project_root: repo.to_path_buf(),
        default_branch: "main".to_owned(),
        workflow: WorkflowDef {
            id: "notify".to_owned(),
            name: "Notify".to_owned(),
            description: String::new(),
            draft: false,
            inputs: BTreeMap::new(),
            nodes,
            max_concurrent_subagents: None,
            origin: DefinitionOrigin::BuiltIn,
            has_triggers: false,
            max_parallel_steps: None,
        },
        catalog: BrukCatalog::builtin_only(),
        inputs: BTreeMap::new(),
        pull_request: None,
        checkout_retry: Default::default(),
        work_key: Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("github"),
            factory_types::WorkKind::Issue,
            12,
        )),
        issue_key: None,
        issue_source: None,
        secret_resolver: None,
        default_provider: AgentProviderId::from_static("claude"),
        default_sandbox: ProjectSandboxMode::WorkspaceWrite,
        model_override: None,
        use_isolated_worktrees: false,
        branch_prefix: "agent/".to_owned(),
        project_env: BTreeMap::new(),
        command_path: factory_types::CommandPath::Bruk,
        ssh_auth_sock: None,
        runtime_root: Some(runtime_root),
        // A step type needs no agent added.
        agent_modules: AgentModules::new(ModuleHostSlot::running(Arc::clone(host)), []),
        sandbox_network: SandboxNetworkPolicy::default(),
        access: RunAccess::new(),
        resume: None,
        subagents: crate::SubagentSettings::default(),
        step_timeout: None,
        test_hooks: crate::TestHooks::default(),
        parallel_steps: 4,
        keep_failed_lane_copies: false,
    }
}

fn run_with(
    req: WorkflowRunRequest,
    mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> Vec<RunnerEvent> {
    let (control, rx) = spawn_workflow_run(req);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("the run didn't finish within 60s: {events:#?}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, RunnerEvent::RunFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn finished(events: &[RunnerEvent]) -> (RunExecutionState, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished { status, error, .. } => Some((*status, error.clone())),
            _ => None,
        })
        .unwrap()
}

fn step_finished(events: &[RunnerEvent], step: usize) -> (RunStepStatus, String) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepFinished {
                step_index,
                status,
                output_preview,
                ..
            } if *step_index == step => Some((*status, output_preview.clone())),
            _ => None,
        })
        .unwrap()
}

fn tool_calls(
    events: &[RunnerEvent],
    step: usize,
) -> Vec<(String, String, ToolStatusTone, Vec<String>)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                step_index,
                entry:
                    StepTranscriptEntry::ToolCall {
                        target,
                        status_text,
                        status_tone,
                        output_lines,
                        ..
                    },
                ..
            } if *step_index == step => Some((
                target.clone(),
                status_text.clone(),
                *status_tone,
                output_lines
                    .iter()
                    .map(|line| match &line.badge {
                        Some(badge) => format!("{badge} {}", line.text),
                        None => line.text.clone(),
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_module_step_runs_through_its_module_and_its_outputs_reach_the_steps_after_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::Post);
    let mut req = request(
        &repo,
        vec![
            post_step(
                "notify",
                json!({ "channel": "#builds", "message": "Working on {{ inputs.prompt }}" }),
            ),
            shell_with_env(
                "echo",
                "printf '%s|%s|%s' \"$ID\" \"$OUT\" \"$CODE\"",
                &[
                    ("ID", "{{ steps.notify.message_id }}"),
                    ("OUT", "{{ steps.notify.output }}"),
                    ("CODE", "{{ steps.notify.exit_code }}"),
                ],
            ),
        ],
        temp.path().join("rt"),
        &host,
    );
    req.inputs
        .insert("prompt".to_owned(), "the login page".to_owned());

    let events = run_with(req, |_, _| {});

    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    let requests = lock(&post.requests).clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].step_id, "notify");
    assert_eq!(requests[0].run_id, "run-steps");
    assert_eq!(requests[0].issue_number, Some(12));
    assert_eq!(requests[0].project_id, Some(7));
    assert_eq!(requests[0].working_dir, repo);
    assert_eq!(
        requests[0].text_input("message"),
        Some("Working on the login page")
    );

    let planned = events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunStarted { steps, .. } => Some(steps.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(planned[0].actor_badge, "Module · acme.chat/post");
    // The step's id and kind go with it, for the step inspector's module panels.
    assert_eq!(planned[0].step_id, "notify");
    assert_eq!(planned[0].step_kind, "acme.chat/post");
    // Announced again once the host said what the step type is.
    let announced: Vec<(String, String)> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStarted {
                step_index: 0,
                agent_info,
                ..
            } => Some((agent_info.agent_name.clone(), agent_info.provider.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        announced.last().unwrap(),
        &("Post update".to_owned(), "Chat module".to_owned())
    );
    assert_eq!(
        tool_calls(&events, 0),
        [(
            "acme.chat/post".to_owned(),
            "done".to_owned(),
            ToolStatusTone::Success,
            vec![
                "Posting to #builds".to_owned(),
                "WARN The channel is muted".to_owned()
            ],
        )]
    );
    assert_eq!(
        step_finished(&events, 0),
        (RunStepStatus::Done, "Posted to #builds".to_owned())
    );
    assert_eq!(
        step_finished(&events, 1),
        (RunStepStatus::Done, "m-1|Posted to #builds|0".to_owned())
    );
}

#[test]
fn the_runs_secrets_never_leave_a_module_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::LeakKey);
    let (_store, resolver) = crate::tests::api_key_resolver(API_KEY);
    let mut req = request(
        &repo,
        vec![
            post_step("leak", json!({ "channel": "#builds" })),
            shell_with_env(
                "echo",
                "printf '%s' \"$ID\"",
                &[("ID", "{{ steps.leak.message_id }}")],
            ),
        ],
        temp.path().join("rt"),
        &host,
    );
    // The project the resolver's secret belongs to.
    req.project_id = 1;
    req.secret_resolver = Some(resolver);

    let events = run_with(req, |_, _| {});

    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    // The module could read the secret from the step's environment...
    assert_eq!(lock(&post.requests).len(), 1);
    // ...but nothing it reported shows it: not its log, its summary, nor the output a later step
    // read.
    let shown = format!("{events:?}");
    assert!(!shown.contains(API_KEY), "{shown}");
    assert_eq!(step_finished(&events, 0).1, "Posted with [secret:API_KEY]");
    assert_eq!(tool_calls(&events, 0)[0].3, ["using [secret:API_KEY]"]);
    assert_eq!(step_finished(&events, 1).1, "id-[secret:API_KEY]");
}

#[test]
fn a_failed_module_step_fails_the_run_unless_a_loop_around_it_decides() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::Fail);
    let events = run_with(
        request(
            &repo,
            vec![post_step("notify", json!({ "channel": "#builds" }))],
            temp.path().join("rt"),
            &host,
        ),
        |_, _| {},
    );
    assert_eq!(
        finished(&events),
        (
            RunExecutionState::Failed,
            Some("step 'Notify' failed: Channel archived".to_owned())
        )
    );
    assert_eq!(
        step_finished(&events, 0),
        (RunStepStatus::Failed, "Channel archived".to_owned())
    );
    assert_eq!(tool_calls(&events, 0)[0].1, "failed");

    // In a loop, the exit conditions judge it, with the step's exit code, and out of attempts the
    // run goes on, as the loop's `on_failure:` says.
    let repeat = WorkflowNodeDef::Loop(LoopNodeDef {
        id: "again".to_owned(),
        name: "Again".to_owned(),
        repeat: LoopRepeatMode::UntilCheckPasses,
        max_attempts: 2,
        wait_between: LoopWaitBetween::None,
        pass_previous_outputs: false,
        discard_file_changes: false,
        stop_conditions: CaseWhen::default(),
        exit_conditions: vec![ConditionDef {
            step: "notify".to_owned(),
            field: ExitField::ExitCode,
            operator: ExitOperator::Equals,
            expected: "0".to_owned(),
        }],
        steps: vec![post_step("notify", json!({ "channel": "#builds" }))],
        on_failure: Some(FailureHandlerDef {
            steps: Vec::new(),
            then: Some(HandlerThen::Continue),
        }),
    });
    lock(&post.requests).clear();
    let events = run_with(
        request(&repo, vec![repeat], temp.path().join("rt2"), &host),
        |_, _| {},
    );
    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    let attempts: Vec<Option<u32>> = lock(&post.requests).iter().map(|r| r.attempt).collect();
    assert_eq!(attempts, [Some(1), Some(2)]);
}

#[test]
fn a_module_step_that_cannot_run_fails_saying_why() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let settings = Arc::new(MemorySettings::new());
    let (host, post) = chat_host_with(temp.path(), Behaviour::Post, settings.clone());

    let error = |nodes: Vec<WorkflowNodeDef>, rt: &str| {
        let events = run_with(
            request(&repo, nodes, temp.path().join(rt), &host),
            |_, _| {},
        );
        let (status, error) = finished(&events);
        assert_eq!(status, RunExecutionState::Failed);
        assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
        error.unwrap()
    };

    assert_eq!(
        error(vec![post_step("notify", json!({ "message": "hi" }))], "rt1"),
        "step 'Notify' failed: the inputs of this Post update step don't fit it: channel is required"
    );
    assert_eq!(
        error(
            vec![module_step("notify", "acme.nope/post", json!({}))],
            "rt2"
        ),
        "step 'Notify' failed: No module provides the step type `acme.nope/post`. Install or turn on the module it comes from, or remove the step."
    );
    host.set_module_enabled("acme.chat", false).unwrap();
    assert!(
        settings
            .disabled_modules()
            .unwrap()
            .contains(&ModuleId::from_static("acme.chat"))
    );
    assert_eq!(
        error(vec![post_step("notify", json!({ "channel": "#a" }))], "rt3"),
        "step 'Notify' failed: This step runs through the Chat module, which is turned off. Turn it on in Settings \u{203a} Modules."
    );
    assert!(lock(&post.requests).is_empty());
}

#[test]
fn stopping_a_run_stops_its_module_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _post) = chat_host(temp.path(), Behaviour::WaitForStop);
    let events = run_with(
        request(
            &repo,
            vec![post_step("notify", json!({ "channel": "#builds" }))],
            temp.path().join("rt"),
            &host,
        ),
        |control, event| {
            if let RunnerEvent::StepStarted { agent_info, .. } = event
                && agent_info.provider == "Chat module"
            {
                control.stop();
            }
        },
    );
    assert_eq!(finished(&events).0, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
}

/// What each finished step used: its tokens, cost and whether that cost is an estimate.
fn step_usage(events: &[RunnerEvent]) -> Vec<(usize, u64, u64, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepFinished {
                step_index,
                tokens_used,
                cost_micros,
                cost_is_estimate,
                ..
            } => Some((*step_index, *tokens_used, *cost_micros, *cost_is_estimate)),
            _ => None,
        })
        .collect()
}

/// What the run used, as its end says: its tokens, what its steps reported costing, and whether
/// that covers only some of them.
fn run_totals(events: &[RunnerEvent]) -> (u64, u64, bool) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished {
                total_tokens,
                total_cost_micros,
                cost_unreported,
                ..
            } => Some((*total_tokens, *total_cost_micros, *cost_unreported)),
            _ => None,
        })
        .unwrap()
}

/// Whether each finished step used tokens it reported no cost for.
fn steps_cost_unreported(events: &[RunnerEvent]) -> Vec<bool> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepFinished {
                cost_unreported, ..
            } => Some(*cost_unreported),
            _ => None,
        })
        .collect()
}

/// A module step that reports what it cost, as OpenRouter's does, adds that to the run's cost,
/// and the run carries on whatever it comes to.
#[test]
fn what_a_module_step_reported_costing_counts_toward_the_run() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _post) = chat_host(temp.path(), Behaviour::Paid);
    let req = request(
        &repo,
        vec![
            post_step("one", json!({ "channel": "#a" })),
            post_step("two", json!({ "channel": "#a" })),
            post_step("three", json!({ "channel": "#a" })),
        ],
        temp.path().join("rt"),
        &host,
    );

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
    });

    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(
        step_usage(&events),
        [
            (0, 1_100, 3_000_000, false),
            (1, 1_100, 3_000_000, false),
            (2, 1_100, 3_000_000, false),
        ]
    );
    assert_eq!(steps_cost_unreported(&events), [false, false, false]);
    assert_eq!(run_totals(&events), (3_300, 9_000_000, false));
    assert_eq!(view.usage.cost_label(), "Cost $9.00");
}

/// Bruk keeps no price list: a module step that reports tokens without what they cost adds its
/// tokens and nothing to the run's cost, which then says it covers only the steps that reported
/// one.
#[test]
fn a_module_step_reported_only_in_tokens_counts_them_and_no_cost() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _post) = chat_host(temp.path(), Behaviour::TokensOnly);
    let req = request(
        &repo,
        vec![post_step("ask", json!({ "channel": "#a" }))],
        temp.path().join("rt"),
        &host,
    );

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
    });

    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(step_usage(&events), [(0, 1_100, 0, false)]);
    assert_eq!(steps_cost_unreported(&events), [true]);
    assert_eq!(run_totals(&events), (1_100, 0, true));
    assert_eq!(view.usage.cost_label(), "No cost reported");
    let notices: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                step_index: 0,
                entry: StepTranscriptEntry::Notice { message },
                ..
            } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !notices.iter().any(|notice| notice.contains("cost")),
        "{notices:?}"
    );
}

#[test]
fn chart_dispatches_typed_module_inputs_and_delivers_the_public_result_once() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::Post);
    let req = request(&repo, vec![], temp.path().join("rt"), &host);
    let mut registry = factory_workflows::registry::Registry::default();
    registry
        .module(
            ModuleId::from_static("acme.chat"),
            &post.descriptor(),
            &[Capability::AgentEnvironment],
        )
        .unwrap();
    let run = crate::chart::tests::run(
        req,
        registry,
        r#"
id: test
initial: task
states:
  task:
    invoke:
      id: notify
      src: module/acme.chat/post
      input: {channel: builds}
      onDone: {target: receipt}
  receipt:
    invoke:
      id: record
      src: bruk.shell
      input: {command: 'echo "$RECEIPT" > receipt', env: {RECEIPT: "{{ steps.notify.message_id }}"}}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    assert_eq!(
        run.execution.status(),
        factory_workflows::machine::Status::Done,
        "{:?}",
        run.execution.error()
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("receipt")).unwrap(),
        "m-1\n"
    );
    assert_eq!(lock(&post.requests).len(), 1);
    assert!(lock(&post.requests)[0].operation_id.is_some());
}
