//! The ACP client's sessions against the fake agent: opening, reopening, turns, permissions,
//! Stop, steering, usage and errors.

use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    choices::SessionChoices,
    client::{AcpAdapter, AcpConnection, AcpSession, ClientOptions, EventFilter, SessionOptions},
    instructions::{self, RepoInstructions},
    testing::{FakeAcpAgent, FakeTurnEnd},
};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentEvent, AgentSession, McpServerConfig, McpServerState, McpServerTransport,
        PermissionDecision, PermissionOptionKind, PermissionRequest, PromptRequest, SandboxMode,
        SessionStartRequest, StopReason, ToolKind, UsageScope,
    },
    services::{ProcessSpec, SessionEnvToken},
    settings::SelectChoice,
    testing::RecordingSessionCallbacks,
};
use serde_json::{Map, Value, json};

const WAIT: Duration = Duration::from_secs(10);

/// An adapter with a little of everything an agent module sets.
struct TestAdapter;

impl AcpAdapter for TestAdapter {
    fn label(&self) -> &str {
        "Fake"
    }

    fn session_meta(&self, _open: &factory_acp::client::SessionOpen<'_>) -> Map<String, Value> {
        let mut meta = Map::new();
        meta.insert("fake".to_owned(), json!({ "strict": true }));
        meta
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(
            match request.sandbox_mode {
                SandboxMode::ReadOnly => "read-only",
                SandboxMode::WorkspaceWrite => "workspace-write",
                _ => "default",
            }
            .to_owned(),
        )
    }

    fn steering_meta(&self) -> Option<Map<String, Value>> {
        let mut meta = Map::new();
        meta.insert(
            "steering".to_owned(),
            json!({ "idleBehavior": "promptRequired" }),
        );
        Some(meta)
    }

    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        let input = &raw["toolCall"]["rawInput"];
        let request = match input["host"].as_str() {
            Some(host) => request.with_network_host(host),
            None => request,
        };
        if input["escalate"] == true {
            request.with_escapes_sandbox(true)
        } else {
            request
        }
    }

    fn cost_is_estimate(&self) -> bool {
        true
    }
}

fn connect(agent: &FakeAcpAgent) -> Arc<AcpConnection> {
    connect_with(agent, Arc::new(TestAdapter))
}

fn connect_with(agent: &FakeAcpAgent, adapter: Arc<dyn AcpAdapter>) -> Arc<AcpConnection> {
    let options = ClientOptions::new("1.2.3")
        .with_terminal_auth(true)
        .with_session_notices(true)
        .with_boolean_config_options(true)
        .with_elicitation_url(true)
        .with_cancel_grace(Duration::from_secs(2))
        .with_shutdown_grace(Duration::from_millis(200));
    AcpConnection::spawn(
        &agent.context(),
        ProcessSpec::new("fake-agent").with_env("FAKE_HOME", "/data/fake"),
        options,
        adapter,
        &CancelToken::new(),
    )
    .expect("the fake agent starts")
}

/// A connection that gives the agent `timeout` to answer each setup request, opening a session
/// included.
fn connect_with_timeout(agent: &FakeAcpAgent, timeout: Duration) -> Arc<AcpConnection> {
    let options = ClientOptions::new("1.2.3")
        .with_session_notices(true)
        .with_request_timeout(timeout)
        .with_cancel_grace(Duration::from_millis(200))
        .with_shutdown_grace(Duration::from_millis(200));
    AcpConnection::spawn(
        &agent.context(),
        ProcessSpec::new("fake-agent"),
        options,
        Arc::new(TestAdapter),
        &CancelToken::new(),
    )
    .expect("the fake agent starts")
}

fn stdio_server(name: &str) -> McpServerConfig {
    McpServerConfig::new(
        name,
        McpServerTransport::Stdio {
            command: format!("{name}-mcp"),
            args: Vec::new(),
            env: Default::default(),
        },
    )
}

fn request(sandbox: SandboxMode) -> SessionStartRequest {
    SessionStartRequest::new("/w/project", sandbox, SessionEnvToken::new("run-1/step-1"))
}

fn open(
    connection: &Arc<AcpConnection>,
    request: &SessionStartRequest,
    callbacks: &Arc<RecordingSessionCallbacks>,
) -> Arc<AcpSession> {
    connection
        .open_session(
            request,
            callbacks.clone(),
            SessionOptions::new(),
            &CancelToken::new(),
        )
        .expect("the session opens")
}

fn config_sets(agent: &FakeAcpAgent) -> Vec<(String, Value)> {
    agent
        .received("session/set_config_option")
        .iter()
        .map(|set| {
            (
                set["configId"].as_str().unwrap().to_owned(),
                set["value"].clone(),
            )
        })
        .collect()
}

fn turn_in_background(
    session: &Arc<AcpSession>,
    prompt: &str,
    cancel: &CancelToken,
) -> thread::JoinHandle<Result<factory_module_api::agent::PromptOutcome, AgentError>> {
    let session = session.clone();
    let prompt = PromptRequest::text(prompt);
    let cancel = cancel.clone();
    thread::spawn(move || session.prompt(prompt, &cancel))
}

#[test]
fn initialize_names_bruk_and_advertises_the_requested_capabilities() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);

    let init = &agent.received("initialize")[0];
    assert_eq!(init["protocolVersion"], 1);
    assert_eq!(init["clientInfo"]["name"], "bruk");
    assert_eq!(init["clientInfo"]["version"], "1.2.3");
    let capabilities = &init["clientCapabilities"];
    assert_eq!(capabilities["_meta"]["terminal-auth"], true);
    assert_eq!(capabilities["session"]["notices"], json!({}));
    assert_eq!(
        capabilities["session"]["configOptions"],
        json!({ "boolean": {} })
    );
    assert_eq!(capabilities["elicitation"]["url"], json!({}));
    assert_eq!(capabilities["terminal"], false);

    let info = connection.agent_info();
    assert_eq!(info.name.as_deref(), Some("fake-agent"));
    assert_eq!(info.version.as_deref(), Some("1.0.0"));
    assert!(info.load_session && info.resume_session && info.close_session);
    assert!(info.prompt_images && !info.prompt_audio);
    assert!(info.logout && !info.auth_status);

    // The agent was started through the host's process service, with the module's spec.
    let spawned = agent.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(
        spawned[0].env.get("FAKE_HOME").map(String::as_str),
        Some("/data/fake")
    );
}

#[test]
fn clients_advertise_nothing_optional_by_default() {
    let agent = FakeAcpAgent::new();
    let _connection = AcpConnection::spawn(
        &agent.context(),
        ProcessSpec::new("fake-agent"),
        ClientOptions::new("1.0.0"),
        Arc::new(factory_acp::client::StandardAdapter),
        &CancelToken::new(),
    )
    .unwrap();
    let capabilities = &agent.received("initialize")[0]["clientCapabilities"];
    assert!(capabilities.get("_meta").is_none());
    assert!(capabilities.get("session").is_none());
    assert!(capabilities.get("elicitation").is_none());
}

#[test]
fn new_sessions_get_the_system_prompt_meta_servers_and_settings() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_system_instructions("Be brief.")
        .with_model("small")
        .with_reasoning_effort("high")
        .with_config_override("fast", true)
        .with_additional_dir("/attachments")
        .with_mcp_server(McpServerConfig::new(
            "linear",
            McpServerTransport::Stdio {
                command: "npx".into(),
                args: vec!["linear-mcp".into()],
                env: [("LINEAR_TOKEN".to_owned(), "lin_123".to_owned())].into(),
            },
        ));
    let session = open(&connection, &request, &callbacks);
    assert_eq!(session.session_id(), "sess-1");

    let new = &agent.received("session/new")[0];
    assert_eq!(new["cwd"], "/w/project");
    assert_eq!(
        new["systemPrompt"],
        json!({ "mode": "append", "content": [{ "type": "text", "text": "Be brief." }] })
    );
    assert_eq!(new["_meta"]["fake"]["strict"], true);
    assert_eq!(new["additionalDirectories"], json!(["/attachments"]));
    assert_eq!(
        new["mcpServers"],
        json!([{ "name": "linear", "command": "npx", "args": ["linear-mcp"],
                 "env": [{ "name": "LINEAR_TOKEN", "value": "lin_123" }] }])
    );

    // The mode first (required), then model, effort and the boolean override.
    assert_eq!(
        config_sets(&agent),
        [
            ("mode".to_owned(), json!("read-only")),
            ("model".to_owned(), json!("small")),
            ("effort".to_owned(), json!("high")),
            ("fast".to_owned(), json!(true)),
        ]
    );
    assert_eq!(
        agent.received("session/set_config_option")[3]["type"],
        "boolean"
    );
    assert_eq!(
        agent.session_option("sess-1", "mode"),
        Some(json!("read-only"))
    );
    assert_eq!(session.current_mode().as_deref(), Some("read-only"));
    let model = session
        .config_options()
        .into_iter()
        .find(|option| option.id == "model")
        .unwrap();
    assert_eq!(model.current_value, "small");
    assert_eq!(model.category.as_deref(), Some("model"));
    assert_eq!(model.choices.len(), 2);
    assert!(callbacks.events().is_empty(), "{:?}", callbacks.events());
}

#[test]
fn a_turn_streams_its_reply_with_a_boundary_and_ends() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connection,
        &request(SandboxMode::WorkspaceWrite),
        &callbacks,
    );

    let outcome = session
        .prompt(
            PromptRequest::text("hello").with_steering("and quickly"),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.usage, None);
    assert_eq!(callbacks.message_text(), "You said: hello\nand quickly");
    assert_eq!(
        callbacks.events(),
        [
            AgentEvent::message("You said: hello\nand quickly"),
            AgentEvent::MessageBoundary
        ]
    );
    assert_eq!(
        agent.received("session/prompt")[0]["prompt"],
        json!([{ "type": "text", "text": "hello" }, { "type": "text", "text": "and quickly" }])
    );
    assert_eq!(
        agent.session_history("sess-1"),
        [
            ("user".to_owned(), "hello\nand quickly".to_owned()),
            (
                "agent".to_owned(),
                "You said: hello\nand quickly".to_owned()
            )
        ]
    );
}

#[test]
fn closing_the_session_closes_it_and_stops_the_agent() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    session.close().unwrap();
    assert_eq!(agent.received("session/close")[0]["sessionId"], "sess-1");
    assert!(connection.has_ended());
    assert!(matches!(
        session.prompt(PromptRequest::text("again"), &CancelToken::new()),
        Err(AgentError::Other { .. })
    ));
}

#[test]
fn reopening_prefers_resume_and_sets_everything_again() {
    let agent = FakeAcpAgent::new();
    agent.add_session("old-1", &[("user", "hi"), ("agent", "hello")], 0.5);
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_model("small")
        .with_system_instructions("Be brief.")
        .with_resume_session_id("old-1");
    let session = open(&connection, &request, &callbacks);

    assert_eq!(session.session_id(), "old-1");
    assert!(
        agent
            .log()
            .contains("session_id=old-1 acp.session.opened method=session/resume")
    );
    assert!(agent.log().contains("acp.agent.started"));
    assert!(agent.received("session/load").is_empty());
    let resume = &agent.received("session/resume")[0];
    assert_eq!(resume["sessionId"], "old-1");
    assert_eq!(resume["systemPrompt"]["content"][0]["text"], "Be brief.");
    assert_eq!(resume["_meta"]["fake"]["strict"], true);
    // The agent put its options back to the defaults; the client set them again.
    assert_eq!(
        agent.session_option("old-1", "mode"),
        Some(json!("read-only"))
    );
    assert_eq!(agent.session_option("old-1", "model"), Some(json!("small")));
    assert!(callbacks.message_text().is_empty());
}

#[test]
fn loading_replays_history_only_when_asked() {
    let agent =
        FakeAcpAgent::new().with_capabilities(json!({ "sessionCapabilities": { "resume": null } }));
    agent.add_session("old-1", &[("user", "hi"), ("agent", "hello")], 0.0);
    agent.add_session("old-2", &[("user", "hi"), ("agent", "hello")], 0.0);
    let connection = connect(&agent);
    assert!(!connection.agent_info().resume_session);

    let quiet = Arc::new(RecordingSessionCallbacks::new());
    let _session = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_resume_session_id("old-1"),
        &quiet,
    );
    assert_eq!(agent.received("session/load").len(), 1);
    assert!(quiet.events().is_empty(), "{:?}", quiet.events());

    let replayed = Arc::new(RecordingSessionCallbacks::new());
    let _session = open(
        &connection,
        &request(SandboxMode::ReadOnly)
            .with_resume_session_id("old-2")
            .with_replay_history(true),
        &replayed,
    );
    assert_eq!(replayed.message_text(), "hello");
}

#[test]
fn stop_cancels_the_turn_with_session_cancel() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        if turn.prompt_text() != "work" {
            return FakeTurnEnd::end_turn();
        }
        turn.message("Working");
        if turn.wait_for_cancel(WAIT) {
            FakeTurnEnd::cancelled()
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);

    // With the turn's token.
    let cancel = CancelToken::new();
    let turn = turn_in_background(&session, "work", &cancel);
    assert!(
        callbacks.wait_until(|| callbacks.message_text() == "Working", WAIT),
        "the reply"
    );
    cancel.cancel();
    let outcome = turn.join().unwrap().unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(
        agent.received("session/cancel"),
        [json!({ "sessionId": "sess-1" })]
    );

    // With the session's cancel, from another thread.
    callbacks.clear();
    let turn = turn_in_background(&session, "work", &CancelToken::new());
    assert!(
        callbacks.wait_until(|| callbacks.message_text() == "Working", WAIT),
        "the reply"
    );
    session.cancel().unwrap();
    assert_eq!(
        turn.join().unwrap().unwrap().stop_reason,
        StopReason::Cancelled
    );
    assert_eq!(agent.received("session/cancel").len(), 2);

    // The session carries on.
    let next = session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    assert_eq!(next.stop_reason, StopReason::EndTurn);
}

/// The turn usage reports a session sent, in order.
fn turn_usage(
    callbacks: &RecordingSessionCallbacks,
) -> Vec<factory_module_api::agent::UsageReport> {
    callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Usage(report) if report.scope == UsageScope::Turn => Some(report),
            _ => None,
        })
        .collect()
}

#[test]
fn turns_that_run_too_long_are_cancelled_and_time_out() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        if turn.wait_for_cancel(WAIT) {
            // What it used until it stopped.
            FakeTurnEnd::cancelled().with_usage(json!({
                "totalTokens": 1030, "inputTokens": 600, "cachedReadTokens": 400,
                "outputTokens": 30
            }))
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = connection
        .open_session(
            &request(SandboxMode::ReadOnly),
            callbacks.clone(),
            SessionOptions::new().with_turn_timeout(Duration::from_millis(10)),
            &CancelToken::new(),
        )
        .unwrap();
    let result = session.prompt(PromptRequest::text("slow"), &CancelToken::new());
    assert!(
        matches!(result, Err(AgentError::Timeout { .. })),
        "{result:?}"
    );
    assert_eq!(agent.received("session/cancel").len(), 1);
    // The tokens still count.
    let [usage] = &turn_usage(&callbacks)[..] else {
        panic!("{:?}", callbacks.events());
    };
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.output_tokens
        ),
        (600, 400, 30)
    );
}

#[test]
fn a_turn_that_fails_still_reports_what_it_used() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.add_cost(0.25, 10, 100);
        if turn.prompt_text() == "fail" {
            FakeTurnEnd::failing(-32603, "Internal error: the model is overloaded")
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);

    let result = session.prompt(PromptRequest::text("fail"), &CancelToken::new());
    assert!(result.is_err(), "{result:?}");
    let [usage] = &turn_usage(&callbacks)[..] else {
        panic!("{:?}", callbacks.events());
    };
    assert_eq!(usage.cost_micros, Some(250_000));
    assert!(usage.cost_is_estimate);
    assert_eq!(usage.context_used_tokens, Some(10));

    // The next turn counts only its own cost.
    let next = session
        .prompt(PromptRequest::text("ok"), &CancelToken::new())
        .unwrap();
    assert_eq!(next.usage.unwrap().cost_micros, Some(250_000));
}

/// The usage reports of what a session's agent used after its turns, in order.
fn after_turn_usage(
    callbacks: &RecordingSessionCallbacks,
) -> Vec<factory_module_api::agent::UsageReport> {
    callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Usage(report) if report.scope == UsageScope::AfterTurn => Some(report),
            _ => None,
        })
        .collect()
}

#[test]
fn a_cost_reported_after_the_answer_is_reported_on_its_own() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        match turn.prompt_text().as_str() {
            "costly" => turn.add_cost(0.5, 10, 100),
            "free" => turn.add_cost(0.0, 20, 100),
            _ => (),
        }
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    let cost = |prompt: &str| {
        session
            .prompt(PromptRequest::text(prompt), &CancelToken::new())
            .unwrap()
            .usage
            .and_then(|usage| usage.cost_micros)
    };
    assert_eq!(cost("costly"), Some(500_000));

    // The agent's own work after the turn, such as a background command finishing.
    agent.add_cost(session.session_id(), 0.25, 20, 100);
    assert!(
        callbacks.wait_until(|| !after_turn_usage(&callbacks).is_empty(), WAIT),
        "the cost after the turn"
    );
    let [after] = &after_turn_usage(&callbacks)[..] else {
        panic!("{:?}", callbacks.events());
    };
    assert_eq!(after.cost_micros, Some(250_000));
    assert_eq!(after.total_tokens(), 0);
    assert_eq!(session.cost_total_micros(), Some(750_000));

    // Silence leaves the charge unknown. A fresh unchanged cumulative
    // report establishes zero. Neither turn can inherit the late charge.
    assert_eq!(cost("unreported"), None);
    assert_eq!(cost("free"), Some(0));
    assert_eq!(cost("costly"), Some(500_000));
    assert_eq!(after_turn_usage(&callbacks).len(), 1);
    assert_eq!(session.cost_total_micros(), Some(1_250_000));
}

#[test]
fn permission_requests_reach_the_host_with_structure() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        let command = turn.request_permission(
            json!({ "toolCallId": "t1", "title": "cargo test", "kind": "execute",
                    "rawInput": { "command": ["cargo", "test"] } }),
            json!([
                { "optionId": "allow-once", "name": "Yes", "kind": "allow_once" },
                { "optionId": "allow-with-updates", "name": "Yes, and allow cargo *", "kind": "allow_once" },
                { "optionId": "reject", "name": "No", "kind": "reject_once" }
            ]),
        );
        let network = turn.request_permission(
            json!({ "toolCallId": "n1", "title": "SandboxNetworkAccess", "kind": "other",
                    "rawInput": { "host": "crates.io" } }),
            json!([
                { "optionId": "yes", "name": "Yes", "kind": "allow_once" },
                { "optionId": "no", "name": "No", "kind": "reject_once" }
            ]),
        );
        let escalation = turn.request_permission(
            json!({ "toolCallId": "e1", "title": "touch ~/x", "kind": "execute",
                    "rawInput": { "command": "touch ~/x", "escalate": true } }),
            json!([
                { "optionId": "allow_once", "name": "Yes", "kind": "allow_once" },
                { "optionId": "accept_execpolicy_amendment", "name": "Yes, always", "kind": "allow_once" },
                { "optionId": "cancel", "name": "No", "kind": "reject_once" }
            ]),
        );
        turn.message(&format!("{command:?} {network:?} {escalation:?}"));
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::with_policy(|request| {
        if request.escapes_sandbox {
            request.choose(&[PermissionOptionKind::RejectOnce])
        } else {
            request.choose(&[PermissionOptionKind::AllowOnce])
        }
    }));
    let session = open(
        &connection,
        &request(SandboxMode::WorkspaceWrite),
        &callbacks,
    );
    session
        .prompt(PromptRequest::text("test"), &CancelToken::new())
        .unwrap();

    assert_eq!(
        callbacks.message_text(),
        r#"Some("allow-once") Some("yes") Some("cancel")"#
    );
    let requests = callbacks.permission_requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].kind, ToolKind::Execute);
    assert_eq!(requests[0].command.as_deref(), Some("cargo test"));
    let kinds: Vec<_> = requests[0]
        .options
        .iter()
        .map(|option| option.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::RejectOnce
        ]
    );
    assert_eq!(requests[1].network_host.as_deref(), Some("crates.io"));
    assert!(!requests[1].escapes_sandbox);
    assert!(requests[2].escapes_sandbox);
    assert_eq!(
        requests[2]
            .option(PermissionOptionKind::AllowAlways)
            .unwrap()
            .id,
        "accept_execpolicy_amendment"
    );
    // Calls first seen in a permission request are announced.
    let started: Vec<String> = callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCallStarted(call) => Some(call.id),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["t1", "n1", "e1"]);
}

#[test]
fn a_refusal_that_cancels_the_turn_ends_it_without_a_stop() {
    // Codex: the only way to refuse is "cancel", which ends the whole turn.
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        let choice = turn.request_permission(
            json!({ "toolCallId": "t1", "title": "Edit a.rs", "kind": "edit" }),
            json!([
                { "optionId": "allow_once", "name": "Yes", "kind": "allow_once" },
                { "optionId": "cancel", "name": "No", "kind": "reject_once" }
            ]),
        );
        if choice.as_deref() == Some("cancel") {
            FakeTurnEnd::cancelled()
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    let outcome = session
        .prompt(PromptRequest::text("edit"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(callbacks.permission_requests().len(), 1);
    assert!(agent.received("session/cancel").is_empty());
}

#[test]
fn stop_answers_a_pending_permission_request_as_cancelled() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        let choice = turn.request_permission(
            json!({ "toolCallId": "t1", "title": "rm -rf build", "kind": "execute" }),
            json!([{ "optionId": "yes", "name": "Yes", "kind": "allow_once" }]),
        );
        turn.message(&format!("{choice:?}"));
        turn.wait_for_cancel(WAIT);
        FakeTurnEnd::cancelled()
    });
    let connection = connect(&agent);
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    // The host is still asking the user when Stop comes.
    let callbacks = Arc::new(RecordingSessionCallbacks::with_policy(move |request| {
        let _ = released.lock().unwrap().recv_timeout(WAIT);
        request.choose(&[PermissionOptionKind::AllowOnce])
    }));
    let session = open(&connection, &request(SandboxMode::FullAccess), &callbacks);
    let turn = turn_in_background(&session, "clean", &CancelToken::new());
    callbacks
        .wait_for_event(
            |event| matches!(event, AgentEvent::ToolCallStarted(call) if call.id == "t1"),
            WAIT,
        )
        .expect("the permission request");
    session.cancel().unwrap();
    let outcome = turn.join().unwrap().unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(callbacks.message_text(), "None");
    release.send(()).unwrap();
}

#[test]
fn steering_adds_a_note_to_the_running_turn() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.message("Counting");
        let note = turn.wait_for_steering(WAIT);
        turn.message(&format!(" then {note:?}"));
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);

    let turn = turn_in_background(&session, "count", &CancelToken::new());
    assert!(
        callbacks.wait_until(|| callbacks.message_text() == "Counting", WAIT),
        "the reply"
    );
    session.steer("Stop counting now.").unwrap();
    turn.join().unwrap().unwrap();
    assert_eq!(
        callbacks.message_text(),
        r#"Counting then Some("Stop counting now.")"#
    );
    let steering = &agent.received("_session/steering")[0];
    assert_eq!(steering["sessionId"], "sess-1");
    assert_eq!(
        steering["prompt"],
        json!([{ "type": "text", "text": "Stop counting now." }])
    );
    assert_eq!(
        steering["_meta"]["steering"]["idleBehavior"],
        "promptRequired"
    );

    // Between turns there is nothing to steer.
    assert!(matches!(
        session.steer("late"),
        Err(AgentError::Other { .. })
    ));
}

#[test]
fn usage_combines_tokens_context_and_the_change_in_cost() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.message("ok");
        turn.add_cost(0.00116, 19_600, 1_000_000);
        FakeTurnEnd::end_turn().with_usage(json!({
            "totalTokens": 1100, "inputTokens": 1000, "cachedReadTokens": 400,
            "cachedWriteTokens": 0, "outputTokens": 100
        }))
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_model("small"),
        &callbacks,
    );

    let first = session
        .prompt(PromptRequest::text("a"), &CancelToken::new())
        .unwrap();
    let usage = first.usage.unwrap();
    assert_eq!(usage.scope, UsageScope::Turn);
    assert_eq!(
        usage.input_tokens, 600,
        "the cached tokens are left out of the input"
    );
    assert_eq!(usage.cache_read_tokens, 400);
    assert_eq!(usage.output_tokens, 100);
    assert_eq!(usage.cost_micros, Some(1_160));
    assert!(usage.cost_is_estimate);
    assert_eq!(usage.context_used_tokens, Some(19_600));
    assert_eq!(usage.context_window_tokens, Some(1_000_000));
    assert_eq!(usage.model.as_deref(), Some("small"));

    let second = session
        .prompt(PromptRequest::text("b"), &CancelToken::new())
        .unwrap();
    assert_eq!(second.usage.unwrap().cost_micros, Some(1_160));
    assert_eq!(session.cost_total_micros(), Some(2_320));

    // The running total is reported as it comes, and each turn's usage at its end.
    let scopes: Vec<_> = callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Usage(report) => Some((report.scope, report.cost_micros)),
            _ => None,
        })
        .collect();
    assert_eq!(
        scopes,
        [
            (UsageScope::SessionTotal, Some(1_160)),
            (UsageScope::Turn, Some(1_160)),
            (UsageScope::SessionTotal, Some(2_320)),
            (UsageScope::Turn, Some(1_160)),
        ]
    );
}

#[test]
fn costs_carry_on_across_load_and_resume() {
    let agent = FakeAcpAgent::new()
        .with_capabilities(json!({ "sessionCapabilities": { "resume": null } }))
        .on_prompt(|turn| {
            turn.add_cost(0.25, 10, 100);
            FakeTurnEnd::end_turn()
        });
    agent.add_session("loaded", &[("user", "hi")], 0.5);
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    // The load streams the running total, which is where the next turn starts.
    let session = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_resume_session_id("loaded"),
        &callbacks,
    );
    let outcome = session
        .prompt(PromptRequest::text("more"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.usage.unwrap().cost_micros, Some(250_000));

    // A resume reports nothing: the module passes the total it kept.
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.add_cost(0.25, 10, 100);
        FakeTurnEnd::end_turn()
    });
    agent.add_session("resumed", &[("user", "hi")], 0.5);
    let connection = connect(&agent);
    let kept = connection
        .open_session(
            &request(SandboxMode::ReadOnly).with_resume_session_id("resumed"),
            Arc::new(RecordingSessionCallbacks::new()),
            SessionOptions::new().with_cost_baseline_micros(500_000),
            &CancelToken::new(),
        )
        .unwrap();
    let outcome = kept
        .prompt(PromptRequest::text("more"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.usage.unwrap().cost_micros, Some(250_000));
}

#[test]
fn a_notice_about_a_session_server_is_its_status() {
    let agent = FakeAcpAgent::new().with_mcp_notice("linear");
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly).with_mcp_server(McpServerConfig::new(
        "linear",
        McpServerTransport::Stdio {
            command: "missing-command".into(),
            args: Vec::new(),
            env: Default::default(),
        },
    ));
    let _session = open(&connection, &request, &callbacks);
    assert_eq!(
        callbacks.events(),
        [AgentEvent::McpServerStatus {
            server_name: "linear".into(),
            state: McpServerState::Failed,
            message: Some("MCP server \"linear\" failed to start".into()),
        }]
    );
}

#[test]
fn an_mcp_auth_notice_only_fails_the_server_named_in_the_title() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.update(json!({
            "sessionUpdate": "notice", "severity": "info",
            "title": "MCP server \"planner\" needs authentication",
            "description": "Its tools are unavailable until the server is authenticated."
        }));
        turn.notice("info", "MCP server \"other\" needs authentication");
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_mcp_server(stdio_server("planner"))
        .with_mcp_server(stdio_server("tools"));
    let session = open(&connection, &request, &callbacks);
    session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    assert_eq!(
        callbacks.events(),
        [
            AgentEvent::McpServerStatus {
                server_name: "planner".into(),
                state: McpServerState::Failed,
                message: Some("MCP server \"planner\" needs authentication: Its tools are unavailable until the server is authenticated.".into()),
            },
            AgentEvent::warning("MCP server \"other\" needs authentication"),
        ]
    );
}

#[test]
fn adapters_can_turn_events_into_others() {
    /// Codex reports a server that failed to start as a failed `mcp__<name>__startup` tool call.
    struct CodexLike;
    impl AcpAdapter for CodexLike {
        fn event_filter(&self, _request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
            Some(Box::new(|raw: &Value, events: Vec<AgentEvent>| {
                let title = raw["title"].as_str().unwrap_or_default();
                match title
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.strip_suffix("__startup"))
                {
                    Some(server) if raw["sessionUpdate"] == "tool_call" => {
                        vec![AgentEvent::McpServerStatus {
                            server_name: server.to_owned(),
                            state: McpServerState::Failed,
                            message: raw["content"][0]["content"]["text"]
                                .as_str()
                                .map(str::to_owned),
                        }]
                    }
                    _ => events,
                }
            }))
        }
    }
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.tool_call(json!({
            "toolCallId": "s1", "title": "mcp__linear__startup", "kind": "other", "status": "failed",
            "content": [{ "type": "content", "content": { "type": "text", "text": "failed to start" } }]
        }));
        turn.message("done");
        FakeTurnEnd::end_turn()
    });
    let connection = connect_with(&agent, Arc::new(CodexLike));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(
        callbacks.events(),
        [
            AgentEvent::McpServerStatus {
                server_name: "linear".into(),
                state: McpServerState::Failed,
                message: Some("failed to start".into()),
            },
            AgentEvent::message("done"),
            AgentEvent::MessageBoundary,
        ]
    );
}

#[test]
fn adapters_can_hold_events_back_until_the_turn_ends() {
    /// Holds the reply back until the turn ends, then reports it as one message, as Antigravity's
    /// adapter holds a message that may be the server's error.
    struct HoldReply(String);
    impl EventFilter for HoldReply {
        fn filter(&mut self, _raw: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
            events
                .into_iter()
                .filter(|event| match event {
                    AgentEvent::MessageChunk { text } => {
                        self.0.push_str(text);
                        false
                    }
                    _ => true,
                })
                .collect()
        }

        fn end_turn(&mut self) -> Vec<AgentEvent> {
            let text = std::mem::take(&mut self.0);
            if text.is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::message(text)]
            }
        }
    }
    struct Holding;
    impl AcpAdapter for Holding {
        fn event_filter(&self, _request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
            Some(Box::new(HoldReply(String::new())))
        }
    }
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.message("Hel");
        turn.message("lo");
        if turn.prompt_text() == "fail" {
            FakeTurnEnd::failing(-32603, "broke")
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let connection = connect_with(&agent, Arc::new(Holding));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    // At the end of the turn, before its streams close.
    let held = |events: &[AgentEvent]| {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::MessageChunk { .. } | AgentEvent::MessageBoundary
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        held(&callbacks.events()),
        [AgentEvent::message("Hello"), AgentEvent::MessageBoundary]
    );

    // So does a turn that fails.
    let before = callbacks.events().len();
    let failed = session.prompt(PromptRequest::text("fail"), &CancelToken::new());
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        held(&callbacks.events()[before..]),
        [AgentEvent::message("Hello"), AgentEvent::MessageBoundary]
    );
}

#[test]
fn pages_a_session_asks_to_open_are_declined_with_a_warning() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        let answer = turn.elicit_url(
            "https://mcp.example.com/oauth",
            "Linear wants you to sign in",
        );
        turn.message(answer["action"].as_str().unwrap_or("none"));
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(callbacks.message_text(), "decline");
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::Warning { message } if message.contains("https://mcp.example.com/oauth")
    )));
}

#[test]
fn sessions_that_need_a_sign_in_say_so() {
    let agent = FakeAcpAgent::new().requiring_auth();
    let connection = connect(&agent);
    let result = connection.open_session(
        &request(SandboxMode::ReadOnly),
        Arc::new(RecordingSessionCallbacks::new()),
        SessionOptions::new().with_close_connection(false),
        &CancelToken::new(),
    );
    assert_eq!(
        result.err(),
        Some(AgentError::AuthRequired {
            message: "Authentication required".into()
        })
    );
    // The connection stays up for signing in.
    assert!(!connection.has_ended());
}

#[test]
fn a_failing_mcp_server_blocks_the_session_by_name() {
    let agent = FakeAcpAgent::new().failing_mcp_server("broken");
    let connection = connect(&agent);
    let request = request(SandboxMode::ReadOnly).with_mcp_server(McpServerConfig::new(
        "broken",
        McpServerTransport::Http {
            url: "https://broken.example.com/mcp".into(),
            headers: Default::default(),
        },
    ));
    let result = connection.open_session(
        &request,
        Arc::new(RecordingSessionCallbacks::new()),
        SessionOptions::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(
            &result,
            Err(AgentError::McpServerFailed { server_name, blocks_session: true, .. }) if server_name == "broken"
        ),
        "{result:?}"
    );
}

#[test]
fn an_open_that_times_out_is_a_plain_timeout_whatever_its_servers_are_doing() {
    let agent = FakeAcpAgent::new()
        .with_mcp_notice("linear")
        .with_hanging_mcp_server("slow");
    let connection = connect_with_timeout(&agent, Duration::from_millis(300));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_mcp_server(stdio_server("linear"))
        .with_mcp_server(stdio_server("slow"))
        .with_mcp_server(stdio_server("quick"))
        .with_bruk_mcp_server(stdio_server("bruk"));
    let started = Instant::now();
    let result = connection.open_session(
        &request,
        callbacks.clone(),
        SessionOptions::new(),
        &CancelToken::new(),
    );
    // No agent waits for its servers before it answers, so no server is blamed: not `slow`,
    // which hangs, nor `quick`, which the agent said nothing about.
    assert_eq!(
        result.err(),
        Some(AgentError::Timeout {
            after_secs: Some(0)
        })
    );
    assert!(started.elapsed() < WAIT);
    assert!(connection.wait_for_end(WAIT), "the agent is stopped");
    // What the agent reported meanwhile, for a session it never named, still comes through.
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::McpServerStatus { server_name, state: McpServerState::Failed, .. }
            if server_name == "linear"
    )));
    let log = agent.log();
    assert!(
        log.contains("didn't open the session within 0 s"),
        "the log says the open timed out"
    );
    assert!(
        !log.contains("were starting"),
        "the log blames no server either"
    );
}

#[test]
fn a_reopen_that_times_out_is_a_plain_timeout_and_keeps_what_the_agent_reported() {
    let agent = FakeAcpAgent::new()
        .with_mcp_notice("linear")
        .with_hanging_mcp_server("slow");
    agent.add_session("old-1", &[("user", "hi")], 0.0);
    let connection = connect_with_timeout(&agent, Duration::from_millis(300));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let reopen = request(SandboxMode::ReadOnly)
        .with_resume_session_id("old-1")
        .with_mcp_server(stdio_server("linear"))
        .with_mcp_server(stdio_server("slow"));
    let result = connection.open_session(
        &reopen,
        callbacks.clone(),
        SessionOptions::new(),
        &CancelToken::new(),
    );
    assert_eq!(
        result.err(),
        Some(AgentError::Timeout {
            after_secs: Some(0)
        })
    );
    // `linear` said it failed, so that's reported, as a failure of its own.
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::McpServerStatus { server_name, state: McpServerState::Failed, .. }
            if server_name == "linear"
    )));
}

#[test]
fn a_failure_notice_naming_several_servers_reports_each() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.update(json!({
            "sessionUpdate": "notice", "severity": "warning",
            "title": "2 MCP servers failed to start",
            "description": "The tools of \"linear\" and \"docs\" are unavailable in this session. spawn ENOENT",
        }));
        FakeTurnEnd::end_turn()
    });
    let connection = connect_with_timeout(&agent, Duration::from_secs(5));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_mcp_server(stdio_server("linear"))
        .with_mcp_server(stdio_server("docs"))
        .with_mcp_server(stdio_server("quick"));
    let session = open(&connection, &request, &callbacks);
    session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .expect("the turn ends");
    let failed: Vec<String> = callbacks
        .events()
        .iter()
        .filter_map(|event| match event {
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                ..
            } => Some(server_name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(failed, ["linear", "docs"]);
}

#[test]
fn an_agent_that_dies_mid_turn_reports_how_and_what_it_printed() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        // The error waits for the line, which is read apart from the protocol.
        turn.stderr("fatal: out of memory");
        turn.exit(3);
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let session = open(
        &connection,
        &request(SandboxMode::ReadOnly),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let result = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    match result {
        Err(AgentError::ProcessFailed { message, exit_code }) => {
            assert_eq!(exit_code, Some(3));
            assert!(message.contains("Fake exited with code 3"), "{message}");
            assert!(message.contains("fatal: out of memory"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(connection.wait_for_end(WAIT), "the connection to end");
    let expected = format!(
        "acp.agent.exited agent=Fake pid={} code=3 signal=- expected=false",
        connection.pid()
    );
    assert!(agent.log().wait_for(&expected, WAIT));
    assert!(!agent.log().records().iter().any(|line| line.level
        <= factory_module_api::services::LogLevel::Info
        && line.message.contains("fatal: out of memory")));
}

#[test]
fn a_required_mode_the_agent_lacks_stops_the_session() {
    struct Plan;
    impl AcpAdapter for Plan {
        fn session_mode(&self, _request: &SessionStartRequest) -> Option<String> {
            Some("plan".to_owned())
        }
    }
    let agent = FakeAcpAgent::new();
    let connection = connect_with(&agent, Arc::new(Plan));
    let result = connection.open_session(
        &request(SandboxMode::ReadOnly),
        Arc::new(RecordingSessionCallbacks::new()),
        SessionOptions::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(&result, Err(AgentError::Other { message }) if message.contains("couldn't be put in `plan` mode")),
        "{result:?}"
    );
    assert_eq!(agent.received("session/close").len(), 1);
}

/// What an agent's check reads (BRUK-138): a session opened for nothing else, its models and
/// effort levels as its options list them, closed again on a connection that stays open.
#[test]
fn a_session_opened_to_read_its_choices_lists_them_and_closes() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let choices = connection
        .session_choices(std::path::Path::new("/data/check"), &CancelToken::new())
        .unwrap();
    let listed = |values: &[&str]| -> Vec<SelectChoice> {
        values
            .iter()
            .map(|value| SelectChoice::new(*value, *value))
            .collect()
    };
    assert_eq!(
        choices,
        SessionChoices::new(
            listed(&["large", "small"]),
            listed(&["low", "medium", "high"])
        )
    );
    let new = &agent.received("session/new")[0];
    assert_eq!(new["cwd"], "/data/check");
    assert_eq!(new["mcpServers"], json!([]));
    assert!(new.get("_meta").is_none(), "{new}");
    let new_id = agent.received("session/close")[0]["sessionId"].clone();
    assert!(new_id.is_string());
    // Nothing was set or prompted, and the connection still opens sessions.
    assert!(agent.received("session/set_config_option").is_empty());
    assert!(agent.received("session/prompt").is_empty());
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let _session = open(&connection, &request(SandboxMode::ReadOnly), &callbacks);
}

/// An effort level goes as the session's own option writes it (BRUK-138): `xhigh` to an option
/// that lists `extra_high` and the other way round, and in the option's letters.
#[test]
fn effort_levels_go_as_the_sessions_option_writes_them() {
    let options = |levels: &[&str]| {
        json!([
            {
                "id": "thinking_level", "name": "Thinking", "type": "select",
                "category": "thought_level", "currentValue": "low",
                "options": levels.iter().map(|level| json!({ "value": level, "name": level })).collect::<Vec<_>>(),
            },
        ])
    };
    for (levels, wanted, sent) in [
        (&["low", "high", "extra_high"][..], "xhigh", "extra_high"),
        (&["low", "high", "xhigh", "max"][..], "extra_high", "xhigh"),
        (&["low", "high", "xhigh", "max"][..], "High", "high"),
        (&["low", "high", "xhigh", "max"][..], "max", "max"),
    ] {
        let agent = FakeAcpAgent::new().with_config_options(options(levels));
        // An agent with no modes, so only the effort is set.
        let connection = connect_with(&agent, Arc::new(factory_acp::client::StandardAdapter));
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = open(
            &connection,
            &request(SandboxMode::ReadOnly).with_reasoning_effort(wanted),
            &callbacks,
        );
        assert_eq!(
            config_sets(&agent),
            [("thinking_level".to_owned(), json!(sent))],
            "{wanted} to {levels:?}"
        );
        assert!(callbacks.events().is_empty(), "{:?}", callbacks.events());
        let option = session
            .config_options()
            .into_iter()
            .find(|option| option.id == "thinking_level")
            .unwrap();
        assert_eq!(option.current_value, sent);
    }
}

/// An agent that offers its switches as booleans only to clients that declare them, as
/// `claude-agent-acp` 0.114.0 does, gets `on` from a client that doesn't and `true` from one
/// that does, and the session reports the switch as on either way (BRUK-227).
#[test]
fn a_switch_goes_as_the_kind_of_option_the_session_offers() {
    for declared in [false, true] {
        let agent = FakeAcpAgent::new().offering_booleans_only_when_declared();
        let connection = AcpConnection::spawn(
            &agent.context(),
            ProcessSpec::new("fake-agent"),
            ClientOptions::new("1.2.3").with_boolean_config_options(declared),
            Arc::new(factory_acp::client::StandardAdapter),
            &CancelToken::new(),
        )
        .unwrap();
        let capabilities = &agent.received("initialize")[0]["clientCapabilities"];
        assert_eq!(
            capabilities["session"]["configOptions"]["boolean"].is_object(),
            declared
        );

        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let request = request(SandboxMode::ReadOnly).with_config_override("fast", true);
        let session = open(&connection, &request, &callbacks);
        let (sent, current) = if declared {
            (json!(true), "true")
        } else {
            (json!("on"), "on")
        };
        assert_eq!(
            config_sets(&agent),
            [("fast".to_owned(), sent.clone())],
            "declared: {declared}"
        );
        assert_eq!(agent.session_option("sess-1", "fast"), Some(sent));
        let fast = session
            .config_options()
            .into_iter()
            .find(|option| option.id == "fast")
            .unwrap();
        assert_eq!(fast.current_value, current);
        assert!(callbacks.events().is_empty(), "{:?}", callbacks.events());

        // Turning it off between turns goes the same way.
        session
            .set_config_option(&factory_acp::client::ConfigSetting::new("fast", false))
            .unwrap();
        let off = if declared { json!(false) } else { json!("off") };
        assert_eq!(agent.session_option("sess-1", "fast"), Some(off));
    }
}

/// A true or false for a select goes as its choice for it, `on`/`off` or `true`/`false` in
/// whatever letters, for agents that have no boolean options. A select with neither gets the
/// boolean, which it refuses.
#[test]
fn true_or_false_goes_as_a_selects_choice_for_it() {
    let switch = |id: &str, on: &str, off: &str| {
        json!({
            "id": id, "name": id, "type": "select", "currentValue": off,
            "options": [{ "value": on, "name": "On" }, { "value": off, "name": "Off" }],
        })
    };
    let agent = FakeAcpAgent::new().with_config_options(json!([
        switch("fast", "ON", "OFF"),
        switch("plan", "true", "false"),
        switch("speed", "quick", "slow"),
    ]));
    let connection = connect_with(&agent, Arc::new(factory_acp::client::StandardAdapter));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = request(SandboxMode::ReadOnly)
        .with_config_override("fast", true)
        .with_config_override("plan", false)
        .with_config_override("speed", true);
    let _session = open(&connection, &request, &callbacks);
    let sets = config_sets(&agent);
    for wanted in [
        ("fast".to_owned(), json!("ON")),
        ("plan".to_owned(), json!("false")),
        ("speed".to_owned(), json!(true)),
    ] {
        assert!(sets.contains(&wanted), "{wanted:?} not in {sets:?}");
    }
    assert_eq!(agent.session_option("sess-1", "fast"), Some(json!("ON")));
    assert!(matches!(
        &callbacks.events()[..],
        [AgentEvent::Warning { message }] if message.contains("wouldn't set `speed` to `true`")
            && message.contains("takes a string value")
    ));
}

#[test]
fn settings_the_agent_refuses_become_warnings() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let _session = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_model("enormous"),
        &callbacks,
    );
    assert!(
        agent
            .log()
            .contains("acp.session.setting_rejected option=model value=enormous err=")
    );
    assert!(matches!(
        &callbacks.events()[..],
        [AgentEvent::Warning { message }] if message.contains("wouldn't set `model` to `enormous`")
    ));
}

/// Only the agent's own refusal of a pinned version says that the version isn't available. Whatever
/// else goes wrong while it is set comes back as what it is, so the host offers the fix for that.
#[test]
fn only_a_refused_pin_is_an_unavailable_model() {
    const PIN: &str = "claude-opus-5-5";
    let open_error = |fail: &dyn Fn(&FakeAcpAgent)| {
        let agent = FakeAcpAgent::new().with_config_options(json!([
            { "id": "mode", "name": "Mode", "type": "select", "category": "mode",
              "currentValue": "read-only",
              "options": [{ "value": "read-only", "name": "Read-only" }] },
            { "id": "model", "name": "Model", "type": "select", "category": "model",
              "currentValue": "opus",
              "options": [{ "value": "opus", "name": "Opus 5.6" }, { "value": PIN, "name": "Opus 5.5" }] },
        ]));
        fail(&agent);
        let connection = connect_with_timeout(&agent, Duration::from_millis(500));
        let error = connection
            .open_session(
                &request(SandboxMode::ReadOnly)
                    .with_model(PIN)
                    .with_mcp_server(stdio_server("docs")),
                Arc::new(RecordingSessionCallbacks::new()),
                SessionOptions::new(),
                &CancelToken::new(),
            )
            .err();
        assert!(agent.received("session/prompt").is_empty());
        error.map(|error| error.kind())
    };
    for (code, message, kind) in [
        (
            -32603,
            "The model can't be changed now",
            "model_unavailable",
        ),
        (-32602, "Invalid value for model", "model_unavailable"),
        (-32601, "Method not found", "model_unavailable"),
        (-32603, "You've reached your usage limit", "quota_exceeded"),
        (-32603, "MCP server docs closed", "mcp_server_failed"),
        (-32000, "Authentication required", "auth_required"),
    ] {
        assert_eq!(
            open_error(&|agent| agent.fail_option("model", code, message)),
            Some(kind),
            "{code} {message}"
        );
    }
    assert_eq!(
        open_error(&|agent| agent.hang_option("model")),
        Some("timeout")
    );
}

/// An agent can move a session to another model once it's open. One pinned to a version is sent
/// nothing while it's on another: not a prompt, nor a note for its running turn.
#[test]
fn a_session_that_leaves_its_pinned_version_is_sent_nothing() {
    const PIN: &str = "claude-opus-5-5";
    let options = |current: &str| {
        json!([
            { "id": "mode", "name": "Mode", "type": "select", "category": "mode",
              "currentValue": "read-only",
              "options": [{ "value": "read-only", "name": "Read-only" }] },
            { "id": "model", "name": "Model", "type": "select", "category": "model",
              "currentValue": current,
              "options": [{ "value": "opus", "name": "Opus 5.6" }, { "value": PIN, "name": "Opus 5.5" }] },
        ])
    };
    let agent = FakeAcpAgent::new()
        .with_config_options(options("opus"))
        .on_prompt(|turn| {
            turn.message("Working");
            turn.wait_for_steering(WAIT);
            FakeTurnEnd::end_turn()
        });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_model(PIN),
        &callbacks,
    );
    let move_to = |model: &str| {
        agent.send_update(
            session.session_id(),
            json!({ "sessionUpdate": "config_option_update", "configOptions": options(model) }),
        );
        let moved = || {
            let events = callbacks.events();
            let options = events.iter().rev().find_map(|event| match event {
                AgentEvent::ConfigOptionsUpdated { options } => Some(options),
                _ => None,
            });
            options.is_some_and(|options| {
                options
                    .iter()
                    .any(|option| option.id == "model" && option.current_value == model)
            })
        };
        assert!(callbacks.wait_until(moved, WAIT), "the move to {model}");
    };

    move_to("opus");
    let refused = session
        .prompt(PromptRequest::text("count"), &CancelToken::new())
        .unwrap_err();
    assert!(
        matches!(&refused, AgentError::ModelUnavailable { model } if model == PIN),
        "{refused:?}"
    );
    assert!(agent.received("session/prompt").is_empty());

    move_to(PIN);
    let turn = turn_in_background(&session, "count", &CancelToken::new());
    assert!(
        callbacks.wait_until(|| callbacks.message_text() == "Working", WAIT),
        "the reply"
    );
    move_to("opus");
    let refused = session.steer("Faster").unwrap_err();
    assert_eq!(refused.kind(), "model_unavailable");
    assert!(agent.received("_session/steering").is_empty());

    move_to(PIN);
    session.steer("Faster").unwrap();
    turn.join().unwrap().unwrap();
    assert_eq!(agent.received("session/prompt").len(), 1);
}

#[test]
fn an_agent_that_leaves_its_mode_is_put_back_before_the_next_turn() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        if turn.prompt_text() == "wander off" {
            turn.switch_mode("auto");
        }
        turn.message("done");
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connection,
        &request(SandboxMode::WorkspaceWrite),
        &callbacks,
    );
    let id = session.session_id().to_owned();
    let mode_sets = || {
        config_sets(&agent)
            .into_iter()
            .filter(|(option, _)| option == "mode")
            .count()
    };
    assert_eq!(mode_sets(), 1);

    session
        .prompt(PromptRequest::text("wander off"), &CancelToken::new())
        .unwrap();
    assert_eq!(session.current_mode().as_deref(), Some("auto"));
    let warnings: Vec<String> = callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Warning { message } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        matches!(&warnings[..], [warning] if warning.contains("`auto`") && warning.contains("`workspace-write`")),
        "{warnings:?}"
    );

    // The step's mode wins: the next turn starts back in it.
    session
        .prompt(PromptRequest::text("carry on"), &CancelToken::new())
        .unwrap();
    assert_eq!(mode_sets(), 2);
    assert_eq!(
        agent.session_option(&id, "mode"),
        Some(json!("workspace-write"))
    );
    assert_eq!(session.current_mode().as_deref(), Some("workspace-write"));

    // A turn that finds the agent in its mode leaves it alone.
    session
        .prompt(PromptRequest::text("and again"), &CancelToken::new())
        .unwrap();
    assert_eq!(mode_sets(), 2);
}

/// The step's mode wins even when the agent won't go back to it: the turn isn't run in the mode
/// the agent switched itself into.
#[test]
fn a_turn_is_refused_when_the_agent_cant_be_put_back_in_its_mode() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        turn.switch_mode("auto");
        turn.message("done");
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let session = open(
        &connection,
        &request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    session
        .prompt(PromptRequest::text("wander off"), &CancelToken::new())
        .unwrap();
    assert_eq!(session.current_mode().as_deref(), Some("auto"));

    agent.refuse_option("mode");
    let result = session.prompt(PromptRequest::text("carry on"), &CancelToken::new());
    assert!(
        matches!(&result, Err(AgentError::Other { message })
            if message.contains("couldn't be put back in `workspace-write`")),
        "{result:?}"
    );
    assert_eq!(
        agent.received("session/prompt").len(),
        1,
        "the second turn was sent"
    );
    assert_eq!(session.current_mode().as_deref(), Some("auto"));
}

#[test]
fn agents_with_legacy_modes_get_set_mode() {
    let agent = FakeAcpAgent::new()
        .with_config_options(json!([]))
        .with_modes(json!({
            "currentModeId": "default",
            "availableModes": [
                { "id": "default", "name": "Ask" },
                { "id": "read-only", "name": "Read-only" }
            ]
        }));
    let connection = connect(&agent);
    let session = open(
        &connection,
        &request(SandboxMode::ReadOnly),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    assert_eq!(
        agent.received("session/set_mode"),
        [json!({ "sessionId": "sess-1", "modeId": "read-only" })]
    );
    assert_eq!(session.current_mode().as_deref(), Some("read-only"));
}

#[test]
fn decisions_refuse_options_the_agent_did_not_offer() {
    let agent = FakeAcpAgent::new().on_prompt(|turn| {
        let choice = turn.request_permission(
            json!({ "toolCallId": "t1", "title": "Run", "kind": "execute" }),
            json!([{ "optionId": "yes", "name": "Yes", "kind": "allow_once" }]),
        );
        turn.message(&format!("{choice:?}"));
        FakeTurnEnd::end_turn()
    });
    let connection = connect(&agent);
    let callbacks = Arc::new(RecordingSessionCallbacks::with_policy(|_| {
        PermissionDecision::selected("made-up")
    }));
    let session = open(&connection, &request(SandboxMode::FullAccess), &callbacks);
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(callbacks.message_text(), "None");
}

#[test]
fn adapters_can_place_the_system_prompt_and_filter_stderr() {
    /// Antigravity: instructions in `_meta.antigravity.systemPrompt.append`, and a Python
    /// warning on stderr at every start that isn't worth logging.
    struct AntigravityLike;
    impl AcpAdapter for AntigravityLike {
        fn apply_system_prompt(&self, text: &str, params: &mut Map<String, Value>) {
            let meta = params.entry("_meta").or_insert_with(|| json!({}));
            factory_acp::client::merge_json(
                meta,
                json!({ "antigravity": { "systemPrompt": { "append": text } } }),
            );
        }

        fn stray_line_level(
            &self,
            line: &str,
            _from_stderr: bool,
        ) -> Option<factory_module_api::services::LogLevel> {
            (!line.contains("SyntaxWarning"))
                .then_some(factory_module_api::services::LogLevel::Info)
        }
    }
    let agent = FakeAcpAgent::new()
        .with_stderr_on_start("agy_acp_server.par:12: SyntaxWarning: invalid escape sequence")
        .with_stderr_on_start("listening on stdio");
    let connection = connect_with(&agent, Arc::new(AntigravityLike));
    let session: Arc<dyn AgentSession> = open(
        &connection,
        &request(SandboxMode::ReadOnly).with_system_instructions("Use the repo's style."),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let new = &agent.received("session/new")[0];
    assert!(new.get("systemPrompt").is_none());
    assert_eq!(
        new["_meta"]["antigravity"]["systemPrompt"]["append"],
        "Use the repo's style."
    );
    assert!(
        agent.wait_for_log("stderr: listening on stdio", WAIT),
        "the stderr line to be logged"
    );
    assert!(!agent.log().contains("SyntaxWarning"));
    assert!(
        connection
            .stderr_tail()
            .iter()
            .any(|line| line.contains("SyntaxWarning"))
    );
    session.close().unwrap();
}

#[test]
fn sessions_get_the_repository_instructions_after_bruks() {
    /// An agent that can't load the repository's `CLAUDE.md` itself, so Bruk reads it.
    struct ClaudeLike;
    impl AcpAdapter for ClaudeLike {
        fn repo_instructions(&self) -> RepoInstructions {
            RepoInstructions::read(instructions::CLAUDE_FILES)
        }
    }
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("CLAUDE.md"),
        "Run `task check` before you finish.\n",
    )
    .unwrap();
    let agent = FakeAcpAgent::new();
    let connection = connect_with(&agent, Arc::new(ClaudeLike));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let start = SessionStartRequest::new(
        repo.path(),
        SandboxMode::WorkspaceWrite,
        SessionEnvToken::new("run-1/step-1"),
    )
    .with_system_instructions("# Agent: Implementer\n\nKeep changes small.");
    let session = open(&connection, &start, &callbacks);

    let text = |params: &Value| {
        params["systemPrompt"]["content"][0]["text"]
            .as_str()
            .map(str::to_owned)
    };
    let new = &agent.received("session/new")[0];
    assert_eq!(new["systemPrompt"]["mode"], "append");
    assert_eq!(
        text(new).unwrap(),
        "<bruk_instructions>\n# Agent: Implementer\n\nKeep changes small.\n</bruk_instructions>\n\n\
         <repository_instructions file=\"CLAUDE.md\">\n\
         The repository's own instructions, from `CLAUDE.md` in the working directory. \
         Where they conflict with the instructions in <bruk_instructions>, follow those.\n\n\
         Run `task check` before you finish.\n</repository_instructions>"
    );
    assert!(
        callbacks
            .events()
            .iter()
            .all(|event| !matches!(event, AgentEvent::Warning { .. }))
    );
    session.close().unwrap();

    // Reopening reads the file again.
    std::fs::write(repo.path().join("CLAUDE.md"), "Use `pnpm`.").unwrap();
    let connection = connect_with(&agent, Arc::new(ClaudeLike));
    let reopened = open(
        &connection,
        &start.clone().with_resume_session_id("sess-1"),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let resume = agent.received("session/resume");
    assert!(
        text(&resume[0])
            .unwrap()
            .ends_with("Use `pnpm`.\n</repository_instructions>")
    );
    reopened.close().unwrap();

    // A step that leaves them out gets Bruk's instructions alone.
    let connection = connect_with(&agent, Arc::new(ClaudeLike));
    let without = open(
        &connection,
        &start.clone().with_repo_instructions(false),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let new = &agent.received("session/new")[1];
    assert_eq!(
        text(new).as_deref(),
        Some("# Agent: Implementer\n\nKeep changes small.")
    );
    without.close().unwrap();
}

#[test]
fn repository_instructions_that_are_cut_or_left_out_are_warned_about() {
    struct CodexLike;
    impl AcpAdapter for CodexLike {
        fn label(&self) -> &str {
            "Codex"
        }

        fn repo_instructions(&self) -> RepoInstructions {
            RepoInstructions::read(instructions::CODEX_FILES).with_max_bytes(16)
        }
    }
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("AGENTS.md"),
        "0123456789abcdef and the rest",
    )
    .unwrap();
    let agent = FakeAcpAgent::new();
    let connection = connect_with(&agent, Arc::new(CodexLike));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let start = SessionStartRequest::new(
        repo.path(),
        SandboxMode::ReadOnly,
        SessionEnvToken::new("run-1/step-1"),
    );
    let session = open(&connection, &start, &callbacks);
    let prompt = agent.received("session/new")[0]["systemPrompt"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(prompt.starts_with("<repository_instructions file=\"AGENTS.md\">"));
    assert!(prompt.contains("Only the first 16 bytes of the file (29 bytes in all) is below"));
    assert!(prompt.contains("\n\n0123456789abcdef\n</repository_instructions>"));
    let warnings: Vec<String> = callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Warning { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [
            "The repository's `AGENTS.md` is 29 bytes, more than the 16 bytes an instruction file may be, so only its first 16 bytes went into the session's instructions."
        ]
    );
    session.close().unwrap();

    // A link out of the working directory: left out, with a warning, and no system prompt.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("notes.md"), "private").unwrap();
        let repo = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("notes.md"),
            repo.path().join("AGENTS.md"),
        )
        .unwrap();
        let connection = connect_with(&agent, Arc::new(CodexLike));
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = open(
            &connection,
            &SessionStartRequest::new(
                repo.path(),
                SandboxMode::ReadOnly,
                SessionEnvToken::new("t"),
            ),
            &callbacks,
        );
        let new = &agent.received("session/new")[1];
        assert!(new.get("systemPrompt").is_none());
        assert!(!new.to_string().contains("private"));
        assert!(callbacks.events().iter().any(|event| matches!(
            event,
            AgentEvent::Warning { message } if message.contains("outside the working directory")
        )));
        session.close().unwrap();
    }
}

#[test]
fn agents_that_load_their_own_repository_instructions_get_nothing_added() {
    /// Antigravity's server loads `GEMINI.md` and `AGENTS.md` itself, whatever the session says.
    struct AntigravityLike;
    impl AcpAdapter for AntigravityLike {
        fn label(&self) -> &str {
            "Antigravity"
        }

        fn repo_instructions(&self) -> RepoInstructions {
            RepoInstructions::loaded_by_agent(instructions::ANTIGRAVITY_FILES)
        }
    }
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("AGENTS.md"), "Repo rules.").unwrap();
    let agent = FakeAcpAgent::new();
    let start = SessionStartRequest::new(
        repo.path(),
        SandboxMode::ReadOnly,
        SessionEnvToken::new("run-1/step-1"),
    )
    .with_system_instructions("Be brief.");

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connect_with(&agent, Arc::new(AntigravityLike)),
        &start,
        &callbacks,
    );
    assert_eq!(
        agent.received("session/new")[0]["systemPrompt"]["content"][0]["text"],
        "Be brief."
    );
    assert!(
        callbacks
            .events()
            .iter()
            .all(|event| !matches!(event, AgentEvent::Warning { .. }))
    );
    session.close().unwrap();

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &connect_with(&agent, Arc::new(AntigravityLike)),
        &start.with_repo_instructions(false),
        &callbacks,
    );
    assert_eq!(
        agent.received("session/new")[1]["systemPrompt"]["content"][0]["text"],
        "Be brief."
    );
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::Warning { message }
            if message.starts_with("Antigravity loads the repository's own instructions (`GEMINI.md` and `AGENTS.md`)")
    )));
    session.close().unwrap();
}
