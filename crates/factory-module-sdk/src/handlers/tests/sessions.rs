use factory_module_api::{
    agent::{
        AgentDescriptor, AgentError, AgentEvent, AgentSession, AgentSessionCallbacks, AgentStatus,
        PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest,
        PromptOutcome, PromptRequest, SandboxMode, SessionConfigOption, SessionStartRequest,
        StopReason, ToolKind,
    },
    services::SessionEnvToken,
};

use super::*;

#[derive(Clone)]
struct Provider(mpsc::Sender<Arc<Fake>>);

impl Module for Provider {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.sessions"), "Sessions", "1")
            .with_agent_provider(self.descriptor().id)
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(self.clone())]
    }
}

impl AgentProvider for Provider {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("test"), "Test", "T")
    }

    fn status(&self, _: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Err(ModuleError::unsupported("status"))
    }

    fn open_session(
        &self,
        _: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let session = Arc::new(Fake {
            id: request.resume_session_id.unwrap_or_default(),
            callbacks,
            cancelled: CancelToken::new(),
            closed: CancelToken::new(),
        });
        self.0.send(session.clone()).unwrap();
        if request.replay_history {
            session.callbacks.on_event(AgentEvent::message("history"));
            session.callbacks.on_event(AgentEvent::MessageBoundary);
        }
        match session.id.as_str() {
            "opening" => assert!(cancel.wait_timeout(WAIT)),
            "fail" => {
                return Err(AgentError::AuthRequired {
                    message: "login".into(),
                });
            }
            _ => {}
        }
        Ok(session)
    }
}

struct Fake {
    id: String,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    cancelled: CancelToken,
    closed: CancelToken,
}

fn question() -> PermissionRequest {
    PermissionRequest::new("tool", "Run", ToolKind::Execute).with_option(PermissionOption::new(
        "once",
        "Once",
        PermissionOptionKind::AllowOnce,
    ))
}

impl AgentSession for Fake {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        vec![SessionConfigOption::new("mode", "Mode", &self.id)]
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        if request == PromptRequest::text("ask") {
            if self.callbacks.request_permission(question()) == PermissionDecision::Cancelled {
                return Ok(PromptOutcome::new(StopReason::Cancelled));
            }
        } else if request == PromptRequest::text("wait") {
            // Simulate an ACP dispatch loop holding state needed by the cancel hook.
            let lock = Arc::new(Mutex::new(()));
            let state = lock.clone();
            let _registration = cancel.on_cancel(move || drop(state.lock().unwrap()));
            {
                let _guard = lock.lock().unwrap();
                self.callbacks.on_event(AgentEvent::message("started"));
            }
            assert!(cancel.wait_timeout(WAIT));
            self.callbacks.on_event(AgentEvent::MessageBoundary);
            return Err(AgentError::Cancelled);
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.callbacks.on_event(AgentEvent::thought(note));
        Ok(())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.cancelled.cancel();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        assert!(!self.closed.is_cancelled());
        self.closed.cancel();
        Ok(())
    }
}

fn open(id: u64, resume: &str) -> Value {
    let request =
        SessionStartRequest::new("work", SandboxMode::ReadOnly, SessionEnvToken::new("env"))
            .with_resume_session_id(resume);
    json!({"id":"test","session":id,"request":request})
}

fn prompt(id: u64, text: &str) -> Value {
    json!({"session":id,"request":PromptRequest::text(text)})
}

fn call(peer: &Peer, method: &str, args: Value) -> Reply {
    peer.call(method, args, &CancelToken::new(), WAIT)
}

#[test]
fn session_handles_are_reserved_while_opening_and_revoke_retained_callbacks() {
    let (send, sessions) = mpsc::channel();
    let (events, received) = mpsc::channel();
    let host = connect_module(Provider(send), move |_, method, params, _| {
        assert_eq!(method, "session.on_event");
        events.send(params).unwrap();
        Ok(Value::Null)
    });
    let mut start = open(8, "saved");
    start["request"]["replay_history"] = json!(true);
    start["session_key"] = json!(123);
    assert_eq!(
        call(&host, "agent.open_session", start.clone()),
        Ok(json!({"session_id":"saved"}))
    );
    let saved = sessions.recv_timeout(WAIT).unwrap();
    assert_eq!(saved.callbacks.session_key(), Some(123));
    for event in [AgentEvent::message("history"), AgentEvent::MessageBoundary] {
        assert_eq!(
            received.recv_timeout(WAIT).unwrap(),
            json!({"session":8,"event":event})
        );
    }
    let handle = json!({"session":8});
    assert_eq!(
        call(&host, "agent.open_session", start),
        Err(RpcError::invalid())
    );
    assert_eq!(
        call(&host, "session.config_options", handle.clone()),
        Ok(json!(saved.config_options()))
    );
    assert_eq!(
        call(&host, "session.close", handle.clone()),
        Ok(Value::Null)
    );
    assert!(saved.closed.is_cancelled());
    assert_eq!(
        call(&host, "session.cancel", handle),
        Err(RpcError::invalid())
    );
    let err = call(&host, "agent.open_session", open(9, "fail")).unwrap_err();
    assert_eq!(
        err.decode(),
        Some(AgentError::AuthRequired {
            message: "login".into()
        })
    );
    let failed = sessions.recv_timeout(WAIT).unwrap();
    for session in [saved, failed] {
        session.callbacks.on_event(AgentEvent::message("late"));
        assert_eq!(
            session.callbacks.request_permission(question()),
            PermissionDecision::Cancelled
        );
    }
    assert!(received.try_recv().is_err());

    thread::scope(|scope| {
        let opening = scope.spawn(|| call(&host, "agent.open_session", open(10, "opening")));
        let late = sessions.recv_timeout(WAIT).unwrap();
        assert_eq!(
            call(&host, "agent.open_session", open(10, "another")),
            Err(RpcError::invalid())
        );
        call(&host, "session.close", json!({"session":10})).unwrap();
        assert_eq!(opening.join().unwrap(), Err(RpcError::cancelled()));
        assert!(late.closed.wait_timeout(WAIT));
    });
}

#[test]
fn a_question_allows_steering_other_sessions_and_stop_without_losing_the_next_turn() {
    let (send, sessions) = mpsc::channel();
    let (waiting, requests) = mpsc::channel();
    let first = CancelToken::new();
    let host = connect_module(Provider(send), move |_, method, params, cancel| {
        if method == "session.on_event" {
            assert_eq!(
                params,
                json!({"session":1,"event":AgentEvent::thought("note")})
            );
            return Ok(Value::Null);
        }
        assert_eq!(method, "session.request_permission");
        assert_eq!(params["request"], json!(question()));
        if params["session"] == 1 && !first.is_cancelled() {
            first.cancel();
            waiting.send(cancel.clone()).unwrap();
            assert!(cancel.wait_timeout(WAIT));
        }
        Ok(json!(PermissionDecision::selected("once")))
    });
    for id in [1, 2] {
        call(&host, "agent.open_session", open(id, "ready")).unwrap();
    }
    let first = sessions.recv_timeout(WAIT).unwrap();
    let second = sessions.recv_timeout(WAIT).unwrap();
    thread::scope(|scope| {
        let pending = scope.spawn(|| call(&host, "session.prompt", prompt(1, "ask")));
        let question = requests.recv_timeout(WAIT).unwrap();
        assert_eq!(
            call(&host, "session.prompt", prompt(1, "ask")),
            Err(RpcError::busy())
        );
        call(&host, "session.steer", json!({"session":1,"note":"note"})).unwrap();
        let finished = json!(PromptOutcome::new(StopReason::EndTurn));
        assert_eq!(
            call(&host, "session.prompt", prompt(2, "ask")),
            Ok(finished.clone())
        );
        call(&host, "session.cancel", json!({"session":1})).unwrap();
        assert!(question.wait_timeout(WAIT));
        assert!(first.cancelled.is_cancelled());
        assert!(!second.cancelled.is_cancelled());
        assert_eq!(
            pending.join().unwrap(),
            Ok(json!(PromptOutcome::new(StopReason::Cancelled)))
        );
        assert_eq!(
            call(&host, "session.prompt", prompt(1, "ask")),
            Ok(finished)
        );
    });
}

#[test]
fn failed_event_delivery_interrupts_the_provider_and_retires_the_stream() {
    let (send, sessions) = mpsc::channel();
    let (events, received) = mpsc::channel();
    let host = connect_module(Provider(send), move |_, _, params, _| {
        events.send(params).unwrap();
        Ok(json!(true))
    });
    call(&host, "agent.open_session", open(1, "ready")).unwrap();
    let session = sessions.recv_timeout(WAIT).unwrap();
    assert_eq!(
        call(&host, "session.prompt", prompt(1, "wait")),
        Err(RpcError::protocol())
    );
    assert_eq!(
        call(&host, "session.prompt", prompt(1, "again")),
        Err(RpcError::protocol())
    );
    assert_eq!(received.try_iter().count(), 1);
    call(&host, "session.close", json!({"session":1})).unwrap();
    assert!(session.closed.is_cancelled());
}

#[test]
fn disconnect_and_shutdown_cancel_running_calls_and_close_all_sessions() {
    for graceful in [false, true] {
        let (send, sessions) = mpsc::channel();
        let (started, event) = mpsc::channel();
        let host = connect_module(Provider(send), move |_, _, _, cancel| {
            started.send(cancel.clone()).unwrap();
            assert!(cancel.wait_timeout(WAIT));
            Ok(Value::Null)
        });
        for id in [1, 2] {
            call(&host, "agent.open_session", open(id, "ready")).unwrap();
        }
        thread::scope(|scope| {
            let active = scope.spawn(|| call(&host, "session.prompt", prompt(1, "wait")));
            let pending = event.recv_timeout(WAIT).unwrap();
            if graceful {
                call(&host, "module.shutdown", json!({})).unwrap();
            } else {
                host.close();
            }
            assert!(active.join().unwrap().is_err());
            assert!(pending.wait_timeout(WAIT));
            for _ in 0..2 {
                assert!(
                    sessions
                        .recv_timeout(WAIT)
                        .unwrap()
                        .closed
                        .wait_timeout(WAIT)
                );
            }
        });
    }
}

#[test]
fn malformed_arguments_never_reach_the_agent_and_unknown_answers_are_refused() {
    let (send, sessions) = mpsc::channel();
    let host = connect_module(Provider(send), |_, _, _, _| {
        Ok(json!(PermissionDecision::selected("unknown")))
    });
    let bad = |method, params| assert_eq!(call(&host, method, params), Err(RpcError::invalid()));
    for (field, value) in [
        ("session", json!(0)),
        ("session", json!(MAX_ID + 1)),
        ("session_key", json!("1")),
        ("request", json!([])),
    ] {
        let mut start = open(1, "");
        start[field] = value;
        bad("agent.open_session", start);
    }
    for (field, value) in [("env_token", json!("")), ("tool_policy", json!([]))] {
        let mut start = open(1, "");
        start["request"][field] = value;
        bad("agent.open_session", start);
    }
    assert!(sessions.try_recv().is_err());
    assert_eq!(
        call(&host, "agent.open_session", open(1, "")),
        Ok(json!({"session_id":""}))
    );
    bad("session.steer", json!({"session":1,"note":false}));
    bad("session.prompt", json!({"session":1,"request":[]}));
    assert_eq!(
        call(&host, "session.prompt", prompt(1, "ask")),
        Ok(json!(PromptOutcome::new(StopReason::Cancelled)))
    );
}
