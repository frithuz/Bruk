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
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_modules::{
    MemorySettings, ModuleHost, ModuleHostConfig, ModuleHostSlot, SettingsBackend,
};
use factory_types::ProjectSandboxMode;
use factory_workflows::{
    definitions::{BrukCatalog, DefinitionOrigin, WorkflowDef},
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
    Interrupted {
        never_executed: bool,
    },
    Fail,
    LeakKey,
    LongLog,
    ProviderError,
    WaitForStop,
    /// Answers having used 1,100 tokens of `acme/swift-1`, billed at $3.00.
    Paid,
    /// Answers having used 1,100 tokens of `acme/swift-1` without saying what they cost.
    TokensOnly,
}

struct FakePost {
    pause_after_write: Mutex<Option<RunControlHandle>>,
    behaviour: Mutex<Behaviour>,
    requests: Mutex<Vec<StepExecRequest>>,
}

impl OperationVerifier for FakePost {
    fn lookup(&self, id: OperationId, _: &CancelToken) -> Result<Option<Evidence>, ModuleError> {
        // Only the operation rejected before posting has affirmative proof.
        Ok(lock(&self.requests)
            .iter()
            .find(|req| req.step_id == "lost" && req.operation_id == Some(id))
            .map(|_| Evidence::new(id, Verification::NeverExecuted)))
    }
}

impl WorkflowStepHandler for FakePost {
    fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
        matches!(
            *lock(&self.behaviour),
            Behaviour::Interrupted {
                never_executed: true
            }
        )
        .then_some(self)
    }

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
            Behaviour::Interrupted { .. } if request.step_id == "lost" => {
                if let Some(control) = lock(&self.pause_after_write).take() {
                    std::fs::write(request.working_dir.join("sent"), "posted").unwrap();
                    control.pause();
                }
                Err(ModuleError::Interrupted)
            }
            Behaviour::Post | Behaviour::Interrupted { .. } => {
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
            Behaviour::ProviderError => {
                let env = ctx.environment().agent_env(&request.env_token)?;
                let key = env.get("API_KEY").unwrap();
                let message = request.text_input("message").unwrap();
                Err(ModuleError::invalid_input(format!(
                    "Private diagnostic body {message} from {key}"
                )))
            }
            Behaviour::LongLog => {
                log.info(&API_KEY[..10]);
                log.warning(&API_KEY[10..]);
                for i in 0..245 {
                    log.info(&format!("entry {i}"));
                }
                log.info(&"z".repeat(200_000));
                log.error("end of log");
                Ok(StepExecOutcome::succeeded("complete").with_output("message_id", "saved"))
            }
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
        pause_after_write: Mutex::default(),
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

type State = (String, serde_json::Value);

fn post_step(id: &str, next: &str, input: serde_json::Value) -> State {
    (
        id.into(),
        json!({"meta":{"bruk":{"name":"Notify"}},"invoke":{
            "id":id,"src":"module/acme.chat/post","input":input,"onDone":{"target":next}
        }}),
    )
}

fn shell_with_env(id: &str, next: &str, command: &str, env: &[(&str, &str)]) -> State {
    let env: BTreeMap<_, _> = env.iter().copied().collect();
    (
        id.into(),
        json!({"invoke":{"id":id,"src":"bruk.shell","input":{"command":command,"env":env},"onDone":{"target":next}}}),
    )
}

fn request(
    repo: &Path,
    states: Vec<State>,
    runtime_root: PathBuf,
    host: &Arc<ModuleHost>,
) -> WorkflowRunRequest {
    let mut catalog = BrukCatalog::builtin_only();
    for step in host.step_types() {
        catalog
            .charts
            .registry
            .module(
                step.module_id,
                &step.descriptor,
                &[Capability::AgentEnvironment],
            )
            .unwrap();
    }
    let initial = states.first().map_or("done", |s| s.0.as_str()).to_owned();
    let mut states = serde_json::Value::Object(states.into_iter().collect());
    states["done"] = json!({"type":"final"});
    let source=json!({"id":"notify","meta":{"bruk":{"name":"Notify","inputs":{"prompt":{"type":"string"}}}},
        "initial":initial,"states":states,"context":{"round":0}}).to_string();
    let workflow =
        WorkflowDef::parse_yaml("notify", &source, DefinitionOrigin::BuiltIn, "notify.yaml")
            .unwrap();
    WorkflowRunRequest {
        run_id: "run-steps".to_owned(),
        run_number: 1,
        project_id: 7,
        project_name: "repo".to_owned(),
        project_root: repo.to_path_buf(),
        default_branch: "main".to_owned(),
        workflow,
        catalog,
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
        runtime_root,
        // A step type needs no agent added.
        agent_modules: AgentModules::new(ModuleHostSlot::running(Arc::clone(host)), []),
        sandbox_network: SandboxNetworkPolicy::default(),
        access: RunAccess::new(),
        resume: None,
        subagents: crate::SubagentSettings::default(),
        step_timeout: None,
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
            RunnerEvent::TranscriptReplaced {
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
                "echo",
                json!({ "channel": "#builds", "message": "Working on {{ inputs.prompt }}" }),
            ),
            shell_with_env(
                "echo",
                "done",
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

    // Rows are announced on actual entry, including repeat visits.
    assert!(events.iter().any(|event|matches!(event,RunnerEvent::StepStarted{
        step_id,actor_badge,node_path,..} if step_id=="notify" && actor_badge=="Module · acme.chat/post" && node_path.to_string()=="notify/notify")));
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
    crate::steps::tests::check_operation(&events, 0, "done", Some(0));
    crate::steps::tests::check_operation(&events, 1, "exit 0", Some(0));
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
            post_step("leak", "echo", json!({ "channel": "#builds" })),
            shell_with_env(
                "echo",
                "done",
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
fn system_logs_identify_a_module_failure_without_copying_the_transcript() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _) = chat_host(temp.path(), Behaviour::ProviderError);
    let (_store, resolver) = crate::tests::api_key_resolver(API_KEY);
    let mut notify = post_step(
        "notify",
        "done",
        json!({"channel":"#builds", "message":"{{ inputs.prompt }}"}),
    );
    notify.1["meta"]["bruk"]["name"] = json!("Private display title");
    let mut req = request(
        &repo,
        vec![
            shell_with_env("prepare", "notify", "printf 'Private shell command'", &[]),
            notify,
        ],
        temp.path().join("rt"),
        &host,
    );
    req.run_id = "run-log-test".into();
    req.project_id = 1;
    req.secret_resolver = Some(resolver);
    req.inputs
        .insert("prompt".into(), "Private module prompt".into());

    let mut events = vec![];
    let logs = crate::chart::tests::capture_logs(|| {
        events = run_with(req, |_, _| {});
    });
    assert_eq!(finished(&events).0, RunExecutionState::Failed);
    let transcript = format!("{events:?}");
    assert!(
        transcript.contains("Private diagnostic body Private module prompt from [secret:API_KEY]")
    );
    assert!(!transcript.contains(API_KEY));
    assert!(logs.iter().any(|(level, line)| {
        *level == log::Level::Warn
            && line.contains("step.failed module=acme.chat")
            && line.contains("run_id=run-log-test invoke_id=notify code=invalid_input")
    }));
    assert!(logs.iter().any(|(level, line)| {
        *level == log::Level::Info
            && line.contains("workflow.step.shell_finished run_id=run-log-test")
            && line.contains("invoke_id=prepare")
    }));
    for sensitive in [
        API_KEY,
        "Private module prompt",
        "Private shell command",
        "Private diagnostic body",
        "Private display title",
    ] {
        assert!(!logs.iter().any(|(_, text)| text.contains(sensitive)));
    }
}

#[test]
fn the_same_failed_module_result_can_fail_or_repeat_by_guard() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::Fail);
    let events = run_with(
        request(
            &repo,
            vec![
                crate::machine_tests::fixtures::guarded(
                    post_step("notify", "done", json!({"channel":"#builds"})),
                    json!([{"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"done"},{"target":"failed"}]),
                ),
                crate::machine_tests::fixtures::failure(
                    "failed",
                    "step 'Notify' failed: {{ steps.notify.output }}",
                ),
            ],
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
        (RunStepStatus::Done, "Channel archived".to_owned())
    );
    assert_eq!(tool_calls(&events, 0)[0].1, "failed");
    crate::steps::tests::check_operation(&events, 0, "failed", Some(1));

    let repeat = (
        "again".into(),
        json!({
        "entry":[{"type":"bruk.increment","params":{"field":"round"}}],
        "invoke":{"id":"notify","src":"module/acme.chat/post","input":{"channel":"#builds"},
            "onDone":[
                {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"done"},
                {"guard":{"type":"bruk.attempts_left","params":{"field":"round","limit":2}},"target":"again","reenter":true},
                {"target":"done"}]}}),
    );
    lock(&post.requests).clear();
    let events = run_with(
        request(&repo, vec![repeat], temp.path().join("rt2"), &host),
        |_, _| {},
    );
    assert_eq!(finished(&events).0, RunExecutionState::Succeeded);
    let requests = lock(&post.requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(
        [requests[0].attempt, requests[1].attempt],
        [Some(1), Some(2)]
    );
    assert!(requests[0].operation_id.is_some());
    assert_ne!(requests[0].operation_id, requests[1].operation_id);
}

#[test]
fn a_module_step_that_cannot_run_fails_saying_why() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let settings = Arc::new(MemorySettings::new());
    let (host, post) = chat_host_with(temp.path(), Behaviour::Post, settings.clone());

    // Invalid bindings are rejected at load, before any provider can run.
    let error = |state: State| {
        let req = request(&repo, vec![state], temp.path().join("invalid"), &host);
        req.catalog
            .charts
            .registry
            .compile(&req.workflow.document().unwrap())
            .err()
            .unwrap()
            .to_string()
    };
    assert!(error(post_step("notify", "done", json!({"message":"hi"}))).contains("channel"));
    let mut missing = post_step("notify", "done", json!({}));
    missing.1["invoke"]["src"] = json!("module/acme.nope/post");
    assert!(error(missing).contains("acme.nope/post"));
    host.set_module_enabled("acme.chat", false).unwrap();
    assert!(
        settings
            .disabled_modules()
            .unwrap()
            .contains(&ModuleId::from_static("acme.chat"))
    );
    assert!(error(post_step("notify", "done", json!({"channel":"#a"}))).contains("acme.chat/post"));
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
            vec![post_step("notify", "done", json!({ "channel": "#builds" }))],
            temp.path().join("rt"),
            &host,
        ),
        |control, event| {
            if let RunnerEvent::TranscriptAppended { entry, .. } = event
                && entry.running()
            {
                control.stop();
            }
        },
    );
    assert_eq!(finished(&events).0, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
    crate::steps::tests::check_operation(&events, 0, "stopped", None);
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
            post_step("one", "two", json!({ "channel": "#a" })),
            post_step("two", "three", json!({ "channel": "#a" })),
            post_step("three", "done", json!({ "channel": "#a" })),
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
        vec![post_step("ask", "done", json!({ "channel": "#a" }))],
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
                entry: StepTranscriptEntry::Notice { message, .. },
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
      onDone:
        - guard: {type: bruk.when, params: {expr: "steps.notify.message_id == 'wrong'"}}
          target: invalid
        - guard: {type: bruk.when, params: {expr: "steps.notify.message_id == 'm-1'"}}
          target: receipt
        - target: invalid
  invalid:
    invoke: {id: reject, src: bruk.fail, input: {message: Unexpected receipt}}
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

#[test]
fn recovering_a_writing_module_lane_never_replays_its_finished_sibling() {
    use crate::{
        chart::{self, Launch, tests::Memory},
        recovery::Providers,
    };
    use factory_workflow_runtime::journal::Phase;

    let lane = |id: &str| {
        let (_, post) = post_step(id, "end", json!({"channel":id}));
        json!({"initial":"send","states":{"send":post,"end":{"type":"final"}}})
    };
    for never_executed in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let (host, post) = chat_host(temp.path(), Behaviour::Interrupted { never_executed });
        let parallel = json!({
            "type":"parallel",
            "states":{"one":lane("lost"),"two":lane("saved")},
            "onDone":{"target":"done"}
        });
        let req = request(
            &repo,
            vec![("notify".into(), parallel)],
            temp.path().join("rt"),
            &host,
        );
        let events = run_with(req.clone(), |_, _| {});
        assert_eq!(
            finished(&events).0,
            RunExecutionState::Interrupted,
            "{events:?}"
        );
        let mut journal = chart::standalone_journal(&req).unwrap();
        assert_eq!(journal.phase(), Phase::Interrupted);
        assert_eq!(journal.issued().len(), 1);
        let original = journal.issued()[0].operation_id();
        let first = lock(&post.requests).clone();
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].working_dir, first[1].working_dir);
        let lost = first.iter().find(|r| r.step_id == "lost").unwrap();
        assert_eq!(lost.operation_id, Some(original));

        let store = Arc::new(Memory::default());
        let cancel = CancelToken::new();
        let access = Providers {
            request: &req,
            cancel: &cancel,
        };
        let registry = &req.catalog.charts.registry;
        assert!(
            journal
                .confirm_retry(original, registry, &access, &*store)
                .is_err()
        );
        journal.recover(registry, &access, &*store).unwrap();
        if never_executed {
            assert_eq!(
                journal.issued()[0].evidence().unwrap().outcome,
                Verification::NeverExecuted
            );
        } else {
            assert_eq!(
                journal.issued()[0].evidence().unwrap().outcome,
                Verification::Unknown
            );
            assert!(journal.continue_run(registry, &access, &*store).is_err());
            journal
                .confirm_retry(original, registry, &access, &*store)
                .unwrap();
        }
        journal.continue_run(registry, &access, &*store).unwrap();
        assert_eq!(lock(&post.requests).len(), 2);
        *lock(&post.behaviour) = Behaviour::Post;
        let launch = Launch {
            frozen: journal.checkpoint().frozen().clone(),
            registry: registry.clone(),
            journal: Some(journal),
            store,
            task: req.workflow.name.clone(),
            input_keys: vec![],
        };
        let (_, events) = chart::spawn(req, launch);
        let events = events.into_iter().collect::<Vec<_>>();
        assert_eq!(
            finished(&events).0,
            RunExecutionState::Succeeded,
            "{events:?}"
        );
        let requests = lock(&post.requests);
        assert_eq!(requests.len(), 3);
        let retry = &requests[2];
        assert_eq!(retry.step_id, "lost");
        assert_eq!(retry.working_dir, lost.working_dir);
        assert_eq!(retry.operation_id.unwrap() == original, never_executed);
        assert_eq!(retry.attempt, Some(if never_executed { 1 } else { 2 }));
    }
}

#[test]
fn pausing_after_a_write_with_a_lost_reply_requires_an_explicit_retry() {
    use crate::chart::{self, tests::Memory};
    use crate::recovery::Providers;
    use factory_workflow_runtime::journal::Phase;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(
        temp.path(),
        Behaviour::Interrupted {
            never_executed: false,
        },
    );
    let req = request(
        &repo,
        vec![post_step("lost", "done", json!({"channel":"lost"}))],
        temp.path().join("rt"),
        &host,
    );
    let control = RunControlHandle::new();
    *lock(&post.pause_after_write) = Some(control.clone());
    let (_, rx) = chart::standalone(req.clone(), control);
    let events = rx.into_iter().collect::<Vec<_>>();
    assert_eq!(
        finished(&events).0,
        RunExecutionState::Interrupted,
        "{events:?}"
    );
    assert!(lock(&post.requests)[0].working_dir.join("sent").exists());
    let mut journal = chart::standalone_journal(&req).unwrap();
    assert_eq!(journal.phase(), Phase::Interrupted);
    let operation = journal.issued()[0].operation_id();
    let store = Memory::default();
    let cancel = CancelToken::new();
    let access = Providers {
        request: &req,
        cancel: &cancel,
    };
    let registry = &req.catalog.charts.registry;
    journal.recover(registry, &access, &store).unwrap();
    assert!(journal.continue_run(registry, &access, &store).is_err());
    assert_eq!(lock(&post.requests).len(), 1);
    journal
        .confirm_retry(operation, registry, &access, &store)
        .unwrap();
    assert_eq!(lock(&post.requests).len(), 1);
}

#[path = "../tests/support/output.rs"]
mod output;

#[test]
fn reopen_complete_module_and_shell_results_after_a_long_command() {
    round_trip(None);
}

#[test]
fn failed_module_log_writes_pause_and_resume_once() {
    use factory_workflows::output::Failure;
    for error in [Failure::DiskFull, Failure::Unavailable] {
        round_trip(Some(error));
    }
}

fn round_trip(error: Option<factory_workflows::output::Failure>) {
    use factory_storage::{JournalStore, PersistedWorkflowRun, ProjectDatabase};
    use factory_workflows::output::{State, Stream};
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, post) = chat_host(temp.path(), Behaviour::LongLog);
    let path = temp.path().join("profile.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("repo", repo.to_str().unwrap(), "main", "")
        .unwrap();
    assert_eq!(project.id, 1);
    let mut req = request(
        &repo,
        vec![
            post_step("log", "large", json!({"channel":"#work"})),
            shell_with_env(
                "large",
                "last",
                r#"printf '%s\r\n\n' "$RECEIPT"
cat payload
printf '\r\n%s' "$API_KEY"
printf 'failed\r\n\nlast' >&2
exit 9"#,
                &[("RECEIPT", "{{ steps.log.message_id }}")],
            ),
            shell_with_env("last", "done", "printf done; printf error >&2", &[]),
        ],
        temp.path().join("rt"),
        &host,
    );
    let block = "北".repeat(if error.is_none() { 3_500_000 } else { 100 });
    let data = format!("{block}middle{block}");
    fs::write(repo.join("payload"), &data).unwrap();
    let (_store, resolver) = crate::tests::api_key_resolver(API_KEY);
    req.secret_resolver = Some(resolver);
    req.project_id = project.id;
    let run = req.run_id.clone();
    let saved = PersistedWorkflowRun {
        id: run.clone(),
        project_id: project.id,
        project_name: "repo".into(),
        workflow_id: "notify".into(),
        workflow_name: "Notify".into(),
        run_number: 1,
        status: RunExecutionState::Running,
        provider: "agent".into(),
        work_key: req.work_key.clone(),
        branch_name: "main".into(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: String::new(),
        view: WorkflowRunViewData::empty("repo", "Notify"),
        started_at: 1,
        finished_at: None,
    };
    let fault = Arc::new(output::Fault {
        folder: temp.path().into(),
        stream: Stream::Log,
        starts: 'z',
        error,
        writes: Default::default(),
    });
    let store = Arc::new(output::Device {
        journal: JournalStore::new(Arc::new(Mutex::new(db)), project.id).with_initial(saved),
        fault: fault.clone(),
    });
    let launch = |journal| crate::chart::Launch {
        frozen: req.catalog.charts.freeze_document(&req.workflow).unwrap(),
        registry: req.catalog.charts.registry.clone(),
        journal,
        store: store.clone(),
        task: "notify".into(),
        input_keys: vec![],
    };
    let started = Instant::now();
    let (_control, mut rx) = crate::chart::spawn(req.clone(), launch(None));
    let mut paused = false;
    let mut calls = vec![];
    loop {
        let event = rx.recv_timeout(Duration::from_secs(120)).unwrap();
        match event {
            RunnerEvent::TranscriptReplaced {
                entry:
                    StepTranscriptEntry::ToolCall {
                        record: Some(record),
                        output_lines,
                        ..
                    },
                ..
            } => {
                assert!(output_lines.len() <= 120);
                assert!(
                    output_lines
                        .iter()
                        .all(|line| line.text.len() <= 1024 && !line.text.contains(&API_KEY[..10]))
                );
                calls.push(*record);
            }
            RunnerEvent::RunFinished {
                status: RunExecutionState::Paused,
                ..
            } => {
                assert!(!paused);
                paused = true;
                let db = ProjectDatabase::open(&path).unwrap();
                let journal = db.workflow_journal(project.id, &run).unwrap().unwrap();
                assert_eq!(
                    Some(journal.checkpoint().host().storage.unwrap().reason),
                    error
                );
                assert_eq!(
                    db.tool_output(project.id, &run, calls[0].id, None).state,
                    State::Incomplete
                );
                rx = crate::chart::spawn(req.clone(), launch(Some(journal))).1;
            }
            RunnerEvent::RunFinished {
                status, summary, ..
            } => {
                assert_eq!(status, RunExecutionState::Succeeded, "{summary}");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(paused, error.is_some());
    assert_eq!(lock(&post.requests).len(), 1);
    let writes = fault.writes.load(std::sync::atomic::Ordering::SeqCst);
    assert!(writes >= 3);
    if error.is_none() {
        assert!(started.elapsed() >= Duration::from_millis(25 * writes as u64));
    }
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1].exit_code, Some(9));
    let db = ProjectDatabase::open(&path).unwrap();
    let read = |i: usize| {
        let mut cursor = None;
        let mut fields = BTreeMap::<Stream, String>::new();
        loop {
            let page = db.tool_output(project.id, &run, calls[i].id, cursor);
            assert_eq!(page.state, State::Complete);
            for part in page.parts {
                assert!(!part.text.contains(&API_KEY[..10]));
                fields.entry(part.stream).or_default().push_str(&part.text);
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        fields
    };
    let module = read(0);
    let mut log = String::from("Info  [secret:API_KEY]\nWarning  \n");
    for i in 0..245 {
        log.push_str(&format!("Info  entry {i}\n"));
    }
    log.push_str(&format!("Info  {}\n", "z".repeat(200_000)));
    log.push_str("Error  end of log\n");
    assert_eq!(module[&Stream::Log], log);
    assert_eq!(module[&Stream::Summary], "complete");
    assert_eq!(module[&Stream::Values], "message_id = saved\n");
    let large = read(1);
    assert_eq!(large[&Stream::Stderr], "failed\r\n\nlast");
    assert!(large[&Stream::Stdout] == format!("saved\r\n\n{data}\r\n[secret:API_KEY]"));
    let last = read(2);
    assert_eq!(last[&Stream::Stdout], "done");
    assert_eq!(last[&Stream::Stderr], "error");
    let mut record = db.get_workflow_run_by_id(&run).unwrap().unwrap();
    record.status = RunExecutionState::Succeeded;
    record.finished_at = Some(2);
    db.save_workflow_run(&record).unwrap();
    assert_eq!(db.sweep_tool_output(2 + 30 * 86400).unwrap(), 3);
    for call in calls {
        assert_eq!(
            db.tool_output(project.id, &run, call.id, None).state,
            State::Expired { days: 30 }
        );
    }
}
