//! Chat turns through an agent module, end to end with a fake module in a real module host.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use factory_config::{SandboxNetworkPolicy, SandboxRequestAnswer};
use factory_module_api::{
    AgentProviderId, CancelToken, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, McpServerState,
        PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest,
        PromptCapabilities, PromptContent, PromptOutcome, PromptRequest, SandboxMode,
        SessionStartRequest, StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCheck,
        ToolKind, UsageReport, UsageScope, WorkspaceSideEffects,
    },
};
use factory_modules::telemetry::{Capture, Grant, Operation, Outcome, Recording, SpanData};
use factory_modules::{
    AgentModules, FakeClock, ModuleHost, ModuleHostConfig, ModuleHostSlot, PermissionAnswer,
    PermissionPrompt, PromptSettled, STARTING_AGENTS, SubagentSettings,
};
use factory_types::ProjectSandboxMode;
use factory_workflows::definitions::{BRUK_CONFIG_DIR, BrukCatalog};

use crate::{
    ChatAttachment, ChatAttachmentUpload, ChatEntry, ChatEvent, ChatMcpStatus, ChatNoticeTone,
    ChatSession, ChatSessionStatus, ChatTokenBreakdown, ChatToolStatus, ChatTurnControl,
    ChatTurnRequest, ChatWorktree, ChatWorktreeSetup, execute_chat_turn_blocking,
    remove_chat_worktree, spawn_chat_turn,
};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Everything the fake agent was asked to do.
#[derive(Default)]
struct Recorded {
    starts: Mutex<Vec<SessionStartRequest>>,
    prompts: Mutex<Vec<PromptRequest>>,
    steered: Mutex<Vec<String>>,
    steered_cv: Condvar,
    decisions: Mutex<Vec<PermissionDecision>>,
    sessions: AtomicU32,
    cancels: AtomicU32,
    closes: AtomicU32,
    /// Lets a waiting turn finish.
    release: Mutex<bool>,
    released: Condvar,
    /// The host's clock, which its quiet timeouts read: it moves only when a test moves it on.
    clock: FakeClock,
    /// What the agent reports once its turn has answered, before its session closes, as Claude
    /// does when its own work after the turn costs something.
    after_answer: Mutex<Vec<AgentEvent>>,
}

impl Recorded {
    /// Lets the turn waiting for it finish ([`Turn::wait_for_release`]).
    fn release(&self) {
        *lock(&self.release) = true;
        self.released.notify_all();
    }

    fn is_released(&self) -> bool {
        *lock(&self.release)
    }

    fn start(&self) -> SessionStartRequest {
        let starts = lock(&self.starts);
        assert_eq!(starts.len(), 1, "one session per turn");
        starts[0].clone()
    }

    fn prompt_text(&self) -> String {
        lock(&self.prompts)
            .iter()
            .flat_map(|prompt| &prompt.content)
            .filter_map(|part| match part {
                PromptContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// What a fake turn can do.
struct Turn<'a> {
    callbacks: &'a dyn AgentSessionCallbacks,
    /// The prompt's token (Bruk's Stop).
    cancel: &'a CancelToken,
    /// Cancelled by `AgentSession::cancel`.
    session_cancel: &'a CancelToken,
    rec: &'a Recorded,
}

impl Turn<'_> {
    fn send(&self, event: AgentEvent) {
        self.callbacks.on_event(event);
    }

    /// Waits until the turn is stopped either way, and says whether it was.
    fn wait_for_stop(&self, limit: Duration) -> bool {
        let stopped = Arc::new((Mutex::new(false), Condvar::new()));
        let wake = || {
            let stopped = Arc::clone(&stopped);
            move || {
                *lock(&stopped.0) = true;
                stopped.1.notify_all();
            }
        };
        // Either token wakes the wait, for as long as it lasts.
        let _cancelled = self.cancel.on_cancel(wake());
        let _session_cancelled = self.session_cancel.on_cancel(wake());
        let (stopped, _) = stopped
            .1
            .wait_timeout_while(lock(&stopped.0), limit, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *stopped
    }

    fn wait_for_release(&self, limit: Duration) {
        drop(
            self.rec
                .released
                .wait_timeout_while(lock(&self.rec.release), limit, |released| !*released)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn wait_for_steering(&self, limit: Duration) -> Vec<String> {
        let steered = lock(&self.rec.steered);
        let (steered, _) = self
            .rec
            .steered_cv
            .wait_timeout_while(steered, limit, |steered| steered.is_empty())
            .unwrap();
        steered.clone()
    }
}

type Script = dyn Fn(&Turn<'_>) -> Result<PromptOutcome, AgentError> + Send + Sync;

/// Whether a session opens: `Some` is why it doesn't.
type OpenCheck = dyn Fn(&SessionStartRequest) -> Option<AgentError> + Send + Sync;

struct FakeClaude {
    capabilities: AgentCapabilities,
    side_effects: WorkspaceSideEffects,
    script: Arc<Script>,
    rec: Arc<Recorded>,
    open_check: Option<Arc<OpenCheck>>,
}

impl AgentProvider for FakeClaude {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("claude"), "Claude", "Cl")
            .with_capabilities(self.capabilities.clone())
            .with_side_effects(self.side_effects.clone())
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let n = self.rec.sessions.fetch_add(1, Ordering::SeqCst) + 1;
        let id = request
            .resume_session_id
            .clone()
            .unwrap_or_else(|| format!("fake-{n}"));
        let refused = self.open_check.as_ref().and_then(|check| check(&request));
        lock(&self.rec.starts).push(request);
        if let Some(err) = refused {
            return Err(err);
        }
        Ok(Arc::new(FakeSession {
            id,
            callbacks,
            script: Arc::clone(&self.script),
            rec: Arc::clone(&self.rec),
            cancelled: CancelToken::new(),
        }))
    }
}

struct FakeSession {
    id: String,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    script: Arc<Script>,
    rec: Arc<Recorded>,
    cancelled: CancelToken,
}

impl AgentSession for FakeSession {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        lock(&self.rec.prompts).push(request);
        (self.script)(&Turn {
            callbacks: self.callbacks.as_ref(),
            cancel,
            session_cancel: &self.cancelled,
            rec: &self.rec,
        })
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        lock(&self.rec.steered).push(note.to_owned());
        self.rec.steered_cv.notify_all();
        Ok(())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.rec.cancels.fetch_add(1, Ordering::SeqCst);
        self.cancelled.cancel();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        for event in std::mem::take(&mut *lock(&self.rec.after_answer)) {
            self.callbacks.on_event(event);
        }
        self.rec.closes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeModule {
    agent: Arc<FakeClaude>,
}

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("bruk.fake-claude"),
            "Fake Claude",
            "1.0.0",
        )
        .with_agent_provider(AgentProviderId::from_static("claude"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::clone(&self.agent) as Arc<dyn AgentProvider>]
    }
}

fn caps() -> AgentCapabilities {
    AgentCapabilities::new()
        .with_session_load(true)
        .with_cancel(true)
        // Claude runs its commands in a sandbox of its own.
        .with_command_sandbox(true)
        .with_enforced_read_only(true)
        .with_mcp_stdio(true)
        .with_context_window(true)
        .with_cost_reporting(true)
}

/// A module host with the fake Claude module, and what the fake was asked.
fn fake_host(
    dir: &Path,
    capabilities: AgentCapabilities,
    script: Arc<Script>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    fake_host_opening(dir, capabilities, script, None)
}

/// [`fake_host`], with sessions that don't open when `open_check` says why.
fn fake_host_opening(
    dir: &Path,
    capabilities: AgentCapabilities,
    script: Arc<Script>,
    open_check: Option<Arc<OpenCheck>>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    fake_host_leaving(
        dir,
        capabilities,
        WorkspaceSideEffects::default(),
        script,
        open_check,
    )
}

/// [`fake_host_opening`], with an agent that leaves `side_effects` where it works.
fn fake_host_leaving(
    dir: &Path,
    capabilities: AgentCapabilities,
    side_effects: WorkspaceSideEffects,
    script: Arc<Script>,
    open_check: Option<Arc<OpenCheck>>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    let rec = Arc::new(Recorded::default());
    let module = FakeModule {
        agent: Arc::new(FakeClaude {
            capabilities,
            side_effects,
            script,
            rec: Arc::clone(&rec),
            open_check,
        }),
    };
    let host = ModuleHost::start(
        ModuleHostConfig::new(dir.join("modules")).with_clock(rec.clock.clone()),
        vec![Arc::new(module)],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (Arc::new(host), rec)
}

/// A chat turn in `<temp>/repo`, run by `agent_modules`.
fn request(temp: &Path, agent_modules: AgentModules) -> ChatTurnRequest {
    let repo = temp.join("repo");
    fs::create_dir_all(&repo).unwrap();
    ChatTurnRequest {
        account: None,
        session_id: "chat-1".to_owned(),
        project_id: 7,
        provider: AgentProviderId::from_static("claude"),
        agent: None,
        model: None,
        reasoning_effort: None,
        sandbox: ProjectSandboxMode::WorkspaceWrite,
        resume_session_id: None,
        resume_via_module: false,
        prompt: "Explain the README".to_owned(),
        attachments: Vec::new(),
        working_dir: repo,
        worktree: None,
        runtime_dir: temp.join("chats").join("chat-1"),
        catalog: BrukCatalog::builtin_only(),
        project_model_override: None,
        project_env: BTreeMap::new(),
        command_path: factory_types::CommandPath::Bruk,
        secret_resolver: None,
        secrets_cache: None,
        agent_modules,
        chat_mcp_trust: Default::default(),
        mcp_left_out: Vec::new(),
        sandbox_network: SandboxNetworkPolicy::default(),
        subagents: SubagentSettings::default(),
        quiet_timeout: None,
        stop_times: None,
    }
}

fn modules(host: &Arc<ModuleHost>) -> AgentModules {
    AgentModules::new(
        ModuleHostSlot::running(Arc::clone(host)),
        [AgentProviderId::from_static("claude")],
    )
}

fn session() -> ChatSession {
    ChatSession::new(
        "chat-1",
        7,
        "repo",
        AgentProviderId::from_static("claude"),
        None,
        None,
        ProjectSandboxMode::WorkspaceWrite,
        100,
    )
}

/// Runs one turn on this thread and returns how it ended and its events.
fn run(request: &ChatTurnRequest) -> (ChatSessionStatus, Vec<ChatEvent>) {
    let (tx, rx) = mpsc::channel();
    let status = execute_chat_turn_blocking(request, &ChatTurnControl::new(), &tx);
    drop(tx);
    (status, rx.into_iter().collect())
}

/// A named pipe a script waits at, with `read _ < <path>`, until the test lets it go, rather than
/// looking for a file again and again. Dropped before it was opened, it lets go of a script still
/// waiting there, so a test that fails leaves none behind.
struct Gate {
    path: std::path::PathBuf,
    opened: std::cell::Cell<bool>,
}

impl Gate {
    fn new(path: std::path::PathBuf) -> Self {
        make_fifo(&path);
        Self {
            path,
            opened: std::cell::Cell::new(false),
        }
    }

    /// Lets the script waiting at the gate go, waiting for it to come to the gate first.
    fn open(&self) {
        self.opened.set(true);
        fs::write(&self.path, "\n").unwrap();
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        if self.opened.get() {
            return;
        }
        // Writing waits for a script to read, which one that never started or was stopped never
        // does: a thread of its own waits, for as long as the test process lasts.
        let path = self.path.clone();
        std::thread::spawn(move || {
            let _ = fs::write(path, "\n");
        });
    }
}

fn make_fifo(path: &Path) {
    let made = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", path.display());
}

/// Makes a named pipe at `path` and reads it on a thread of its own: what was written to it comes
/// once the script that opened it to write has closed it.
fn read_fifo_in_background(path: &Path) -> mpsc::Receiver<String> {
    make_fifo(path);
    let (sent, read) = mpsc::channel();
    let path = path.to_owned();
    std::thread::spawn(move || {
        let _ = sent.send(fs::read_to_string(path).unwrap_or_default());
    });
    read
}

/// Runs a turn on its own thread, calling `on_event` with each event as it arrives, and
/// returns the control (for the messages it was left with) and the events.
fn run_spawned(
    request: ChatTurnRequest,
    mut on_event: impl FnMut(&ChatTurnControl, &ChatEvent),
) -> (ChatTurnControl, Vec<ChatEvent>) {
    let (control, rx) = spawn_chat_turn(request);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("the turn didn't finish within 60s: {events:#?}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, ChatEvent::TurnFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    (control, events)
}

fn finished(events: &[ChatEvent]) -> (ChatSessionStatus, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            ChatEvent::TurnFinished { status, error } => Some((*status, error.clone())),
            _ => None,
        })
        .expect("the turn finished")
}

fn notices(events: &[ChatEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Notice { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn apply(chat: &mut ChatSession, events: &[ChatEvent]) {
    for event in events {
        chat.apply_event(event, 200);
    }
}

/// When the login shell's `PATH` can't be read, a chat turn says why before its agent starts, and
/// the agent gets Bruk's own; a `PATH` among the project's variables needs no login shell, so
/// nothing is said then (BRUK-225).
#[test]
fn a_chat_turn_says_when_the_login_shells_path_couldnt_be_read() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> =
        Arc::new(|_turn: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let mut request = request(temp.path(), modules(&host));
    request.command_path =
        factory_types::CommandPath::Given(Err(factory_types::child_process::LoginShellPathError {
            shell: "/bin/zsh".into(),
            reason: "it timed out after 10s".to_owned(),
        }));

    let (status, events) = run(&request);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(
        notices(&events),
        [format!(
            "Commands run with Bruk's own PATH ({}) because Bruk couldn't read PATH from the login shell `/bin/zsh`: it timed out after 10s",
            factory_types::child_process::bruk_path()
        )]
    );

    request
        .project_env
        .insert("PATH".to_owned(), "/project/bin:/usr/bin:/bin".to_owned());
    let (status, events) = run(&request);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(notices(&events).is_empty(), "{:?}", notices(&events));
}

/// A chat's session gets the login shell's `PATH` for its agent and the commands the agent runs,
/// and a `PATH` among the project's variables goes with the session's variables, which win over
/// it (BRUK-225).
#[test]
fn a_chat_session_gets_the_login_shells_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut request = request(temp.path(), AgentModules::none());
    let login = factory_types::ResolvedCommandPath::login_shell("/opt/homebrew/bin:/usr/bin:/bin");

    let session = crate::chat_module::session_environment(&request, &login, None);
    assert_eq!(session.path(), Some("/opt/homebrew/bin:/usr/bin:/bin"));
    let session = crate::chat_module::session_environment(
        &request,
        &factory_types::ResolvedCommandPath::default(),
        None,
    );
    assert_eq!(session.path(), None);

    request
        .project_env
        .insert("PATH".to_owned(), "/project/bin".to_owned());
    let session = crate::chat_module::session_environment(&request, &login, None);
    assert_eq!(
        session.plain_vars().get("PATH").map(String::as_str),
        Some("/project/bin")
    );
}

#[test]
fn a_chat_turn_runs_through_its_module_with_the_chats_context_and_policy() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::thought("Reading it first."));
        turn.send(AgentEvent::ThoughtBoundary);
        turn.send(AgentEvent::message("Let me "));
        turn.send(AgentEvent::message("look."));
        turn.send(AgentEvent::MessageBoundary);
        turn.send(AgentEvent::ToolCallStarted(
            ToolCall::new("t1", "README.md", ToolKind::Read)
                .with_raw_input(serde_json::json!({ "file_path": "README.md" })),
        ));
        turn.send(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("t1")
                .with_status(ToolCallStatus::Completed)
                .with_output_text("hello\n"),
        ));
        let decision = turn.callbacks.request_permission(
            PermissionRequest::new("t2", "Delete /etc/hosts", ToolKind::Delete)
                .with_option(PermissionOption::new(
                    "once",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "reject",
                    "Reject",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        lock(&turn.rec.decisions).push(decision);
        // Claude's usage_update: how full the window is.
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::SessionTotal)
                .with_context_used_tokens(1_500)
                .with_context_window_tokens(200_000),
        ));
        turn.send(AgentEvent::message("It says hello."));
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(100)
                .with_output_tokens(20)
                .with_reasoning_tokens(5)
                .with_cache_read_tokens(1_000)
                .with_cost_micros(12_345)
                .with_cost_is_estimate(true),
        ))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.agent = Some("reviewer".to_owned());
    req.model = Some("claude-opus".to_owned());
    req.reasoning_effort = Some("high".to_owned());
    req.sandbox = ProjectSandboxMode::WorkspaceWrite;
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");

    // One new session in the chat's working directory, with its agent, mode and instructions.
    let start = rec.start();
    assert_eq!(
        start.working_dir.canonicalize().unwrap(),
        req.working_dir.canonicalize().unwrap()
    );
    assert_eq!(start.sandbox_mode, SandboxMode::WorkspaceWrite);
    assert!(!start.is_isolated_worktree);
    assert!(start.include_repo_instructions);
    assert_eq!(start.resume_session_id, None);
    assert!(!start.replay_history);
    assert_eq!(start.model.as_deref(), Some("claude-opus"));
    assert_eq!(start.reasoning_effort.as_deref(), Some("high"));
    let instructions = start.system_instructions.as_deref().unwrap();
    assert!(instructions.contains("code review"), "{instructions}");
    assert_eq!(rec.prompt_text(), "Explain the README");
    assert_eq!(
        rec.closes.load(Ordering::SeqCst),
        1,
        "the session stays open"
    );

    // The host answered the delete from the chat's access mode, and said so.
    assert_eq!(
        *lock(&rec.decisions),
        [PermissionDecision::selected("reject")]
    );
    assert!(
        notices(&events)
            .iter()
            .any(|note| note.contains("Bruk refused") && note.contains("/etc/hosts")),
        "{events:#?}"
    );

    let mut chat = session();
    chat.push_user_message("Explain the README", 150);
    apply(&mut chat, &events);
    assert_eq!(chat.provider_session_id.as_deref(), Some("fake-1"));
    assert!(chat.provider_session_via_module);
    assert_eq!(chat.status, ChatSessionStatus::Idle);
    let kinds: Vec<&str> = chat
        .entries
        .iter()
        .map(|entry| match entry {
            ChatEntry::User { .. } => "user",
            ChatEntry::Reasoning { .. } => "reasoning",
            ChatEntry::Assistant { .. } => "assistant",
            ChatEntry::Tool { .. } => "tool",
            ChatEntry::Notice { .. } => "notice",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "reasoning",
            "assistant",
            "tool",
            "notice",
            "assistant"
        ]
    );
    assert_eq!(
        chat.entries[2],
        ChatEntry::Assistant {
            text: "Let me look.".to_owned(),
            streaming: false,
        }
    );
    let ChatEntry::Tool {
        verb,
        target,
        status,
        input,
        output,
        ..
    } = &chat.entries[3]
    else {
        panic!("{:?}", chat.entries[3]);
    };
    assert_eq!((verb.as_str(), target.as_str()), ("Read", "README.md"));
    assert_eq!(*status, ChatToolStatus::Succeeded);
    assert_eq!(input, "file_path: README.md");
    assert_eq!(output, "hello");
    assert_eq!(
        chat.entries[5],
        ChatEntry::Assistant {
            text: "It says hello.".to_owned(),
            streaming: false,
        }
    );

    // Tokens, cost and whether it's an estimate come from the turn's usage, the context window
    // from the agent's report.
    assert_eq!(chat.total_tokens, 1_125);
    assert_eq!(chat.total_cost_micros, 12_345);
    assert!(chat.cost_is_estimate);
    assert_eq!(
        chat.token_breakdown,
        ChatTokenBreakdown {
            input: 100,
            output: 25,
            cache_read: 1_000,
            cache_write: 0,
        }
    );
    let context = chat.context.as_ref().unwrap();
    assert_eq!(
        (context.used_tokens, context.window_tokens),
        (1_500, 200_000)
    );
    assert_eq!(context.model.as_deref(), Some("claude-opus"));
    assert!(!context.has_breakdown);
}

/// What Antigravity leaves where it works, for a fake that writes it.
fn skill_file() -> WorkspaceSideEffects {
    WorkspaceSideEffects::new().with_git_exclude_path(
        "skills/system/run-workflow/SKILL.md",
        "Claude writes this skill file at the start of every session.",
    )
}

/// A script that writes the skill file in `repo`, as Antigravity does where it works, and keeps
/// what `git status` said then.
fn writes_skill_file(repo: &Path, seen: Arc<Mutex<Option<String>>>) -> Arc<Script> {
    let repo = repo.to_path_buf();
    Arc::new(move |turn: &Turn<'_>| {
        let skill = repo.join("skills/system/run-workflow/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(&skill, "how to run a workflow\n").unwrap();
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=all"])
            .current_dir(&repo)
            .output()
            .unwrap();
        *lock(&seen) = Some(String::from_utf8_lossy(&status.stdout).into_owned());
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    })
}

#[test]
fn an_agent_that_writes_files_where_it_works_chats_in_the_projects_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(init.success());
    let seen = Arc::new(Mutex::new(None));
    let (host, rec) = fake_host_leaving(
        temp.path(),
        caps(),
        skill_file(),
        writes_skill_file(&repo, Arc::clone(&seen)),
        None,
    );
    let req = request(temp.path(), modules(&host));
    let (status, events) = run(&req);

    // Nothing to confirm: the turn runs in the project's own checkout.
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(!rec.start().is_isolated_worktree);
    assert_eq!(lock(&seen).as_deref(), Some(""), "git saw the agent's file");
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.contains("# Added by Bruk: Claude writes this skill file at the start of every session.\n# It isn't part of this repository, and Bruk deletes it when Claude is done with this folder.\n/skills/system/run-workflow/SKILL.md\n"),
        "{exclude}"
    );
    // The chat's session closed with the turn, and the file with it.
    assert!(!repo.join("skills").exists());
}

#[test]
fn later_turns_reopen_the_chats_own_session_without_replaying_it() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Again."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.resume_session_id = Some("fake-1".to_owned());
    req.resume_via_module = true;
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    let start = rec.start();
    assert_eq!(start.resume_session_id.as_deref(), Some("fake-1"));
    assert!(!start.replay_history);
    assert!(notices(&events).is_empty(), "{events:#?}");
    assert!(events.contains(&ChatEvent::ProviderSessionStarted {
        session_id: "fake-1".to_owned(),
        via_module: true,
    }));
}

#[test]
fn a_session_the_cli_started_isnt_reopened_by_the_module() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Fresh start."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.resume_session_id = Some("claude-code-session".to_owned());
    req.resume_via_module = false;
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(rec.start().resume_session_id, None);
    let notes = notices(&events);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("new Claude conversation") && note.contains("CLI")),
        "{notes:?}"
    );

    let mut chat = session();
    chat.provider_session_id = Some("claude-code-session".to_owned());
    apply(&mut chat, &events);
    assert_eq!(chat.provider_session_id.as_deref(), Some("fake-1"));
    assert!(chat.provider_session_via_module);

    // The next turn reopens the module's session, with no notice.
    req.resume_session_id = chat.provider_session_id.clone();
    req.resume_via_module = chat.provider_session_via_module;
    assert_eq!(req.resumable_session_id(), Some("fake-1"));
    assert_eq!(req.session_left_behind(), None);
}

#[test]
fn attachments_go_in_the_prompt_as_content_the_agent_takes() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("I see them."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let sources = temp.path().join("downloads");
    fs::create_dir_all(&sources).unwrap();
    let attach = |req: &ChatTurnRequest, name: &str, mime: &str, bytes: &[u8]| {
        let source = sources.join(name);
        fs::write(&source, bytes).unwrap();
        ChatAttachmentUpload {
            source,
            attachment: ChatAttachment {
                name: name.to_owned(),
                path: req.runtime_dir.join("attachments").join(name),
                mime_type: mime.to_owned(),
                size_bytes: bytes.len() as u64,
            },
        }
    };
    let attached = |rec: &Recorded| lock(&rec.prompts)[0].content[1..].to_vec();
    let link = |upload: &ChatAttachmentUpload, mime: Option<&str>| PromptContent::File {
        path: upload.attachment.path.clone(),
        mime_type: mime.map(str::to_owned),
    };

    // An agent that takes images and embedded resources, and reads extra folders.
    let capabilities = caps().with_prompt(
        PromptCapabilities::new()
            .with_images(true)
            .with_embedded_resources(true)
            .with_additional_directories(true),
    );
    let (host, rec) = fake_host(temp.path(), capabilities, Arc::clone(&script));
    let sink = record_chat_text(&host);
    let mut req = request(temp.path(), modules(&host));
    let image = attach(&req, "shot.png", "image/png", b"\x89PNG fake");
    let log = attach(&req, "build.log", "text/plain", b"error: nope\n");
    let code = attach(
        &req,
        "main.rs",
        "application/octet-stream",
        b"fn main() {}\n",
    );
    let pdf = attach(
        &req,
        "spec.pdf",
        "application/pdf",
        b"%PDF-1.7\n\xff\xfe\x00",
    );
    req.attachments = vec![image.clone(), log.clone(), code.clone(), pdf.clone()];
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    let spans = sink.spans();
    assert!(spans.iter().all(|s| s.fields.content.prompt.is_none()));
    let root = only_span(&spans, Operation::Chat);
    assert_eq!(root.fields.content.reply.as_deref(), Some("I see them."));

    let start = rec.start();
    assert_eq!(start.additional_dirs, [req.runtime_dir.join("attachments")]);
    let text = rec.prompt_text();
    assert!(text.starts_with("Explain the README"), "{text}");
    for upload in &req.attachments {
        assert!(upload.attachment.path.is_file(), "staged");
        assert!(
            text.contains(&upload.attachment.path.display().to_string()),
            "{text}"
        );
    }
    assert_eq!(
        attached(&rec),
        [
            PromptContent::image(&image.attachment.path, "image/png"),
            PromptContent::embedded_file(
                &log.attachment.path,
                Some("text/plain".to_owned()),
                "error: nope\n"
            ),
            PromptContent::embedded_file(&code.attachment.path, None, "fn main() {}\n"),
            link(&pdf, Some("application/pdf")),
        ]
    );

    // An agent that takes neither gets a link to each file, and no extra folder it can't read.
    let (host, rec) = fake_host(&temp.path().join("plain"), caps(), script);
    let mut plain = req.clone();
    plain.agent_modules = modules(&host);
    let (status, events) = run(&plain);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(rec.start().additional_dirs.is_empty());
    assert_eq!(
        attached(&rec),
        [
            link(&image, Some("image/png")),
            link(&log, Some("text/plain")),
            link(&code, None),
            link(&pdf, Some("application/pdf")),
        ]
    );
}

#[test]
fn messages_sent_while_it_works_reach_an_agent_that_can_be_steered() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Working on it."));
        turn.send(AgentEvent::MessageBoundary);
        let steered = turn.wait_for_steering(Duration::from_secs(20));
        turn.send(AgentEvent::message(format!("Also: {}", steered.join(", "))));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps().with_steering(true), script);
    let sink = host.telemetry.record("test");
    let req = request(temp.path(), modules(&host));
    let mut pushed = false;
    let (control, events) = run_spawned(req, |control, event| {
        // Sent once the agent has said it's working on it.
        if !pushed
            && matches!(event, ChatEvent::AssistantMessage { text } if text == "Working on it.")
        {
            assert!(control.push_message("  check the tests too "));
            assert!(!control.push_message("   "));
            pushed = true;
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    assert_eq!(*lock(&rec.steered), ["check the tests too"]);
    let spans = sink.spans();
    assert!(
        spans
            .iter()
            .any(|s| s.operation == Operation::Steering && s.outcome == Outcome::Success)
    );
    assert_eq!(
        spans
            .iter()
            .filter(|s| s.operation == Operation::Prompt)
            .count(),
        1
    );
    assert!(!spans.iter().any(|s| s.operation == Operation::ModelRequest));
    assert!(control.take_messages().is_empty());
    assert_eq!(lock(&rec.prompts).len(), 1, "steered, not prompted again");

    let mut chat = session();
    chat.push_user_message("Explain the README", 150);
    apply(&mut chat, &events);
    let texts: Vec<(&str, &str)> = chat
        .entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::User { text, .. } => Some(("user", text.as_str())),
            ChatEntry::Assistant { text, .. } => Some(("assistant", text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            ("user", "Explain the README"),
            ("assistant", "Working on it."),
            ("user", "check the tests too"),
            ("assistant", "Also: check the tests too"),
        ]
    );
    assert_eq!(chat.message_count(), 2);
}

#[test]
fn messages_an_agent_cant_take_mid_turn_wait_for_the_next_turn() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Busy."));
        turn.wait_for_release(Duration::from_secs(20));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let sink = host.telemetry.record("test");
    let req = request(temp.path(), modules(&host));
    let release = Arc::clone(&rec);
    let (control, events) = run_spawned(req, |control, event| {
        if matches!(event, ChatEvent::ProviderSessionStarted { .. }) {
            assert!(control.push_message("and then the docs"));
            release.release();
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    assert!(lock(&rec.steered).is_empty());
    assert!(
        sink.spans()
            .iter()
            .any(|s| s.operation == Operation::Steering && s.outcome == Outcome::Skipped)
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ChatEvent::Steered { .. }))
    );
    assert_eq!(control.take_messages(), ["and then the docs"]);

    // Empty messages aren't queued.
    let other = ChatTurnControl::new();
    assert!(!other.push_message("  "));
    assert!(other.take_messages().is_empty());
}

/// The running turn hears of each message as it's queued, for as long as it listens: an empty
/// message isn't queued and wakes nothing.
#[test]
fn messages_wake_whoever_listens_until_they_stop() {
    let control = ChatTurnControl::new();
    let (woken_tx, woken) = mpsc::channel();
    let listening = control.on_message(move || {
        let _ = woken_tx.send(());
    });
    assert!(control.push_message(" and the docs "));
    assert!(!control.push_message("   "));
    assert_eq!(woken.try_iter().count(), 1);
    assert_eq!(control.take_messages(), ["and the docs"]);
    drop(listening);
    assert!(control.push_message("later"));
    assert_eq!(woken.try_iter().count(), 0);
    assert_eq!(control.take_messages(), ["later"]);
}

/// A stopped turn that never comes back is given up on once Stop's grace and the wait after it are
/// over, rather than holding the chat forever.
#[test]
fn a_stopped_turn_that_never_ends_is_given_up_on() {
    let temp = tempfile::tempdir().unwrap();
    let returned = Arc::new(AtomicBool::new(false));
    let turn_returned = Arc::clone(&returned);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Thinking hard"));
        // Deaf to Stop, until the test lets it go.
        turn.wait_for_release(Duration::from_secs(60));
        turn_returned.store(true, Ordering::SeqCst);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.stop_times = Some((Duration::from_millis(10), Duration::from_millis(10)));
    let (_, events) = run_spawned(req, |control, event| {
        if matches!(event, ChatEvent::AssistantDelta { .. }) {
            control.stop();
        }
    });
    // The turn ended while its agent's turn still ran.
    assert!(!returned.load(Ordering::SeqCst));
    rec.release();
    assert_eq!(finished(&events), (ChatSessionStatus::Stopped, None));
    assert!(rec.cancels.load(Ordering::SeqCst) >= 1);
    assert_eq!(rec.closes.load(Ordering::SeqCst), 1);
}

#[test]
fn stop_cancels_the_turn_and_closes_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Thinking hard"));
        if turn.wait_for_stop(Duration::from_secs(20)) {
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let sink = host.telemetry.record("test");
    let req = request(temp.path(), modules(&host));
    let started = Instant::now();
    let (_, events) = run_spawned(req, |control, event| {
        if matches!(event, ChatEvent::AssistantDelta { .. }) {
            control.stop();
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Stopped, None));
    assert!(
        sink.spans()
            .iter()
            .any(|s| s.operation == Operation::Chat && s.outcome == Outcome::Cancelled)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(rec.cancels.load(Ordering::SeqCst) >= 1);
    assert_eq!(rec.closes.load(Ordering::SeqCst), 1);

    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(
        chat.entries.last(),
        Some(&ChatEntry::Notice {
            text: "Stopped.".to_owned(),
            tone: ChatNoticeTone::Info,
            try_again: false,
        })
    );
}

#[test]
fn a_turn_that_fails_still_counts_what_it_used() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(100)
                .with_output_tokens(25)
                .with_cost_micros(12_345),
        ));
        Err(AgentError::other("the model is overloaded"))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    assert!(error.unwrap().contains("overloaded"));
    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(chat.total_tokens, 125);
    assert_eq!(chat.total_cost_micros, 12_345);
}

#[test]
fn a_turn_its_agent_ended_with_an_error_shows_the_error_not_a_reply() {
    // As the Antigravity module reports a turn its server ended with its own error as the reply's
    // last message (BRUK-151): what the model said before it, then the error.
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Working on it."));
        turn.send(AgentEvent::MessageBoundary);
        Err(AgentError::other("Agent execution error: model overloaded"))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("Agent execution error: model overloaded")),
        "{error:?}"
    );
}

/// The turns' usage events, as tokens, cost, whether it's an estimate, and whether some of the
/// tokens came without a cost.
fn usage(events: &[ChatEvent]) -> Vec<(u64, u64, bool, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Usage {
                tokens,
                cost_micros,
                cost_is_estimate,
                cost_unreported,
            } => Some((
                tokens.value(),
                cost_micros.value(),
                *cost_is_estimate,
                *cost_unreported,
            )),
            _ => None,
        })
        .collect()
}

/// A turn its agent reported tokens but no cost for, as Codex reports them, counts its tokens and
/// no cost: Bruk keeps no price list. The chat's cost then covers only the turns that reported
/// one, and says so; nothing in the transcript is about a price.
#[test]
fn a_turn_reported_only_in_tokens_counts_them_and_no_cost() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(1_000)
                .with_output_tokens(100)
                .with_model("gpt-6-luna"),
        ))
    });
    // An agent that reports tokens but no cost, as Codex does.
    let (host, _rec) = fake_host(temp.path(), caps().with_cost_reporting(false), script);
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(
        !notices(&events)
            .iter()
            .any(|note| note.contains("cost") || note.contains("price")),
        "{events:#?}"
    );
    assert_eq!(usage(&events), [(1_100, 0, false, true)]);

    // A chat that had cost something keeps that cost, counts the turn's tokens, and then covers
    // only the turn that reported a cost.
    let mut chat = session();
    chat.apply_event(
        &ChatEvent::Usage {
            tokens: crate::UsageCount::Turn(500),
            cost_micros: crate::UsageCount::Turn(5_000),
            cost_is_estimate: false,
            cost_unreported: false,
        },
        150,
    );
    assert!(!chat.cost_unreported);
    chat.push_user_message("Explain the README", 160);
    let mut recorded = Vec::new();
    for event in &events {
        let delta = chat.apply_event(event, 200);
        if !delta.is_zero() {
            recorded.push(delta);
        }
    }
    assert_eq!(recorded.len(), 1);
    assert_eq!((recorded[0].tokens, recorded[0].cost_micros), (1_100, 0));
    assert!(!recorded[0].cost_is_estimate);
    assert!(recorded[0].cost_unreported);
    assert_eq!((chat.total_tokens, chat.total_cost_micros), (1_600, 5_000));
    assert!(!chat.cost_is_estimate);
    assert!(chat.cost_unreported);
}

/// What the agent reports using after its answer, before its session closes (Claude's own work
/// once the turn is over, such as a background command finishing), counts toward the turn and
/// so the chat.
#[test]
fn a_cost_reported_after_the_reply_counts_toward_the_chat() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("The tests run in the background."));
        lock(&turn.rec.after_answer).push(AgentEvent::Usage(
            UsageReport::new(UsageScope::AfterTurn)
                .with_model("claude-haiku-5-5")
                .with_cost_micros(2_500)
                .with_cost_is_estimate(true),
        ));
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(100)
                .with_output_tokens(20)
                .with_cost_micros(10_000),
        ))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let sink = host.telemetry.record("test");
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(rec.closes.load(Ordering::SeqCst), 1);
    assert_eq!(usage(&events), [(120, 12_500, true, false)]);
    let spans = sink.spans();
    let root = only_span(&spans, Operation::Chat);
    let late = spans
        .iter()
        .find(|s| s.operation == Operation::Usage)
        .unwrap();
    assert_eq!(late.parent_id.as_ref(), Some(&root.context.span_id));
    assert_eq!(
        late.fields.reported_model.as_deref(),
        Some("claude-haiku-5-5")
    );
    assert_eq!(late.fields.tokens_reported, Some(false));
    assert_eq!(
        late.fields.usage.as_ref().unwrap().scope,
        UsageScope::AfterTurn
    );
    assert_eq!(
        spans
            .iter()
            .filter_map(|s| s.fields.usage.as_ref()?.cost_micros)
            .sum::<u64>(),
        12_500
    );
    assert!(
        !notices(&events).iter().any(|note| note.contains("no cost")),
        "{events:#?}"
    );
    let mut chat = session();
    chat.push_user_message("Explain the README", 150);
    apply(&mut chat, &events);
    assert_eq!((chat.total_tokens, chat.total_cost_micros), (120, 12_500));
    assert!(chat.cost_is_estimate);
}

#[test]
fn a_turn_that_finds_its_agent_signed_out_says_so_before_it_fails() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(10)
                .with_cost_micros(1_000),
        ));
        Err(AgentError::AuthRequired {
            message: "Authentication required".into(),
        })
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Failed);
    let signed_out = events
        .iter()
        .position(|event| matches!(event, ChatEvent::AgentSignedOut))
        .expect("the chat heard the agent is signed out");
    let ended = events
        .iter()
        .position(|event| matches!(event, ChatEvent::TurnFinished { .. }))
        .unwrap();
    assert!(signed_out < ended);
    let (_, error) = finished(&events);
    assert!(error.unwrap().contains("Authentication required"));
    // It leaves nothing in the transcript of its own, and what the turn used still counts.
    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(chat.total_cost_micros, 1_000);

    // A turn that fails otherwise doesn't say it.
    let script: Arc<Script> =
        Arc::new(|_: &Turn<'_>| Err(AgentError::other("linear: not logged in")));
    let other = tempfile::tempdir().unwrap();
    let (host, _rec) = fake_host(other.path(), caps(), script);
    let (status, events) = run(&request(other.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ChatEvent::AgentSignedOut))
    );
}

#[test]
fn a_session_that_wont_open_for_a_sign_in_says_so_before_it_fails() {
    let temp = tempfile::tempdir().unwrap();
    let check: Arc<OpenCheck> = Arc::new(|_: &SessionStartRequest| {
        Some(AgentError::AuthRequired {
            message: "Antigravity isn't signed in".into(),
        })
    });
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ChatEvent::AgentSignedOut)),
        "{events:#?}"
    );
    assert!(lock(&rec.prompts).is_empty());
    let (_, error) = finished(&events);
    assert!(error.unwrap().contains("Antigravity isn't signed in"));
}

#[test]
fn a_chat_whose_module_isnt_loaded_fails_naming_the_agent() {
    let temp = tempfile::tempdir().unwrap();
    let req = request(
        temp.path(),
        AgentModules::new(
            ModuleHostSlot::new(),
            [AgentProviderId::from_static("claude")],
        ),
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    let error = error.unwrap();
    assert!(
        error.contains("Claude can't start: Bruk's agents aren't running"),
        "{error}"
    );
    assert!(!error.contains("CLI"), "{error}");

    // An agent the user hasn't added doesn't run.
    let (status, events) = run(&request(temp.path(), AgentModules::none()));
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    assert!(error.unwrap().contains("Claude isn't added"));
}

#[test]
fn a_message_sent_before_bruks_agents_are_up_waits_for_them_then_gets_its_reply() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Here it is."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let slot = ModuleHostSlot::new();
    let start = slot.begin_start();
    let req = request(
        temp.path(),
        AgentModules::new(slot.clone(), [AgentProviderId::from_static("claude")]),
    );

    // Bruk's agents come up once the chat says it's waiting for them.
    let mut host = Some(host);
    let (_, events) = run_spawned(req, |_, event| {
        if let ChatEvent::Notice { text } = event
            && text == STARTING_AGENTS
            && let Some(host) = host.take()
        {
            assert_eq!(rec.sessions.load(Ordering::SeqCst), 0);
            slot.started(start, host);
        }
    });
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Idle, "{error:?}");
    assert_eq!(notices(&events), [STARTING_AGENTS]);
    assert_eq!(lock(&rec.starts).len(), 1);
    let mut chat = session();
    apply(&mut chat, &events);
    assert!(
        chat.entries.iter().any(
            |entry| matches!(entry, ChatEntry::Assistant { text, .. } if text == "Here it is.")
        ),
        "{:?}",
        chat.entries
    );
}

#[test]
fn a_message_that_waits_past_the_start_limit_fails_saying_bruks_agents_didnt_start() {
    let temp = tempfile::tempdir().unwrap();
    let slot = ModuleHostSlot::new();
    let _start = slot.begin_start();
    let req = request(
        temp.path(),
        AgentModules::new(slot, [AgentProviderId::from_static("claude")])
            .with_start_limit(Duration::ZERO),
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    let error = error.unwrap();
    assert_eq!(
        error,
        "Claude can't start: Bruk's agents were still starting after 1 second. Quit and reopen Bruk to try again."
    );
    assert_eq!(notices(&events), [STARTING_AGENTS]);
}

#[test]
fn stopping_a_message_that_waits_for_bruks_agents_stops_it() {
    let temp = tempfile::tempdir().unwrap();
    let slot = ModuleHostSlot::new();
    let _start = slot.begin_start();
    let req = request(
        temp.path(),
        AgentModules::new(slot, [AgentProviderId::from_static("claude")]),
    );
    let began = Instant::now();
    let (_, events) = run_spawned(req, |control, event| {
        if let ChatEvent::Notice { text } = event
            && text == STARTING_AGENTS
        {
            control.stop();
        }
    });
    assert!(began.elapsed() < Duration::from_secs(10));
    assert_eq!(finished(&events).0, ChatSessionStatus::Stopped);
}

/// A git repository with one commit on `main`.
fn git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("README.md"), "demo\n").unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["config", "commit.gpgsign", "false"],
        vec!["add", "."],
        vec!["commit", "-m", "initial"],
    ] {
        let status = std::process::Command::new("git")
            .args(&args)
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn worktree_chats_get_their_own_branch_and_folder() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Here."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    let repo = req.working_dir.clone();
    git_repo(&repo);
    // Someone already has the branch the title asks for.
    git_in(&repo, &["branch", "agent/chat-explain"]);

    let worktree = req.runtime_dir.join("worktree");
    req.working_dir = worktree.clone();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: repo.clone(),
        path: worktree.clone(),
        branch: "agent/chat-explain".to_owned(),
    });
    let mut chat = session();
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    apply(&mut chat, &events);
    assert_eq!(
        chat.worktree,
        Some(ChatWorktree {
            path: worktree.clone(),
            branch: "agent/chat-explain-2".to_owned(),
            pruned: false,
        })
    );
    assert!(worktree.join("README.md").is_file());
    // Later turns reuse it, and the agent works in it.
    let (status, _) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle);
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    for start in &starts {
        assert_eq!(start.working_dir, worktree);
        assert!(start.is_isolated_worktree);
    }

    // Removing the worktree keeps its branch.
    remove_chat_worktree(&repo, &worktree).unwrap();
    assert!(!worktree.exists());
    let branches = git_in(&repo, &["branch", "--list", "agent/chat-explain-2"]);
    assert!(branches.contains("agent/chat-explain-2"), "{branches}");
    let listed = git_in(&repo, &["worktree", "list"]);
    assert_eq!(listed.lines().count(), 1, "{listed}");

    // A saved path from another profile must never be adopted by this chat.
    let other = temp.path().join("other-worktree");
    req.worktree.as_mut().unwrap().path = other.clone();
    req.working_dir = other.clone();
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(finished(&events).1.unwrap().contains("outside the chat"));
    assert!(!other.exists());

    // A project that isn't a git repository can't have one.
    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: plain,
        path: worktree.clone(),
        branch: "agent/chat-x".to_owned(),
    });
    req.working_dir = worktree;
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    let error = error.unwrap();
    assert!(error.contains("isn't a git repository"), "{error}");
    assert_eq!(
        lock(&rec.starts).len(),
        2,
        "no session without its worktree"
    );
}

#[test]
fn a_turn_stopped_while_its_worktree_is_made_starts_no_agent_and_says_when_it_has_ended() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    let repo = req.working_dir.clone();
    git_repo(&repo);
    // Git runs the post-checkout hook as it makes the worktree: this one says so through a named
    // pipe the test reads, then waits at another until the test lets it go on.
    let making = read_fifo_in_background(&temp.path().join("making-worktree"));
    let go_on = Gate::new(temp.path().join("go-on"));
    let hooks = temp.path().join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho making > '{}'\nread _ < '{}'\n",
            temp.path().join("making-worktree").display(),
            go_on.path.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git_in(
        &repo,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    let worktree = req.runtime_dir.join("worktree");
    req.working_dir = worktree.clone();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: repo.clone(),
        path: worktree.clone(),
        branch: "agent/chat-explain".to_owned(),
    });

    let (control, rx) = spawn_chat_turn(req);
    assert_eq!(
        making
            .recv_timeout(Duration::from_secs(30))
            .expect("git never made the worktree"),
        "making\n"
    );
    assert!(!control.wait_until_ended(Duration::ZERO));
    // Stopped (the chat deleted, say) while git makes the worktree.
    control.stop();
    go_on.open();
    assert!(control.wait_until_ended(Duration::from_secs(30)));

    let events: Vec<ChatEvent> = rx.try_iter().collect();
    assert_eq!(finished(&events), (ChatSessionStatus::Stopped, None));
    // The chat still learns the worktree it has now, but no agent starts in it.
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ChatEvent::WorktreeReady { .. })),
        "{events:#?}"
    );
    assert!(worktree.join("README.md").is_file());
    assert_eq!(rec.sessions.load(Ordering::SeqCst), 0);
}

#[test]
fn other_worktrees_of_the_repository_come_and_go_while_a_chat_worktrees_hook_runs() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    let repo = req.working_dir.clone();
    git_repo(&repo);
    // The post-checkout hook of the chat's worktree says it runs, then waits at a gate (BRUK-190).
    let making = read_fifo_in_background(&temp.path().join("making-worktree"));
    let go_on = Gate::new(temp.path().join("go-on"));
    let hooks = temp.path().join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho making > '{}'\nread _ < '{}'\n",
            temp.path().join("making-worktree").display(),
            go_on.path.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git_in(
        &repo,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    let worktree = req.runtime_dir.join("worktree");
    req.working_dir = worktree.clone();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: repo.clone(),
        path: worktree.clone(),
        branch: "agent/chat-explain".to_owned(),
    });

    let (control, rx) = spawn_chat_turn(req);
    assert_eq!(
        making
            .recv_timeout(Duration::from_secs(30))
            .expect("git never made the worktree"),
        "making\n"
    );
    // Meanwhile, another worktree of the repository is added, and removed again.
    let other = temp.path().join("other");
    let (done, came_and_went) = mpsc::channel();
    {
        let (repo, other) = (repo.clone(), other.clone());
        std::thread::spawn(move || {
            let added = factory_modules::worktrees::add_detached_worktree(&repo, &other, "HEAD");
            let _ = done.send(added.and_then(|()| remove_chat_worktree(&repo, &other)));
        });
    }
    came_and_went
        .recv_timeout(Duration::from_secs(30))
        .expect("another worktree waited for the chat's hook")
        .unwrap();
    assert!(!other.exists());
    assert!(!control.wait_until_ended(Duration::ZERO));
    go_on.open();
    assert!(control.wait_until_ended(Duration::from_secs(30)));

    let events: Vec<ChatEvent> = rx.try_iter().collect();
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    assert!(worktree.join("README.md").is_file());
    assert_eq!(rec.sessions.load(Ordering::SeqCst), 1);
}

#[test]
fn chat_turns_get_the_mcp_servers_of_their_working_directory() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    let write_mcp = |dir: &Path, server: &str| {
        fs::create_dir_all(dir.join(".agents")).unwrap();
        fs::write(
            dir.join(".agents/mcp_config.json"),
            format!(r#"{{"mcpServers":{{"{server}":{{"command":"sh"}}}}}}"#),
        )
        .unwrap();
    };
    write_mcp(&temp.path().join("repo"), "checkout");
    let worktree = temp.path().join("worktree");
    write_mcp(&worktree, "branch");
    req.working_dir = worktree.clone();

    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    // An edit to the file reaches the next turn.
    write_mcp(&worktree, "edited");
    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    let starts = lock(&rec.starts).clone();
    assert_eq!(server_names(&starts[0]), ["branch"]);
    assert_eq!(server_names(&starts[1]), ["edited"]);
}

#[test]
fn a_server_the_agent_fails_to_start_is_reported_and_the_reply_goes_on() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::McpServerStatus {
            server_name: "docs".to_owned(),
            state: McpServerState::Failed,
            message: Some("exited with 1".to_owned()),
        });
        turn.send(AgentEvent::message("Without docs, then."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = request(temp.path(), modules(&host));
    fs::create_dir_all(req.working_dir.join(".agents")).unwrap();
    fs::write(
        req.working_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"docs":{"command":"sh"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    let names: Vec<String> = rec
        .start()
        .mcp_servers
        .iter()
        .map(|server| server.name.clone())
        .collect();
    assert_eq!(names, ["docs", "ok"]);
    let failed: Vec<(Option<&str>, &str, bool)> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::McpServerFailed(problem) => Some((
                problem.server.as_deref(),
                problem.reason.as_str(),
                problem.blocking,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed,
        [(Some("docs"), "failed to start: exited with 1", false)]
    );
    let mut chat = session();
    apply(&mut chat, &events);
    assert!(chat.entries.iter().any(|entry| matches!(
        entry,
        ChatEntry::McpProblem {
            start_failure: true,
            ..
        }
    )));
    let ready = events.iter().find_map(|event| match event {
        ChatEvent::McpServersReady(servers) => Some(servers.clone()),
        _ => None,
    });
    let ready: Vec<String> = ready.unwrap().into_iter().map(|(name, _)| name).collect();
    assert_eq!(ready, ["ok"]);
}

/// The servers a session started with, by name.
fn server_names(start: &SessionStartRequest) -> Vec<String> {
    start
        .mcp_servers
        .iter()
        .map(|server| server.name.clone())
        .collect()
}

fn write_mcp(req: &ChatTurnRequest, json: &str) {
    fs::create_dir_all(req.working_dir.join(".agents")).unwrap();
    fs::write(req.working_dir.join(".agents/mcp_config.json"), json).unwrap();
}

#[test]
fn mcp_silence_clears_old_errors_but_never_confirms_access() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|_| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.mcp_left_out.push("skipped".into());
    write_mcp(
        &req,
        r#"{"mcpServers":{
        "docs":{"command":"sh","env":{"KEY":"private-value"}},
        "skipped":{"command":"sh"},"bruk":{"command":"sh"},
        "old":{"type":"sse","url":"https://example.com/sse"}
    }}"#,
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle);
    assert_eq!(server_names(&rec.start()), ["docs"]);
    assert!(
        events.iter().any(
            |e| matches!(e, ChatEvent::McpServersReady(s) if s.len() == 1 && s[0].0 == "docs")
        )
    );
    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(
        chat.mcp_servers,
        Some(BTreeMap::from([(
            "docs".into(),
            ChatMcpStatus::Unconfirmed
        )]))
    );
    assert!(chat.context.is_none());
    assert!(!chat.to_saved_json().unwrap().contains("private-value"));
}

#[test]
fn mcp_access_follows_explicit_evidence_and_failures_in_order() {
    use ChatMcpStatus::*;
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn| {
        let report = |state| {
            turn.send(AgentEvent::McpServerStatus {
                server_name: "docs".into(),
                state,
                message: None,
            })
        };
        report(McpServerState::Starting);
        report(McpServerState::Ready);
        report(McpServerState::Failed);
        turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
            "1",
            "mcp__docs__read",
            ToolKind::Other,
        )));
        turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
            "2",
            "mcp.search.find",
            ToolKind::Other,
        )));
        turn.send(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("2").with_status(ToolCallStatus::Failed),
        ));
        turn.send(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("1").with_status(ToolCallStatus::Completed),
        ));
        report(McpServerState::Ready);
        report(McpServerState::Failed);
        turn.send(AgentEvent::ToolCallStarted(
            ToolCall::new("3", "Read", ToolKind::Other)
                .with_mcp_server("docs")
                .with_status(ToolCallStatus::Completed),
        ));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _) = fake_host(temp.path(), caps(), script);
    let req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"docs":{"command":"sh"},"search":{"command":"sh"}}}"#,
    );
    let (_, events) = run(&req);
    let mut chat = session();
    let mut statuses = Vec::new();
    for event in &events {
        chat.apply_event(event, 200);
        if let Some(servers) = &chat.mcp_servers {
            assert_eq!(servers["search"], Unconfirmed);
            statuses.push(servers["docs"]);
        }
    }
    statuses.dedup();
    assert_eq!(
        statuses,
        [
            Unconfirmed,
            ReportedReady,
            Failed,
            ToolSucceeded,
            Failed,
            ToolSucceeded
        ]
    );
    let mut loaded = ChatSession::from_saved_json(&chat.to_saved_json().unwrap()).unwrap();
    assert_eq!(loaded.mcp_servers, chat.mcp_servers);
    loaded.apply_event(&ChatEvent::TurnStarted, 201);
    assert!(loaded.mcp_servers.is_none());
    loaded.apply_event(&ChatEvent::McpServersOffered(vec!["docs".into()]), 202);
    assert_eq!(loaded.mcp_servers.unwrap()["docs"], Unconfirmed);
}

#[test]
fn mcp_ignores_ambiguous_unrelated_and_unfinished_calls() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn| {
        for (id, title) in [
            ("1", "mcp__docs__dev__read"),
            ("2", "echo mcp__docs__read"),
            ("3", "mcp__docs__"),
            ("4", "mcp.docs.read file"),
            ("5", "mcp__unknown__read"),
            ("6", "Read"),
            ("7", "mcp__docs__startup"),
        ] {
            turn.send(AgentEvent::ToolCallStarted(
                ToolCall::new(id, title, ToolKind::Other)
                    .with_raw_input(serde_json::json!({"server":"docs","tool":"read"}))
                    .with_status(ToolCallStatus::Completed),
            ));
        }
        turn.send(AgentEvent::ToolCallStarted(
            ToolCall::new("conflict", "mcp.docs.read", ToolKind::Other)
                .with_mcp_server("docs__dev")
                .with_status(ToolCallStatus::Completed),
        ));
        turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
            "open",
            "mcp__docs__read",
            ToolKind::Other,
        )));
        turn.send(AgentEvent::McpServerStatus {
            server_name: "unknown".into(),
            state: McpServerState::Ready,
            message: None,
        });
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _) = fake_host(temp.path(), caps(), script);
    let req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"docs":{"command":"sh"},"docs__dev":{"command":"sh"}}}"#,
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle);
    let mut chat = session();
    apply(&mut chat, &events);
    let servers = chat.mcp_servers.unwrap();
    assert_eq!(servers.len(), 2);
    assert!(servers.values().all(|s| *s == ChatMcpStatus::Unconfirmed));
}

#[test]
fn read_only_chat_withholds_trusted_servers_when_provider_cannot_gate_calls() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.sandbox = ProjectSandboxMode::ReadOnly;
    write_mcp(
        &req,
        r#"{"mcpServers":{"tracker":{"command":"/usr/bin/tracker"}}}"#,
    );
    let project = factory_config::mcp::load_project_mcp(&req.working_dir);
    let server = &project.config().unwrap().servers[0];
    req.chat_mcp_trust.insert(
        server.name.clone(),
        factory_config::mcp::TrustedChatServer::new(server, &["get_issue"], &["create_issue"])
            .unwrap(),
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle);
    assert!(rec.start().mcp_servers.is_empty());
    assert!(
        notices(&events)
            .iter()
            .any(|message| message.contains("can't guarantee approval"))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ChatEvent::McpServersReady(s) if !s.is_empty()))
    );
}

#[test]
fn a_chat_gets_the_servers_its_agent_names_whatever_its_allow_list_and_says_which_it_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"docs":{"command":"sh"},"other":{"command":"sh"}}}"#,
    );
    let agents = req.working_dir.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("docs-reader.md"),
        "---\nid: docs-reader\nmcp:\n  - docs\ntools:\n  allow:\n    - Read\n---\nRead the docs.\n",
    )
    .unwrap();
    req.catalog = BrukCatalog::load_for_project(&req.working_dir);
    let mcp_notices = |events: &[ChatEvent]| -> Vec<String> {
        notices(events)
            .into_iter()
            .filter(|notice| notice.contains("MCP"))
            .collect()
    };

    // The agent names `docs` though its allow list doesn't mention it.
    req.agent = Some("docs-reader".to_owned());
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(
        mcp_notices(&events).is_empty(),
        "{:?}",
        mcp_notices(&events)
    );

    // The built-in implementer's allow list mentions no MCP server, and it names none.
    req.agent = Some("implementer".to_owned());
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(
        mcp_notices(&events),
        [
            "The agent's tool allow list doesn't mention the MCP servers `docs` and `other`, and no `mcp:` list names them, so this session starts without them."
        ]
    );

    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[0]), ["docs"]);
    assert_eq!(
        starts[0].tool_policy.check("mcp__docs__search", None),
        ToolCheck::Allowed
    );
    assert_eq!(
        starts[0].tool_policy.check("Bash", Some("ls")),
        ToolCheck::NotAllowed
    );
    assert!(server_names(&starts[1]).is_empty());
}

#[test]
fn a_server_that_keeps_the_session_from_starting_fails_the_turn_until_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Here it is."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // As Antigravity does: one server that doesn't start keeps the whole session from starting.
    let check: Arc<OpenCheck> = Arc::new(|request: &SessionStartRequest| {
        request
            .mcp_servers
            .iter()
            .any(|server| server.name == "broken")
            .then(|| AgentError::McpServerFailed {
                server_name: "broken".into(),
                message: "MCP load failed for broken".into(),
                blocks_session: true,
            })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let mut req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"broken":{"command":"nope"},"ok":{"command":"sh"}}}"#,
    );

    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    let (_, error) = finished(&events);
    let error = error.unwrap();
    assert!(error.contains("'broken'"), "{error}");
    assert!(error.contains("MCP load failed"), "{error}");
    assert!(lock(&rec.prompts).is_empty());
    let mut chat = session();
    apply(&mut chat, &events);
    let banners: Vec<(bool, bool)> = chat
        .entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::McpProblem {
                problem,
                start_failure,
            } => Some((problem.blocking, *start_failure)),
            _ => None,
        })
        .collect();
    assert_eq!(
        banners,
        [(true, true)],
        "a red banner the chat can start without"
    );

    // Start without it: the chat leaves it out from then on.
    req.mcp_left_out = vec!["broken".to_owned()];
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[1]), ["ok"]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ChatEvent::McpServerFailed(_)))
    );
}

#[test]
fn a_session_that_doesnt_open_in_time_offers_to_try_again_whatever_its_servers_are_doing() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Here it is."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // The first open times out, while the project's servers may still be starting: no agent
    // waits for them before it answers, so none is blamed. The next one opens.
    let opens = Arc::new(Mutex::new(0_u32));
    let check: Arc<OpenCheck> = Arc::new(move |_request: &SessionStartRequest| {
        let mut opens = lock(&opens);
        *opens += 1;
        (*opens == 1).then_some(AgentError::Timeout {
            after_secs: Some(60),
        })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"slow":{"command":"sleep"},"ok":{"command":"sh"}}}"#,
    );

    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ChatEvent::McpServerFailed(_))),
        "no MCP server is blamed"
    );
    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(
        chat.entries.last(),
        Some(&ChatEntry::Notice {
            text: "Claude didn't open the session within 60 s.".to_owned(),
            tone: ChatNoticeTone::Error,
            try_again: true,
        })
    );

    // Try Again sends the message again, and the session opens.
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(lock(&rec.starts).len(), 2);
}

#[test]
fn a_server_the_agent_reports_ready_clears_its_errors_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::McpServerStatus {
            server_name: "docs".to_owned(),
            state: McpServerState::Ready,
            message: None,
        });
        // Finishes once the chat has passed the news on.
        turn.wait_for_release(Duration::from_secs(20));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = request(temp.path(), modules(&host));
    write_mcp(&req, r#"{"mcpServers":{"docs":{"command":"sh"}}}"#);
    let started = Instant::now();
    let mut ready_while_running = Vec::new();
    let (_, events) = run_spawned(req, |_, event| {
        if let ChatEvent::McpServersReady(servers) = event
            && !rec.is_released()
        {
            ready_while_running.push(servers.clone());
            rec.release();
        }
    });
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    let names: Vec<&str> = ready_while_running
        .iter()
        .flatten()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["docs"]);
}

#[test]
fn servers_the_agent_cant_reach_are_reported_without_holding_up_the_others() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Fine."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // An agent that starts stdio and HTTP servers but not SSE ones, as Codex does.
    let (host, rec) = fake_host(temp.path(), caps().with_mcp_http(true), script);
    let req = request(temp.path(), modules(&host));
    write_mcp(
        &req,
        r#"{"mcpServers":{"old":{"type":"sse","url":"https://mcp.example.com/sse"},"ok":{"command":"sh"}}}"#,
    );
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert_eq!(server_names(&rec.start()), ["ok"]);
    let failed: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::McpServerFailed(problem) if !problem.blocking => Some(problem.title()),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed,
        ["MCP server 'old' (.agents/mcp_config.json) uses SSE, which Claude doesn't support"]
    );
    assert!(
        !notices(&events)
            .iter()
            .any(|notice| notice.contains("can't start")),
        "the host has nothing left to warn about"
    );
}

fn network_request(host: &str) -> PermissionRequest {
    PermissionRequest::new(format!("net-{host}"), "Network access", ToolKind::Other)
        .with_network_host(host)
        .with_option(PermissionOption::new(
            "always",
            "Always",
            PermissionOptionKind::AllowAlways,
        ))
        .with_option(PermissionOption::new(
            "once",
            "Allow",
            PermissionOptionKind::AllowOnce,
        ))
        .with_option(PermissionOption::new(
            "reject",
            "Reject",
            PermissionOptionKind::RejectOnce,
        ))
}

fn temp_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

fn asking_policy() -> SandboxNetworkPolicy {
    SandboxNetworkPolicy {
        network_requests: SandboxRequestAnswer::Ask,
        sandbox_escapes: SandboxRequestAnswer::Ask,
        ..SandboxNetworkPolicy::default()
    }
}

#[test]
fn a_chat_turn_shows_its_questions_and_waits_for_allow_once_or_deny() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        for host in ["api.example.com", "evil.example"] {
            let decision = turn.callbacks.request_permission(network_request(host));
            lock(&turn.rec.decisions).push(decision);
        }
        turn.send(AgentEvent::message("Fetched."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut request = request(temp.path(), modules(&host));
    request.sandbox_network = asking_policy();

    let mut chat = session();
    let mut waiting = Vec::new();
    let (_, events) = run_spawned(request, |_, event| {
        chat.apply_event(event, 101);
        if let ChatEvent::PermissionRequested(prompt) = event {
            waiting.push(chat.permission_prompts.clone());
            let answer = if prompt.network_host.as_deref() == Some("api.example.com") {
                PermissionAnswer::AllowOnce
            } else {
                PermissionAnswer::Deny
            };
            assert!(host.answer_permission(&prompt.id, answer));
        }
    });

    assert_eq!(
        *lock(&rec.decisions),
        [
            PermissionDecision::selected("once"),
            PermissionDecision::selected("reject")
        ]
    );
    // Each question showed while it waited, and none is left once answered.
    assert_eq!(waiting.len(), 2);
    assert!(waiting.iter().all(|prompts| prompts.len() == 1));
    assert_eq!(
        waiting[0][0].question(),
        "Allow Claude to reach api.example.com?"
    );
    assert!(chat.permission_prompts.is_empty());
    let settled: Vec<PromptSettled> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::PermissionSettled { how, .. } => Some(*how),
            _ => None,
        })
        .collect();
    assert_eq!(settled, [PromptSettled::Allowed, PromptSettled::Denied]);
    let notices: Vec<String> = chat
        .entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        notices.contains(&"Allowed once: Claude may reach api.example.com.".to_owned()),
        "{notices:?}"
    );
    assert!(
        notices
            .iter()
            .any(|n| n.contains("the user denied network access to evil.example")),
        "{notices:?}"
    );
    assert_eq!(chat.status, ChatSessionStatus::Idle);
}

#[test]
fn stopping_a_chat_turn_takes_down_its_question() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let decision = turn
            .callbacks
            .request_permission(network_request("api.example.com"));
        lock(&turn.rec.decisions).push(decision);
        turn.wait_for_stop(Duration::from_secs(10));
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut request = request(temp.path(), modules(&host));
    request.sandbox_network = asking_policy();

    let mut chat = session();
    let mut asked = None;
    let (_, _) = run_spawned(request, |control, event| {
        chat.apply_event(event, 101);
        if let ChatEvent::PermissionRequested(prompt) = event {
            asked = Some(prompt.id.clone());
            control.stop();
        }
    });
    assert_eq!(*lock(&rec.decisions), [PermissionDecision::Cancelled]);
    assert!(chat.permission_prompts.is_empty());
    assert_eq!(chat.status, ChatSessionStatus::Stopped);
    assert!(!host.answer_permission(&asked.unwrap(), PermissionAnswer::AllowOnce));
}

#[test]
fn a_chats_questions_are_not_saved_with_it() {
    let mut chat = session();
    chat.apply_event(&ChatEvent::TurnStarted, 101);
    let prompt = PermissionPrompt {
        id: "perm-1".to_owned(),
        agent: "Claude".to_owned(),
        tool_call_id: "net".to_owned(),
        title: "Network access".to_owned(),
        mcp_arguments: None,
        kind: ToolKind::Other,
        network_host: Some("api.example.com".to_owned()),
        command: None,
        escapes_sandbox: false,
        working_dir: temp_dir(),
        timeout: Duration::from_secs(600),
        subagent: None,
    };
    chat.apply_event(&ChatEvent::PermissionRequested(prompt.clone()), 102);
    assert_eq!(chat.permission_prompts, std::slice::from_ref(&prompt));
    // The same question twice is shown once.
    chat.apply_event(&ChatEvent::PermissionRequested(prompt), 102);
    assert_eq!(chat.permission_prompts.len(), 1);
    let saved: ChatSession = serde_json::from_str(&serde_json::to_string(&chat).unwrap()).unwrap();
    assert!(saved.permission_prompts.is_empty());
    chat.apply_event(
        &ChatEvent::TurnFinished {
            status: ChatSessionStatus::Idle,
            error: None,
        },
        103,
    );
    assert!(chat.permission_prompts.is_empty());
}

/// The step timeout of the chat turns that go quiet.
const QUIET: Duration = Duration::from_millis(300);

/// A turn whose agent sends nothing for the project's step timeout is cancelled, and the chat says
/// so in a notice (BRUK-116): it ends as failed, keeps what it used, and the next message goes on
/// in the same session.
#[test]
fn a_quiet_chat_turn_is_stopped_with_a_notice_and_keeps_what_it_used() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Reading the README."));
        turn.send(AgentEvent::MessageBoundary);
        let usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(100)
            .with_output_tokens(20)
            .with_cost_micros(30_000);
        // Then nothing, for the step timeout on the host's clock.
        turn.rec.clock.advance(QUIET);
        if turn.wait_for_stop(Duration::from_secs(20)) {
            Ok(PromptOutcome::new(StopReason::Cancelled).with_usage(usage))
        } else {
            Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.quiet_timeout = Some(QUIET);

    let (status, events) = run(&req);
    let expected = "Claude sent nothing for 300 ms, so Bruk stopped this reply.";
    assert_eq!(status, ChatSessionStatus::Failed);
    assert_eq!(
        finished(&events),
        (ChatSessionStatus::Failed, Some(expected.to_owned()))
    );
    assert_eq!(rec.cancels.load(Ordering::SeqCst), 1);

    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(chat.status, ChatSessionStatus::Failed);
    assert_eq!(chat.total_tokens, 120);
    assert_eq!(chat.total_cost_micros, 30_000);
    assert!(
        chat.entries.iter().any(|entry| matches!(
            entry,
            ChatEntry::Assistant { text, .. } if text == "Reading the README."
        )),
        "{:#?}",
        chat.entries
    );
    assert_eq!(
        chat.entries.last(),
        Some(&ChatEntry::Notice {
            text: expected.to_owned(),
            tone: ChatNoticeTone::Error,
            try_again: false,
        })
    );
}

/// A chat turn that keeps working past the step timeout isn't stopped, and nor is one whose
/// question waits for the user longer than it.
#[test]
fn a_chat_turn_isnt_stopped_while_it_works_or_waits_for_the_user() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        // Busy for three times the timeout, on the host's clock.
        for n in 0..9 {
            turn.send(AgentEvent::thought(format!("Step {n}.")));
            turn.rec.clock.advance(QUIET / 3);
        }
        let decision = turn.callbacks.request_permission(
            PermissionRequest::new("esc", "curl", ToolKind::Execute)
                .with_command("curl https://example.com")
                .with_escapes_sandbox(true)
                .with_option(PermissionOption::new(
                    "once",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "reject",
                    "Reject",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        lock(&turn.rec.decisions).push(decision);
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = request(temp.path(), modules(&host));
    req.quiet_timeout = Some(QUIET);
    req.sandbox_network = SandboxNetworkPolicy {
        sandbox_escapes: SandboxRequestAnswer::Ask,
        ..SandboxNetworkPolicy::default()
    };
    let answering = Arc::clone(&host);
    let clock = rec.clock.clone();
    let (_, events) = run_spawned(req, |_, event| {
        if let ChatEvent::PermissionRequested(prompt) = event {
            // Answered well after the step timeout.
            clock.advance(QUIET * 4);
            assert!(answering.answer_permission(&prompt.id, PermissionAnswer::AllowOnce));
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    assert_eq!(rec.cancels.load(Ordering::SeqCst), 0);
    assert_eq!(
        *lock(&rec.decisions),
        [PermissionDecision::selected("once")]
    );
}

// ---- Read-only chats on an agent that doesn't enforce read-only (BRUK-131, BRUK-150) --------

/// What Antigravity's module declares: it doesn't keep a read-only chat read-only itself.
fn read_only_unenforced() -> AgentCapabilities {
    AgentCapabilities::new()
        .with_session_load(true)
        .with_cancel(true)
        .with_mcp_stdio(true)
}

/// A read-only chat turn in a worktree of its own, of a repository whose `README.md` says "demo":
/// Bruk checks it after each turn.
fn read_only_request(temp: &Path, host: &Arc<ModuleHost>) -> ChatTurnRequest {
    let mut req = request(temp, modules(host));
    let repo = req.working_dir.clone();
    git_repo(&repo);
    let worktree = req.runtime_dir.join("worktree");
    req.working_dir = worktree.clone();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: repo,
        path: worktree,
        branch: "agent/chat-read-only".to_owned(),
    });
    req.sandbox = ProjectSandboxMode::ReadOnly;
    req
}

/// A read-only chat in the user's checkout works in a throwaway copy of it, made as each turn
/// starts with the user's uncommitted work in it, and removed as the turn ends (BRUK-150). What
/// the user does in the checkout meanwhile (editing a file, creating one, committing) is left
/// alone, nothing the agent writes reaches it, and the reply names the checkout's paths.
#[test]
fn a_read_only_chat_in_the_checkout_works_in_a_copy_and_undoes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let checkout = temp.path().join("repo");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let script: Arc<Script> = {
        let checkout = checkout.clone();
        let seen = Arc::clone(&seen);
        Arc::new(move |turn: &Turn<'_>| {
            let copy = lock(&turn.rec.starts).last().unwrap().working_dir.clone();
            assert_ne!(copy, checkout);
            lock(&seen).push(fs::read_to_string(copy.join("README.md")).unwrap());
            // The user works in the checkout while the agent replies.
            fs::write(checkout.join("README.md"), "edited by the user\n").unwrap();
            fs::write(checkout.join("todo.txt"), "untracked\n").unwrap();
            let committed = format!("notes-{}.txt", lock(&seen).len());
            fs::write(checkout.join(&committed), "notes\n").unwrap();
            git_in(&checkout, &["add", &committed]);
            git_in(&checkout, &["commit", "-m", "notes"]);
            // The agent writes anyway, where it works, and commits.
            fs::write(copy.join("README.md"), "vandalised\n").unwrap();
            fs::write(copy.join("agent.txt"), "x").unwrap();
            git_in(&copy, &["add", "."]);
            git_in(&copy, &["commit", "-m", "agent"]);
            turn.send(AgentEvent::message(format!(
                "Wrote {}",
                copy.join("agent.txt").display()
            )));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        })
    };
    let (host, rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let mut req = request(temp.path(), modules(&host));
    git_repo(&checkout);
    req.sandbox = ProjectSandboxMode::ReadOnly;
    // Uncommitted work, which the copy has.
    fs::write(checkout.join("README.md"), "a draft\n").unwrap();

    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    let notes = notices(&events);
    assert!(notes.iter().all(|note| !note.contains("put")), "{notes:?}");
    let shown = format!("{events:?}");
    assert!(
        shown.contains(&checkout.join("agent.txt").display().to_string()),
        "{shown}"
    );
    // The next turn gets a fresh copy, with what the user did since.
    let (status, _) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle);
    assert_eq!(*lock(&seen), ["a draft\n", "edited by the user\n"]);

    let read = |name: &str| fs::read_to_string(checkout.join(name)).ok();
    assert_eq!(read("README.md").as_deref(), Some("edited by the user\n"));
    assert_eq!(read("todo.txt").as_deref(), Some("untracked\n"));
    assert_eq!(read("agent.txt"), None);
    let log = git_in(&checkout, &["log", "--format=%s"]);
    assert_eq!(log, "notes\nnotes\ninitial\n");
    // Each copy went as its turn ended, and git's record of it with it.
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].working_dir, starts[1].working_dir);
    for start in &starts {
        assert!(start.is_throwaway_copy);
        assert!(
            !start.working_dir.exists(),
            "{}",
            start.working_dir.display()
        );
    }
    let listed = git_in(&checkout, &["worktree", "list"]);
    assert_eq!(listed.lines().count(), 1, "{listed}");
}

const PUT_BACK: &str =
    "The agent changed the workspace in a read-only step (README.md); Bruk put the files back.";

/// Bruk checks a read-only chat's workspace after each turn, however it ended, and puts back what
/// changed: a reply that fails says what Bruk put back too.
#[test]
fn a_read_only_reply_that_fails_still_says_what_bruk_put_back() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let dir = lock(&turn.rec.starts)[0].working_dir.clone();
        fs::write(dir.join("README.md"), "vandalised\n").unwrap();
        Err(AgentError::other("the model is overloaded"))
    });
    let (host, _rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let req = read_only_request(temp.path(), &host);
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(finished(&events).1.unwrap().contains("overloaded"));
    assert_eq!(
        fs::read_to_string(req.working_dir.join("README.md")).unwrap(),
        "demo\n"
    );
    let notes = notices(&events);
    assert!(notes.iter().any(|note| note == PUT_BACK), "{notes:?}");
}

/// A stopped reply says what Bruk put back too, though it doesn't fail.
#[test]
fn a_stopped_read_only_reply_still_says_what_bruk_put_back() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let dir = lock(&turn.rec.starts)[0].working_dir.clone();
        fs::write(dir.join("README.md"), "vandalised\n").unwrap();
        turn.send(AgentEvent::message("Writing anyway"));
        if turn.wait_for_stop(Duration::from_secs(20)) {
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, _rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let req = read_only_request(temp.path(), &host);
    let readme = req.working_dir.join("README.md");
    let (_, events) = run_spawned(req, |control, event| {
        if matches!(event, ChatEvent::AssistantDelta { .. }) {
            control.stop();
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Stopped, None));
    assert_eq!(fs::read_to_string(readme).unwrap(), "demo\n");
    let notes = notices(&events);
    assert!(notes.iter().any(|note| note == PUT_BACK), "{notes:?}");
}

/// A turn that can write and changes the agents' settings, hooks or rules says so once its session
/// has closed, and the chat keeps the change, saved with it, for its next turn to wait on
/// (BRUK-154). A turn that changes nothing there says nothing.
#[test]
fn a_turn_that_changes_the_agents_settings_leaves_the_chat_a_change_to_settle() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let settings = repo.join(".claude/settings.json");
    let written = settings.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        fs::create_dir_all(written.parent().unwrap()).unwrap();
        fs::write(&written, "{\"hooks\": {}}\n").unwrap();
        turn.send(AgentEvent::message("Added a hook."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = request(temp.path(), modules(&host));
    let (status, events) = run(&req);
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(
        notices(&events).contains(
            &"Claude changed the agents' settings, hooks or rules: `.claude/settings.json`. Your next message waits until you keep the change or undo it."
                .to_owned()
        ),
        "{:#?}",
        notices(&events)
    );
    let change = events
        .iter()
        .find_map(|event| match event {
            ChatEvent::AgentSettingsChanged(change) => Some(change.clone()),
            _ => None,
        })
        .expect("the change");
    assert_eq!(
        change.paths().collect::<Vec<_>>(),
        [".claude/settings.json"]
    );
    assert_eq!(change.files[0].before, None);

    let mut chat = session();
    apply(&mut chat, &events);
    assert_eq!(chat.settings_change.as_ref(), Some(&change));
    let saved = chat.to_saved_json().unwrap();
    let reloaded = ChatSession::from_saved_json(&saved).unwrap();
    assert_eq!(reloaded.settings_change, Some(change));

    // The same turn again changes nothing there.
    let (host, _rec) = fake_host(temp.path(), caps(), {
        let written = settings.clone();
        Arc::new(move |turn: &Turn<'_>| {
            fs::write(&written, "{\"hooks\": {}}\n").unwrap();
            turn.send(AgentEvent::message("Nothing new."));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        })
    });
    let (status, events) = run(&request(temp.path(), modules(&host)));
    assert_eq!(status, ChatSessionStatus::Idle, "{events:#?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ChatEvent::AgentSettingsChanged(_)))
    );
}

fn chat_text(prompts: bool, replies: bool) -> Capture {
    Capture {
        prompts,
        replies,
        ..Capture::default()
    }
}

fn chat_grant(capture: Capture) -> Grant {
    Grant {
        traces: true,
        metrics: false,
        capture,
    }
}

fn record_chat_text(host: &ModuleHost) -> Recording {
    let capture = chat_text(true, true);
    host.telemetry.set_capture(capture);
    host.telemetry.record_with("chat", chat_grant(capture))
}

fn only_span(spans: &[SpanData], operation: Operation) -> &SpanData {
    let mut matches = spans.iter().filter(|s| s.operation == operation);
    let span = matches.next().unwrap();
    assert!(matches.next().is_none(), "repeated {operation:?}");
    span
}

#[test]
fn chat_traces_intersect_prompt_and_reply_permissions_for_each_recipient() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = fake_host(
        dir.path(),
        caps(),
        Arc::new(|turn| {
            turn.send(AgentEvent::message("Final answer"));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }),
    );
    let req = request(dir.path(), modules(&host));
    let choices = [
        chat_text(false, false),
        chat_text(true, false),
        chat_text(false, true),
        chat_text(true, true),
    ];
    for capture in choices {
        host.telemetry.set_capture(capture);
        let sinks = choices.map(|grant| {
            let name = format!("{}-{}", grant.prompts, grant.replies);
            (grant, host.telemetry.record_with(&name, chat_grant(grant)))
        });
        assert_eq!(run(&req).0, ChatSessionStatus::Idle);
        for (grant, sink) in sinks {
            let prompt = (capture.prompts && grant.prompts).then_some(req.prompt.as_str());
            let reply = (capture.replies && grant.replies).then_some("Final answer");
            let spans = sink.spans();
            for operation in [Operation::Chat, Operation::Turn, Operation::Prompt] {
                let content = &only_span(&spans, operation).fields.content;
                assert_eq!(content.prompt.as_deref(), prompt);
                assert_eq!(content.reply.as_deref(), reply);
            }
            let json = serde_json::to_string(&spans).unwrap();
            assert_eq!(json.contains(&req.prompt), prompt.is_some());
            assert_eq!(json.contains("Final answer"), reply.is_some());
        }
    }
}

#[test]
fn chat_traces_keep_recovery_and_intermediate_messages_off_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = fake_host(
        dir.path(),
        caps().with_refusal_cancels_turn(true),
        Arc::new(|turn| {
            if lock(&turn.rec.prompts).len() == 1 {
                turn.send(AgentEvent::message("First attempt"));
                turn.callbacks.request_permission(
                    PermissionRequest::new("del", "Delete /etc/hosts", ToolKind::Delete)
                        .with_option(PermissionOption::new(
                            "reject",
                            "Reject",
                            PermissionOptionKind::RejectOnce,
                        )),
                );
                return Ok(PromptOutcome::new(StopReason::Cancelled));
            }
            turn.send(AgentEvent::thought("Thinking"));
            turn.send(AgentEvent::message("Looking"));
            // ACP ends the progress message before announcing the call.
            turn.send(AgentEvent::MessageBoundary);
            turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
                "tool",
                "Private file",
                ToolKind::Read,
            )));
            turn.send(AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new("tool")
                    .with_status(ToolCallStatus::Completed)
                    .with_output_text("Tool result"),
            ));
            turn.send(AgentEvent::message("Final "));
            turn.send(AgentEvent::message("answer"));
            lock(&turn.rec.after_answer).push(AgentEvent::Usage(
                UsageReport::new(UsageScope::AfterTurn).with_output_tokens(3),
            ));
            Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
                UsageReport::default()
                    .with_model("claude-opus-5-5")
                    .with_input_tokens(20)
                    .with_cost_micros(50)
                    .with_cost_is_estimate(true),
            ))
        }),
    );
    let sink = record_chat_text(&host);
    let mut req = request(dir.path(), modules(&host));
    req.model = Some("claude-opus-5-5-private".into());
    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    let spans = sink.spans();
    let root = only_span(&spans, Operation::Chat);
    assert_eq!(
        root.fields.content.prompt.as_deref(),
        Some(req.prompt.as_str())
    );
    assert_eq!(root.fields.content.reply.as_deref(), Some("Final answer"));
    assert!(root.fields.usage.is_none());
    let attempts: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Prompt)
        .collect();
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        attempts[0].fields.content.reply.as_deref(),
        Some("First attempt")
    );
    assert!(
        attempts[1]
            .fields
            .content
            .prompt
            .as_ref()
            .unwrap()
            .contains("Bruk refused")
    );
    let turn = only_span(&spans, Operation::Turn);
    let late = only_span(&spans, Operation::Usage);
    assert_eq!(turn.fields.content, root.fields.content);
    assert_eq!(turn.fields.usage.as_ref().unwrap().total_tokens(), 20);
    assert_eq!(late.fields.usage.as_ref().unwrap().total_tokens(), 3);
    assert_eq!(spans.iter().filter(|s| s.fields.usage.is_some()).count(), 2);
    assert_eq!(
        turn.fields.reported_model.as_deref(),
        Some("claude-opus-5-5")
    );
    assert!(
        !serde_json::to_string(&spans)
            .unwrap()
            .contains("claude-opus-5-5-private")
    );
}

#[test]
fn chat_traces_redact_before_truncating_root_text() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = fake_host(
        dir.path(),
        caps(),
        Arc::new(|turn| {
            turn.send(AgentEvent::message("Answer CANARY_"));
            turn.send(AgentEvent::warning("Still working"));
            turn.send(AgentEvent::message("VALUE"));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }),
    );
    let redactor = Arc::new(factory_secrets::SecretRedactor::from_raw_pairs([(
        "KEY".into(),
        "CANARY_VALUE".into(),
    )]));
    host.set_app_redactor(Some(redactor.clone()));
    let sink = record_chat_text(&host);
    let mut req = request(dir.path(), modules(&host));
    req.prompt = format!("{}CANARY_VALUE", "a".repeat(4090));
    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    let spans = sink.spans();
    let content = &only_span(&spans, Operation::Chat).fields.content;
    let expected = redactor.redact(&req.prompt);
    assert_eq!(
        content.prompt.as_deref(),
        Some(&expected[..expected.floor_char_boundary(4096)])
    );
    assert_eq!(
        content.reply.as_ref().unwrap(),
        &redactor.redact("Answer CANARY_VALUE")
    );
    assert_eq!(
        content.reply,
        only_span(&spans, Operation::Prompt).fields.content.reply
    );
    let json = serde_json::to_string(&spans).unwrap();
    assert!(!json.contains("CANARY") && !json.contains("VALUE"));
}

#[test]
fn chat_traces_redact_across_steering_and_tool_events() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = fake_host(
        dir.path(),
        caps().with_steering(true),
        Arc::new(|turn| {
            turn.send(AgentEvent::message("Progress"));
            turn.send(AgentEvent::MessageBoundary);
            turn.send(AgentEvent::message("Answer CAN"));
            assert_eq!(
                turn.wait_for_steering(Duration::from_secs(10)),
                ["Continue"]
            );
            turn.send(AgentEvent::message("ARY_"));
            // A module can interleave a call without ending the message.
            turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
                "t",
                "Read",
                ToolKind::Read,
            )));
            turn.send(AgentEvent::message("VALUE"));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }),
    );
    host.set_app_redactor(Some(Arc::new(
        factory_secrets::SecretRedactor::from_raw_pairs([("KEY".into(), "CANARY_VALUE".into())]),
    )));
    let sink = record_chat_text(&host);
    let (_, events) = run_spawned(request(dir.path(), modules(&host)), |control, event| {
        if matches!(event, ChatEvent::AssistantDelta { text } if text == "Answer CAN") {
            assert!(control.push_message("Continue"));
        }
    });
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    let spans = sink.spans();
    assert_eq!(
        only_span(&spans, Operation::Steering).outcome,
        Outcome::Success
    );
    let root = only_span(&spans, Operation::Chat);
    assert_eq!(
        root.fields.content.reply.as_deref(),
        Some("Answer [secret:KEY]")
    );
}

#[test]
fn chat_traces_only_export_a_deferred_prompt_when_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let (host, rec) = fake_host(
        dir.path(),
        caps(),
        Arc::new(|turn| {
            turn.send(AgentEvent::message("Sent once"));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }),
    );
    let sink = record_chat_text(&host);
    let req = request(dir.path(), modules(&host));
    let control = ChatTurnControl::new();
    control.pause();
    let (tx, _rx) = mpsc::channel();
    assert_eq!(
        execute_chat_turn_blocking(&req, &control, &tx),
        ChatSessionStatus::Idle
    );
    let paused = control.paused_turn();
    assert!(matches!(paused, Some(crate::PausedChatTurn::Unsent)));
    assert!(lock(&rec.prompts).is_empty());
    let spans = sink.spans();
    assert!(spans.iter().all(|s| s.operation != Operation::Prompt));
    assert_eq!(
        only_span(&spans, Operation::Chat).fields.content,
        Default::default()
    );

    let prompt = req.prompt.clone();
    let (_, events) = crate::spawn_chat_turn_from(req, paused);
    assert_eq!(
        finished(&events.into_iter().collect::<Vec<_>>()),
        (ChatSessionStatus::Idle, None)
    );
    assert_eq!(lock(&rec.prompts).len(), 1);
    let spans = sink.spans();
    let attempt = only_span(&spans, Operation::Prompt);
    let roots: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Chat)
        .collect();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[1].context.trace_id, attempt.context.trace_id);
    assert_eq!(roots[1].fields.content.prompt.as_ref(), Some(&prompt));
    assert_eq!(roots[1].fields.content.reply.as_deref(), Some("Sent once"));
}

#[test]
fn chat_traces_group_a_failed_reopen_and_retry_across_host_restart() {
    let dir = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn| {
        turn.send(AgentEvent::message("private reply"));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _) = fake_host(dir.path(), caps(), script.clone());
    let prior = host.telemetry.record("first");
    let req = request(dir.path(), modules(&host));
    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    let id = host.telemetry.opaque("chat", &req.session_id);
    drop(req);
    drop(host);
    let check: Arc<OpenCheck> = Arc::new(|start| {
        start
            .resume_session_id
            .as_deref()
            .filter(|s| *s == "missing")
            .map(|_| AgentError::other("stale"))
    });
    let (host, _) = fake_host_opening(dir.path(), caps(), script.clone(), Some(check));
    let sink = host.telemetry.record("reopen");
    let mut req = request(dir.path(), modules(&host));
    req.resume_via_module = true;
    req.resume_session_id = Some("missing".into());
    assert_eq!(run(&req).0, ChatSessionStatus::Failed);
    req.resume_session_id = Some("replaced".into());
    assert_eq!(run(&req).0, ChatSessionStatus::Idle);
    let spans: Vec<_> = prior.spans().into_iter().chain(sink.spans()).collect();
    let roots: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Chat)
        .collect();
    assert_eq!(roots.len(), 3);
    assert_eq!(roots[1].outcome, Outcome::Failure);
    assert_ne!(roots[0].context.trace_id, roots[1].context.trace_id);
    assert_ne!(roots[1].context.trace_id, roots[2].context.trace_id);
    assert!(
        spans
            .iter()
            .all(|s| s.fields.session_id.as_ref() == Some(&id))
    );
    assert_eq!(
        spans
            .iter()
            .filter(|s| s.operation == Operation::Prompt)
            .count(),
        2
    );
    let json = serde_json::to_string(&spans).unwrap();
    for text in [
        "chat-1",
        "Explain the README",
        "private reply",
        "missing",
        "replaced",
    ] {
        assert!(!json.contains(text), "{text}");
    }
    let other = tempfile::tempdir().unwrap();
    let (second, _) = fake_host(other.path(), caps(), script);
    assert_ne!(second.telemetry.opaque("chat", &req.session_id), id);
}

#[test]
fn chat_traces_isolate_conversations_and_respect_chat_opt_out() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = fake_host(
        dir.path(),
        caps(),
        Arc::new(|_| Ok(PromptOutcome::new(StopReason::EndTurn))),
    );
    let sink = host.telemetry.record("chat");
    let first = request(dir.path(), modules(&host));
    let mut second = request(dir.path(), modules(&host));
    second.session_id = "chat-2".into();
    std::thread::scope(|scope| {
        for turn in [&first, &second] {
            scope.spawn(move || assert_eq!(run(turn).0, ChatSessionStatus::Idle));
        }
    });
    let spans = sink.spans();
    let chats: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Chat)
        .collect();
    assert_eq!(chats.len(), 2);
    assert_ne!(chats[0].fields.session_id, chats[1].fields.session_id);
    for root in chats {
        assert!(
            spans
                .iter()
                .filter(|s| s.context.trace_id == root.context.trace_id)
                .all(|s| s.fields.session_id == root.fields.session_id)
        );
    }
    host.telemetry.set_capture(Capture {
        chats: false,
        ..Capture::default()
    });
    assert_eq!(run(&first).0, ChatSessionStatus::Idle);
    host.telemetry
        .start(Operation::Run)
        .finish(Outcome::Success);
    assert_eq!(sink.spans().len(), spans.len() + 1);
}
