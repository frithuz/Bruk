//! Exercise the session bridge through a provider that can keep callbacks and children alive.
use std::thread;

use factory_config::{SandboxNetworkPolicy, SandboxRequestAnswer};
use factory_module_api::{
    AgentProviderId,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, FileDiff, FileLocation, InstallStatus,
        PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest, PlanEntry,
        PromptContent, PromptOutcome, PromptRequest, SandboxMode, SessionConfigOption,
        SessionStartRequest, StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind,
        ToolPolicy, UsageReport, UsageScope,
    },
    services::{PipedProcess, ProcessEnvMode, SessionEnvToken},
};
use factory_modules::{
    HostSession, PermissionAnswer, PermissionPrompt, PermissionPrompter, PromptSettled,
    SessionEnvironment, SessionRequest, TurnError, TurnOutcome,
};

use super::*;

const AGENT: &str = "scribe";
const MASK: &str = "[secret:API_KEY]";

pub(super) struct Kit;

impl Module for Kit {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.sessions"), "Sessions", "1")
            .with_capability(Capability::process())
            .with_capability(Capability::Secrets)
            .with_agent_provider(AgentProviderId::from_static(AGENT))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(Scribe::default())]
    }
}

#[derive(Default)]
struct Scribe {
    retained: Mutex<Option<Retained>>,
}

struct Retained {
    callbacks: Arc<dyn AgentSessionCallbacks>,
    token: SessionEnvToken,
    child: Box<dyn PipedProcess>,
}

impl AgentProvider for Scribe {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static(AGENT), "Scribe", "S").with_capabilities(
            AgentCapabilities::new()
                .with_cancel(true)
                .with_steering(true)
                .with_session_load(true)
                .with_command_sandbox(true),
        )
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        // Asked again after the opening call failed or the host closed the session.
        if let Some(old) = self.retained.lock().unwrap().take() {
            assert!(matches!(
                ctx.environment().project_plain_vars(&old.token),
                Err(ModuleError::NotFound { .. })
            ));
            assert!(old.child.try_wait().is_err());
            assert!(old.child.take_stdout().unwrap().read(&mut [0]).is_err());
            old.callbacks.on_event(AgentEvent::warning("late"));
            assert_eq!(
                old.callbacks.request_permission(network()),
                PermissionDecision::Cancelled
            );
        }
        Ok(AgentStatus::new(
            InstallStatus::installed("1"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        assert!(callbacks.session_key().is_some());
        let vars = ctx.environment().project_plain_vars(&request.env_token)?;
        assert_eq!(vars["REGION"], "eu");
        if request.sandbox_mode == SandboxMode::ReadOnly {
            assert!(request.is_throwaway_copy);
            fs::write(request.working_dir.join("scratch"), "copy only").unwrap();
        }
        if request.replay_history {
            assert_eq!(request.resume_session_id.as_deref(), Some("existing"));
            callbacks.on_event(AgentEvent::message(format!("history {OWNED}")));
        }
        if let Some(mode) = request.model.as_deref() {
            // Leave the child alive even on a failed open. The host owns cleanup.
            let spec = process::fake("idle")
                .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()));
            let child = ctx.process().spawn_piped(spec, cancel)?;
            callbacks.on_event(AgentEvent::warning(child.pid().to_string()));
            *self.retained.lock().unwrap() = Some(Retained {
                callbacks: callbacks.clone(),
                token: request.env_token,
                child,
            });
            match mode {
                "fail" => return Err(AgentError::protocol(format!("open failed {OWNED}"))),
                "cancel" => {
                    assert_eq!(
                        callbacks.request_permission(network()),
                        PermissionDecision::Cancelled
                    );
                    assert!(cancel.wait_timeout(WAIT));
                    return Err(AgentError::Cancelled);
                }
                "hold" => {}
                _ => unreachable!(),
            }
        }
        Ok(Arc::new(Session {
            ctx: ctx.clone(),
            id: request.resume_session_id.unwrap_or_else(|| "new".into()),
            callbacks,
            cancelled: CancelToken::new(),
        }))
    }
}

struct Session {
    ctx: ModuleContext,
    id: String,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    cancelled: CancelToken,
}

fn permission(id: &str, kind: ToolKind) -> PermissionRequest {
    PermissionRequest::new(id, format!("{id} {OWNED}"), kind)
        .with_option(PermissionOption::new(
            "yes",
            "Yes",
            PermissionOptionKind::AllowOnce,
        ))
        .with_option(PermissionOption::new(
            "no",
            "No",
            PermissionOptionKind::RejectOnce,
        ))
}

fn network() -> PermissionRequest {
    permission("network", ToolKind::Other).with_network_host("example.test")
}

fn usage() -> UsageReport {
    UsageReport::new(UsageScope::Turn)
        .with_input_tokens(13)
        .with_output_tokens(5)
}

fn metadata(secret: &str) -> [AgentEvent; 4] {
    [
        AgentEvent::ToolCallStarted(
            ToolCall::new("tool", "Read", ToolKind::Read).with_raw_input(json!({"key": secret})),
        ),
        AgentEvent::Usage(usage()),
        AgentEvent::PlanUpdated {
            entries: vec![PlanEntry::new(secret)],
        },
        AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("tool")
                .with_status(ToolCallStatus::Completed)
                .with_output_text(secret)
                .with_diff(FileDiff::new("file", secret)),
        ),
    ]
}

impl AgentSession for Session {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        vec![SessionConfigOption::new("mode", "Mode", "interactive")]
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let [PromptContent::Text { text }] = request.content.as_slice() else {
            unreachable!()
        };
        let send = |event| self.callbacks.on_event(event);
        let ask = |request| self.callbacks.request_permission(request);
        match text.as_str() {
            "stream" => {
                send(AgentEvent::message(format!("answer {}", &OWNED[..6])));
                send(AgentEvent::thought(format!("mind {}", &OWNED[..9])));
                for event in metadata(OWNED) {
                    send(event);
                }
                send(AgentEvent::thought(&OWNED[9..]));
                send(AgentEvent::ThoughtBoundary);
                send(AgentEvent::message(&OWNED[6..]));
            }
            "policy" => {
                let edit =
                    permission("edit", ToolKind::Edit).with_location(FileLocation::new("file"));
                let read = permission("read", ToolKind::Read).with_tool_name("Read");
                for request in [edit, network(), read] {
                    let tool = request.tool_call_id.clone();
                    let PermissionDecision::Selected { option_id } = ask(request) else {
                        unreachable!()
                    };
                    send(AgentEvent::message(format!("{tool}={option_id} ")));
                }
            }
            "ask" => match ask(network()) {
                PermissionDecision::Selected { option_id } => send(AgentEvent::message(option_id)),
                PermissionDecision::Cancelled => {
                    assert!(self.cancelled.wait_timeout(WAIT));
                    return Ok(PromptOutcome::new(StopReason::Cancelled));
                }
                _ => unreachable!(),
            },
            "quiet" => {
                assert!(self.cancelled.wait_timeout(WAIT));
                return Ok(PromptOutcome::new(StopReason::Cancelled));
            }
            "wait" => {
                send(AgentEvent::Usage(usage()));
                assert!(cancel.wait_timeout(WAIT));
                return Err(AgentError::Cancelled);
            }
            _ => unreachable!(),
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        if note == "disconnect" {
            std::process::exit(27);
        }
        // Use the context captured at open, even while the prompt is awaiting permission.
        match self.ctx.secrets().get_picked("key") {
            Ok(Some(key)) => assert_eq!(key.expose(), PICKED),
            Err(ModuleError::Denied { .. }) => {
                return Err(AgentError::AuthRequired {
                    message: "Missing project credential".into(),
                });
            }
            other => panic!("unexpected project pick {other:?}"),
        }
        self.callbacks.on_event(AgentEvent::warning(note));
        Ok(())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.cancelled.cancel();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        self.cancel()
    }
}

fn request(dir: &Path, mode: SandboxMode) -> SessionRequest {
    SessionRequest::new(AgentProviderId::from_static(AGENT), dir, mode).with_environment(
        SessionEnvironment::new()
            .with_plain_var("REGION", "eu")
            .with_secret("API_KEY", OWNED),
    )
}

fn open(
    host: &ModuleHost,
    request: SessionRequest,
) -> (Arc<HostSession>, mpsc::Receiver<AgentEvent>) {
    let (send, events) = mpsc::channel();
    let startup = CancelToken::new();
    let session = host
        .open_session(
            request,
            Arc::new(move |event| send.send(event).unwrap()),
            &startup,
        )
        .unwrap();
    // Startup cancellation must no longer affect this session or its project access.
    startup.cancel();
    (Arc::new(session), events)
}

fn prompt(
    session: &Arc<HostSession>,
    command: &'static str,
    cancel: CancelToken,
) -> mpsc::Receiver<Result<TurnOutcome, TurnError>> {
    let (done, result) = mpsc::channel();
    let session = session.clone();
    thread::spawn(move || {
        let _ = done.send(session.prompt(PromptRequest::text(command), &cancel));
    });
    result
}

fn streaming(host: &ModuleHost, dir: &Path) -> Vec<AgentEvent> {
    let (session, events) = open(
        host,
        request(dir, SandboxMode::WorkspaceWrite)
            .with_resume_session_id("existing")
            .with_replay_history(true),
    );
    assert_eq!(session.session_id(), "existing");
    assert_eq!(
        session.config_options(),
        [SessionConfigOption::new("mode", "Mode", "interactive")]
    );
    assert_eq!(
        events.try_recv().unwrap(),
        AgentEvent::message(format!("history {MASK}"))
    );
    assert_eq!(events.try_recv().unwrap(), AgentEvent::MessageBoundary);

    let turn = session
        .prompt(PromptRequest::text("stream"), &CancelToken::new())
        .unwrap();
    assert_eq!(turn.usage, Some(usage()));
    assert_eq!(turn.message_text, format!("answer {MASK}"));
    let events: Vec<_> = events.try_iter().collect();
    let mut thought = String::new();
    let mut answer = String::new();
    let mut other = vec![];
    for event in &events {
        match event {
            AgentEvent::ThoughtChunk { text } => thought.push_str(text),
            AgentEvent::MessageChunk { text } => answer.push_str(text),
            event => other.push(event.clone()),
        }
    }
    assert_eq!(answer, turn.message_text);
    assert_eq!(thought, format!("mind {MASK}"));
    assert_eq!(other[..4], metadata(MASK));
    assert_eq!(
        other[4..],
        [AgentEvent::ThoughtBoundary, AgentEvent::MessageBoundary]
    );
    session.close();
    assert_eq!(
        session
            .prompt(PromptRequest::text("stream"), &CancelToken::new())
            .unwrap_err()
            .error,
        HostError::SessionClosed
    );
    events
}

fn policy(host: &ModuleHost, dir: &Path) {
    // An in-workspace edit, a network request and a read on the deny list.
    for (mode, expected) in [
        (SandboxMode::ReadOnly, "edit=no network=no read=no"),
        (SandboxMode::WorkspaceWrite, "edit=yes network=no read=no"),
        (SandboxMode::FullAccess, "edit=yes network=yes read=no"),
    ] {
        let (session, events) = open(
            host,
            request(dir, mode).with_tool_policy(ToolPolicy::new(Vec::<String>::new(), ["Read"])),
        );
        let outcome = session
            .prompt(PromptRequest::text("policy"), &CancelToken::new())
            .unwrap();
        assert_eq!(outcome.message_text.trim(), expected, "{mode:?}");
        assert_eq!(outcome.refusals.len(), expected.matches("no").count());
        assert_redacted(&format!(
            "{outcome:?} {:?}",
            events.try_iter().collect::<Vec<_>>()
        ));
        session.close();
        assert!(!dir.join("scratch").exists());
    }
}

#[derive(Clone)]
struct Questions {
    shown: mpsc::Sender<PermissionPrompt>,
    settled: mpsc::Sender<(String, PromptSettled)>,
}

impl PermissionPrompter for Questions {
    fn show(&self, prompt: &PermissionPrompt) {
        self.shown.send(prompt.clone()).unwrap();
    }

    fn settled(&self, id: &str, how: PromptSettled) {
        self.settled.send((id.to_owned(), how)).unwrap();
    }
}

fn asking(dir: &Path, questions: Questions) -> SessionRequest {
    request(dir, SandboxMode::WorkspaceWrite)
        .with_network_policy(SandboxNetworkPolicy {
            network_requests: SandboxRequestAnswer::Ask,
            ..SandboxNetworkPolicy::default()
        })
        .with_permission_prompter(Arc::new(questions))
        .with_permission_timeout(WAIT * 2)
}

fn simultaneous(host: &ModuleHost, dir: &Path) {
    let (shown, questions) = mpsc::channel();
    let (settled, answers) = mpsc::channel();
    let broker = Questions { shown, settled };
    host.set_picked_secret(&Kit.manifest().id, PROJECT, "credential", Some("key"))
        .unwrap();
    let (first, events) = open(host, asking(dir, broker.clone()).with_project_id(7));
    let pending = prompt(&first, "ask", CancelToken::new());
    let question = questions.recv_timeout(WAIT).unwrap();
    assert_eq!(question.title, format!("network {MASK}"));

    // Same provider, session id and tool call id. The handles alone distinguish them.
    let (second, _events) = open(host, asking(dir, broker).with_project_id(8));
    assert_eq!(first.session_id(), second.session_id());
    let other = prompt(&second, "ask", CancelToken::new());
    let next = questions.recv_timeout(WAIT).unwrap();
    assert_ne!(next.id, question.id);
    assert!(host.status(AGENT).unwrap().is_ready());
    assert!(matches!(
        second.steer("change course"),
        Err(HostError::Agent(AgentError::AuthRequired { .. }))
    ));
    first.steer("change course").unwrap();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        AgentEvent::warning("change course")
    );

    assert!(host.answer_permission(&next.id, PermissionAnswer::AllowOnce));
    assert_eq!(
        other.recv_timeout(WAIT).unwrap().unwrap().message_text,
        "yes"
    );
    assert_eq!(
        answers.recv_timeout(WAIT).unwrap(),
        (next.id, PromptSettled::Allowed)
    );
    assert!(matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty)));
    first.stop(WAIT);
    assert_eq!(
        pending.recv_timeout(WAIT).unwrap().unwrap().stop_reason,
        StopReason::Cancelled
    );
    assert_eq!(
        answers.recv_timeout(WAIT).unwrap(),
        (question.id.clone(), PromptSettled::Withdrawn)
    );
    first.close();

    let other = prompt(&second, "ask", CancelToken::new());
    let next = questions.recv_timeout(WAIT).unwrap();
    assert!(!host.answer_permission(&question.id, PermissionAnswer::AllowOnce));
    assert!(host.answer_permission(&next.id, PermissionAnswer::Deny));
    assert_eq!(
        other.recv_timeout(WAIT).unwrap().unwrap().message_text,
        "no"
    );
    assert_eq!(
        answers.recv_timeout(WAIT).unwrap(),
        (next.id, PromptSettled::Denied)
    );
    second.close();
}

fn cancellation(host: &ModuleHost, dir: &Path) {
    let (session, events) = open(host, request(dir, SandboxMode::WorkspaceWrite));
    let cancel = CancelToken::new();
    let pending = prompt(&session, "wait", cancel.clone());
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        AgentEvent::Usage(usage())
    );
    cancel.cancel();
    let error = pending.recv_timeout(WAIT).unwrap().unwrap_err();
    assert_eq!(error.error, HostError::Agent(AgentError::Cancelled));
    assert_eq!(error.usage.as_deref(), Some(&usage()));
    session.close();

    let limit = Duration::from_millis(100);
    let (session, _events) = open(
        host,
        request(dir, SandboxMode::WorkspaceWrite).with_quiet_timeout(limit),
    );
    let pending = prompt(&session, "quiet", CancelToken::new());
    assert_eq!(
        pending.recv_timeout(WAIT).unwrap().unwrap().stop_reason,
        StopReason::Cancelled
    );
    assert_eq!(session.went_quiet(), Some(limit));
    session.close();
}

fn child(events: &mpsc::Receiver<AgentEvent>) -> u32 {
    let AgentEvent::Warning { message } = events.recv_timeout(WAIT).unwrap() else {
        unreachable!()
    };
    message.parse().unwrap()
}

fn cleanup(host: &ModuleHost, dir: &Path) {
    #[cfg(unix)]
    let mut retired = Vec::new();
    for mode in ["fail", "hold", "cancel"] {
        let (send, events) = mpsc::channel();
        let (shown, questions) = mpsc::channel();
        let (settled, answers) = mpsc::channel();
        let request = asking(dir, Questions { shown, settled }).with_model(mode);
        let cancel = CancelToken::new();
        let opened = thread::scope(|scope| {
            let opening = scope.spawn(|| {
                host.open_session(
                    request,
                    Arc::new(move |event| send.send(event).unwrap()),
                    &cancel,
                )
            });
            if mode == "cancel" {
                let question = questions.recv_timeout(WAIT).unwrap();
                cancel.cancel();
                assert_eq!(
                    answers.recv_timeout(WAIT).unwrap(),
                    (question.id.clone(), PromptSettled::Withdrawn)
                );
                assert!(!host.answer_permission(&question.id, PermissionAnswer::AllowOnce));
            }
            opening.join().unwrap()
        });
        let _pid = child(&events);
        match opened {
            Err(HostError::Agent(AgentError::Cancelled)) if mode == "cancel" => {}
            Err(HostError::Agent(AgentError::Protocol { message })) if mode == "fail" => {
                assert_eq!(message, format!("open failed {MASK}"));
            }
            Ok(session) if mode == "hold" => {
                #[cfg(unix)]
                assert!(process::alive(_pid));
                session.close();
            }
            _ => panic!("unexpected open result for {mode}"),
        }
        // Probe stale handles before the provider drops them, while the peer is still live.
        let status = host
            .status(AGENT)
            .unwrap_or_else(|err| panic!("probing {mode}: {err}"));
        assert!(status.is_ready());
        assert!(events.try_recv().is_err(), "received a late callback");
        #[cfg(unix)]
        retired.push((_pid, mode));
    }
    #[cfg(unix)]
    for (pid, mode) in retired {
        process::assert_reaped(pid, mode);
    }

    // Lose the peer with both a live child and an unanswered permission question.
    let (shown, questions) = mpsc::channel();
    let (settled, answers) = mpsc::channel();
    let (session, events) = open(
        host,
        asking(dir, Questions { shown, settled }).with_model("hold"),
    );
    let _pid = child(&events);
    let turn = prompt(&session, "ask", CancelToken::new());
    let question = questions.recv_timeout(WAIT).unwrap();
    assert!(session.steer("disconnect").is_err());
    assert!(turn.recv_timeout(WAIT).unwrap().is_err());
    assert_eq!(
        answers.recv_timeout(WAIT).unwrap(),
        (question.id.clone(), PromptSettled::Withdrawn)
    );
    assert!(!host.answer_permission(&question.id, PermissionAnswer::AllowOnce));
    #[cfg(unix)]
    process::assert_reaped(_pid, "disconnect");
    assert!(session.is_closed());
}

fn exercise(remote: bool) -> Vec<AgentEvent> {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("workspace");
    fs::create_dir(&work).unwrap();
    // The read-only fallback needs a checkout with a HEAD for its throwaway worktree.
    for args in [
        &["init", "--quiet"][..],
        &["commit", "--quiet", "--allow-empty", "-m", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&work)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.test",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path()).with_picked_secrets(Arc::new(Window::default())),
        if remote { vec![] } else { vec![Arc::new(Kit)] },
    ));
    if remote {
        install(&host, temp.path(), "sessions-peer", &Kit);
        start_peer(&host);
    }
    let events = streaming(&host, &work);
    policy(&host, &work);
    simultaneous(&host, &work);
    cancellation(&host, &work);
    if remote {
        cleanup(&host, &work);
    }
    assert_eq!(host.cancel_all_sessions(), 0);
    host.shutdown();
    events
}

pub(super) fn parity() {
    assert_eq!(exercise(false), exercise(true));
}
