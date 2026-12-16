//! Signing in through the ACP client against the fake agent: pushed and requested statuses,
//! `authenticate` with URL elicitations and `$/cancel_request`, `logout`, and terminal sign-in
//! commands.

use std::{sync::Arc, thread, time::Duration};

use factory_acp::{
    client::{
        AcpAdapter, AcpAuthState, AcpConnection, ClientOptions, ErrorContext, RpcError,
        SessionOptions, SignInOptions, StandardAdapter, UrlOpening, run_terminal_auth,
    },
    sign_in::{antigravity, claude, codex},
    testing::{AuthBehavior, FakeAcpAgent, TerminalLogin},
};
use factory_module_api::{
    CancelToken, ModuleId,
    agent::{AgentError, AuthEvent, AuthMethodKind, AuthStatus, SandboxMode, SessionStartRequest},
    services::{ProcessExit, ProcessOutput, ProcessSpec, SessionEnvToken},
    testing::{RecordingAuthEvents, RecordingSessionCallbacks, TestHost},
};
use serde_json::{Map, json};

const WAIT: Duration = Duration::from_secs(10);

fn connect(agent: &FakeAcpAgent) -> Arc<AcpConnection> {
    connect_with(agent, Arc::new(StandardAdapter))
}

fn connect_with(agent: &FakeAcpAgent, adapter: Arc<dyn AcpAdapter>) -> Arc<AcpConnection> {
    AcpConnection::spawn(
        &agent.context(),
        ProcessSpec::new("/opt/agents/fake-agent").with_env("FAKE_HOME", "/data/fake"),
        ClientOptions::new("1.0.0")
            .with_terminal_auth(true)
            .with_elicitation_url(true)
            .with_cancel_grace(Duration::from_secs(2))
            .with_shutdown_grace(Duration::from_millis(200)),
        adapter,
        &CancelToken::new(),
    )
    .expect("the fake agent starts")
}

fn open(connection: &Arc<AcpConnection>) -> Result<(), AgentError> {
    connection
        .open_session(
            &SessionStartRequest::new("/w", SandboxMode::ReadOnly, SessionEnvToken::new("t")),
            Arc::new(RecordingSessionCallbacks::new()),
            SessionOptions::new().with_close_connection(false),
            &CancelToken::new(),
        )
        .map(drop)
}

#[test]
fn pushed_statuses_are_merged_with_the_legacy_account_details() {
    let agent = FakeAcpAgent::new()
        .pushing_status_on_initialize()
        .with_legacy_status(json!({ "kind": "account", "plan": "max", "email": "me@example.com" }));
    agent.set_signed_in(true);
    let connection = connect(&agent);
    let status = connection
        .auth_status(Duration::from_secs(5), &CancelToken::new())
        .unwrap()
        .expect("the agent pushed a status");
    assert!(status.is_signed_in());
    // Both pushes have landed once the legacy one is in.
    let status = if status.plan.is_none() {
        connection
            .wait_for_auth_push(1, Duration::from_secs(5), &CancelToken::new())
            .unwrap()
    } else {
        status
    };
    assert_eq!(status.plan.as_deref(), Some("max"));
    assert_eq!(status.account_kind.as_deref(), Some("account"));
    assert_eq!(
        status.to_auth_status(Vec::new()),
        AuthStatus::SignedIn {
            method_id: None,
            account_label: Some("me@example.com".into()),
            plan: Some("max".into()),
            shared_machine_wide: false,
            linked_login: false,
        }
    );
    assert!(agent.received("auth/status").is_empty());
}

#[test]
fn agents_that_offer_auth_status_are_asked() {
    let agent = FakeAcpAgent::new().with_capabilities(json!({ "auth": { "status": {} } }));
    let connection = connect(&agent);
    assert!(connection.agent_info().auth_status);
    let status = connection
        .auth_status(Duration::ZERO, &CancelToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(status.state, AcpAuthState::Unauthenticated);
    assert_eq!(agent.received("auth/status").len(), 1);
}

#[test]
fn an_initial_unknown_answer_waits_for_the_account_update() {
    let agent = FakeAcpAgent::new().with_deferred_auth_status();
    let connection = connect(&agent);
    let status = connection
        .auth_status(Duration::from_secs(2), &CancelToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(status.state, AcpAuthState::Unauthenticated);
}

#[test]
fn silent_agents_have_no_status() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    assert_eq!(
        connection
            .auth_status(Duration::from_millis(1), &CancelToken::new())
            .unwrap(),
        None
    );
}

#[test]
fn authenticate_signs_in_with_the_methods_meta() {
    let agent = FakeAcpAgent::new().requiring_auth().with_auth_methods(
        json!([{ "id": "api-key", "name": "API key", "description": "Use an OpenAI key" }]),
    );
    let connection = connect(&agent);
    assert!(matches!(
        open(&connection),
        Err(AgentError::AuthRequired { .. })
    ));

    let method = connection.agent_info().auth_method("api-key").unwrap();
    let shown = method.to_auth_method(AuthMethodKind::ApiKey);
    assert_eq!(shown.label, "API key");
    assert_eq!(shown.description.as_deref(), Some("Use an OpenAI key"));

    let pushes = connection.auth_pushes();
    let mut meta = Map::new();
    meta.insert("api-key".to_owned(), json!({ "apiKey": "sk-test" }));
    let events = RecordingAuthEvents::new();
    connection
        .authenticate("api-key", Some(meta), &events, None, &CancelToken::new())
        .unwrap();
    let sent = &agent.received("authenticate")[0];
    assert_eq!(sent["methodId"], "api-key");
    assert_eq!(sent["_meta"]["api-key"]["apiKey"], "sk-test");
    let status = connection
        .wait_for_auth_push(pushes, Duration::from_secs(5), &CancelToken::new())
        .unwrap();
    assert!(status.is_signed_in());
    open(&connection).unwrap();
}

#[test]
fn cancelling_a_browser_login_sends_cancel_request() {
    let agent = FakeAcpAgent::new().with_auth("chat-gpt", AuthBehavior::UntilCancelled);
    let connection = connect(&agent);
    let cancel = CancelToken::new();
    let canceller = {
        let cancel = cancel.clone();
        let agent = agent.clone();
        thread::spawn(move || {
            assert!(agent.wait_for("authenticate", 1, Duration::from_secs(5)));
            cancel.cancel();
        })
    };
    let result =
        connection.authenticate("chat-gpt", None, &RecordingAuthEvents::new(), None, &cancel);
    canceller.join().unwrap();
    assert_eq!(result, Err(AgentError::Cancelled));
    assert_eq!(agent.cancelled_requests().len(), 1);
    assert!(!agent.is_signed_in());
}

#[test]
fn a_login_that_takes_too_long_is_cancelled_and_times_out() {
    let agent = FakeAcpAgent::new().with_auth("chat-gpt", AuthBehavior::UntilCancelled);
    let connection = connect(&agent);
    let result = connection.authenticate(
        "chat-gpt",
        None,
        &RecordingAuthEvents::new(),
        Some(Duration::from_millis(10)),
        &CancelToken::new(),
    );
    assert!(
        matches!(result, Err(AgentError::Timeout { .. })),
        "{result:?}"
    );
    assert!(agent.wait_for("$/cancel_request", 1, Duration::from_secs(5)));
}

#[test]
fn a_device_code_elicitation_is_shown_and_accepted() {
    let agent = FakeAcpAgent::new().with_auth(
        "chat-gpt-device-code",
        AuthBehavior::Elicitation {
            url: "https://auth.openai.com/codex/device".into(),
            message: "Enter the code WXYZ-1234 to sign in to Codex".into(),
        },
    );
    let connection = connect(&agent);
    let events = RecordingAuthEvents::new();
    connection
        .authenticate(
            "chat-gpt-device-code",
            None,
            &events,
            None,
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        events.events(),
        [
            AuthEvent::DeviceCode {
                code: "WXYZ-1234".into(),
                verification_url: "https://auth.openai.com/codex/device".into(),
            },
            AuthEvent::Status {
                message: "Enter the code WXYZ-1234 to sign in to Codex".into()
            },
        ]
    );
    assert!(agent.is_signed_in());
}

#[test]
fn logout_signs_out() {
    let agent = FakeAcpAgent::new();
    agent.set_signed_in(true);
    let connection = connect(&agent);
    let pushes = connection.auth_pushes();
    connection.logout(&CancelToken::new()).unwrap();
    assert!(!agent.is_signed_in());
    let status = connection
        .wait_for_auth_push(pushes, Duration::from_secs(5), &CancelToken::new())
        .unwrap();
    assert_eq!(status.state, AcpAuthState::Unauthenticated);
}

fn claude_like() -> FakeAcpAgent {
    FakeAcpAgent::new().with_auth_methods(json!([{
        "id": "claude-ai-login",
        "name": "Claude subscription",
        "_meta": { "terminal-auth": {
            "command": "/opt/agents/fake-agent",
            "args": ["--cli", "auth", "login", "--claudeai"],
            "label": "Claude Login",
        }}
    }]))
}

#[test]
fn terminal_sign_in_runs_the_methods_command_with_the_agents_environment() {
    let agent = claude_like().with_terminal_login(TerminalLogin::new(
        ["--cli", "auth", "login", "--claudeai"],
        "https://claude.ai/oauth/authorize?code=true",
    ));
    let connection = connect(&agent);
    let command = connection
        .agent_info()
        .auth_method("claude-ai-login")
        .and_then(|method| method.terminal.clone())
        .expect("the method has a terminal command");
    assert_eq!(command.label.as_deref(), Some("Claude Login"));
    let spec = command.spec(connection.spec());

    let events = RecordingAuthEvents::new();
    run_terminal_auth(
        &agent.context(),
        spec,
        UrlOpening::AlreadyOpened,
        &events,
        Some(Duration::from_secs(10)),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        events.events(),
        [
            AuthEvent::already_opened_url("https://claude.ai/oauth/authorize?code=true"),
            AuthEvent::Status {
                message: "Login successful.".into()
            },
        ]
    );
    assert!(agent.is_signed_in());
    let login = agent.spawned().pop().unwrap();
    assert_eq!(login.args, ["--cli", "auth", "login", "--claudeai"]);
    assert_eq!(
        login.env.get("FAKE_HOME").map(String::as_str),
        Some("/data/fake")
    );
}

#[test]
fn cancelling_as_the_terminal_login_exits_takes_precedence_over_its_signal() {
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::new(ModuleId::from_static("bruk.test-agent"), dir.path());
    // The scripted process has already exited on the first poll. Cancel while the client
    // delivers its last line, before it interprets the exit status.
    host.process().stub_any_args(
        "fake-agent",
        ProcessOutput::new(ProcessExit::killed(9), "Waiting for login.\n", ""),
    );
    let cancel = CancelToken::new();
    let result = run_terminal_auth(
        &host.context(),
        ProcessSpec::new("fake-agent"),
        UrlOpening::HostOpens,
        &|_| cancel.cancel(),
        Some(WAIT),
        &cancel,
    );
    assert_eq!(result, Err(AgentError::Cancelled));
}

#[test]
fn a_failed_terminal_sign_in_says_how_it_ended() {
    let agent = claude_like().with_terminal_login(
        TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            "https://claude.ai/oauth",
        )
        .with_exit_code(1),
    );
    let connection = connect(&agent);
    let spec = connection.agent_info().auth_methods[0]
        .terminal
        .as_ref()
        .unwrap()
        .spec(connection.spec());
    let result = run_terminal_auth(
        &agent.context(),
        spec,
        UrlOpening::HostOpens,
        &RecordingAuthEvents::new(),
        None,
        &CancelToken::new(),
    );
    match result {
        Err(AgentError::ProcessFailed { message, exit_code }) => {
            assert_eq!(exit_code, Some(1));
            assert!(message.contains("exited with code 1"), "{message}");
            assert!(message.contains("the browser was closed"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!agent.is_signed_in());
}

/// The parts of the Codex module's adapter that sign in.
struct CodexLike;

impl AcpAdapter for CodexLike {
    fn label(&self) -> &str {
        "Codex"
    }

    fn sign_in_output_events(&self, method_id: &str, line: &str, _stderr: bool) -> Vec<AuthEvent> {
        codex::sign_in_output_events(method_id, line)
    }

    fn classify_error(&self, error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        codex::classify_error(error, context)
    }
}

const GOOGLE_URL: &str = "https://accounts.google.com/o/oauth2/auth?client_id=agy&state=1";

fn antigravity_like(behavior: AuthBehavior) -> FakeAcpAgent {
    FakeAcpAgent::new()
        .with_auth_methods(json!([{ "id": "oauth-personal", "name": "Sign in with Google" }]))
        .with_auth(antigravity::GOOGLE_LOGIN, behavior)
}

/// Runs `sign_in`, letting the agent's [`AuthBehavior::prints_url`] sign-in finish once its URL
/// has reached `events`: the agent prints it on stderr, which is read apart from its answer.
fn once_the_url_is_shown<T>(
    agent: &FakeAcpAgent,
    events: &RecordingAuthEvents,
    sign_in: impl FnOnce() -> T,
) -> T {
    thread::scope(|scope| {
        scope.spawn(|| {
            events.wait_for_event(|event| matches!(event, AuthEvent::OpenUrl { .. }), WAIT);
            agent.release_auth();
        });
        sign_in()
    })
}

#[test]
fn a_url_printed_while_signing_in_is_shown_once_for_the_host_to_open() {
    let agent = antigravity_like(AuthBehavior::prints_url(GOOGLE_URL));
    let connection = connect(&agent);
    let events = RecordingAuthEvents::new();
    let status = once_the_url_is_shown(&agent, &events, || {
        connection.sign_in(
            antigravity::GOOGLE_LOGIN,
            SignInOptions::new(Some(WAIT)),
            &events,
            &CancelToken::new(),
        )
    })
    .unwrap();
    assert!(status.is_signed_in());
    // Printed twice, shown once.
    assert_eq!(events.events(), [AuthEvent::open_url(GOOGLE_URL)]);
    assert!(matches!(
        antigravity::auth_status(&status, Vec::new()),
        AuthStatus::SignedIn {
            shared_machine_wide: true,
            ..
        }
    ));
}

#[test]
fn an_abandoned_browser_login_is_cancelled_with_cancel_request() {
    let agent = antigravity_like(AuthBehavior::prints_url_and_waits(GOOGLE_URL));
    let connection = connect(&agent);
    let cancel = CancelToken::new();
    let events = Arc::new(RecordingAuthEvents::new());
    let canceller = {
        let (cancel, events) = (cancel.clone(), events.clone());
        thread::spawn(move || {
            events.wait_for_event(|_| true, WAIT);
            cancel.cancel();
        })
    };
    let result = connection.sign_in(
        antigravity::GOOGLE_LOGIN,
        SignInOptions::new(None),
        &*events,
        &cancel,
    );
    canceller.join().unwrap();
    assert_eq!(result.unwrap_err(), AgentError::Cancelled);
    assert_eq!(events.events(), [AuthEvent::open_url(GOOGLE_URL)]);
    assert_eq!(agent.cancelled_requests().len(), 1);
    assert!(!agent.is_signed_in());

    // The connection can sign in again straight away.
    let again = connection.sign_in(
        antigravity::GOOGLE_LOGIN,
        SignInOptions::new(Some(Duration::from_millis(10))),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(again, Err(AgentError::Timeout { .. })),
        "{again:?}"
    );
}

#[test]
fn codex_shows_its_browser_logins_url_as_already_opened() {
    let agent = FakeAcpAgent::new()
        .with_auth_methods(json!([{ "id": "chat-gpt", "name": "ChatGPT" }]))
        .with_auth(
            codex::BROWSER_LOGIN,
            AuthBehavior::prints_url("https://auth.openai.com/oauth/authorize?originator=bruk"),
        );
    let connection = connect_with(&agent, Arc::new(CodexLike));
    let events = RecordingAuthEvents::new();
    once_the_url_is_shown(&agent, &events, || {
        connection.sign_in(
            codex::BROWSER_LOGIN,
            codex::sign_in_options(&factory_module_api::agent::SignInRequest::new(
                codex::BROWSER_LOGIN,
            ))
            .unwrap(),
            &events,
            &CancelToken::new(),
        )
    })
    .unwrap();
    assert_eq!(
        events.events(),
        [AuthEvent::already_opened_url(
            "https://auth.openai.com/oauth/authorize?originator=bruk"
        )]
    );
}

#[test]
fn codex_says_when_its_browser_logins_port_is_taken() {
    let agent = FakeAcpAgent::new()
        .with_auth_methods(json!([{ "id": "chat-gpt", "name": "ChatGPT" }]))
        .with_auth(
            codex::BROWSER_LOGIN,
            AuthBehavior::Fails {
                code: -32603,
                message: "failed to start login server on 127.0.0.1:1455: Address already in use (os error 48)".into(),
            },
        );
    let connection = connect_with(&agent, Arc::new(CodexLike));
    let err = connection
        .sign_in(
            codex::BROWSER_LOGIN,
            SignInOptions::new(Some(Duration::from_secs(10))),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(err.to_string().contains("port 1455 is in use"), "{err}");
}

#[test]
fn sign_in_runs_a_terminal_method_and_reads_the_status_again() {
    let agent = claude_like()
        .with_capabilities(json!({ "auth": { "status": {}, "logout": {} } }))
        .with_terminal_login(TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            "https://claude.ai/oauth/authorize?code=true",
        ));
    let connection = connect(&agent);
    let methods = claude::methods(connection.agent_info());
    // The adapter's subscription login, then Bruk's own API key, Bedrock and Vertex sign-ins.
    let ids: Vec<_> = methods.iter().map(|method| method.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            claude::SUBSCRIPTION_LOGIN,
            claude::API_KEY_LOGIN,
            claude::BEDROCK_LOGIN,
            claude::VERTEX_LOGIN
        ]
    );
    let events = RecordingAuthEvents::new();
    let status = connection
        .sign_in(
            claude::SUBSCRIPTION_LOGIN,
            claude::sign_in_options(Some(Duration::from_secs(10))),
            &events,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(status.is_signed_in());
    assert_eq!(
        events.events()[0],
        AuthEvent::already_opened_url("https://claude.ai/oauth/authorize?code=true")
    );
    assert_eq!(agent.received("auth/status").len(), 1);
    assert!(agent.received("authenticate").is_empty());
}

/// An agent without `auth/status` that pushed a signed-out status before signing in, and pushes
/// nothing after, reads as signed in: the method worked, and the push from before is stale.
#[test]
fn a_sign_in_no_push_follows_reads_as_signed_in_rather_than_the_stale_push() {
    let agent = claude_like()
        .pushing_status_on_initialize()
        .with_terminal_login(TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            "https://claude.ai/oauth/authorize?code=true",
        ));
    let connection = connect(&agent);
    assert!(!connection.agent_info().auth_status);
    let before = connection
        .auth_status(Duration::from_secs(5), &CancelToken::new())
        .unwrap()
        .expect("the agent pushed a status");
    assert_eq!(before.state, AcpAuthState::Unauthenticated);

    let pushes = connection.auth_pushes();
    // The sign-in waits out its status wait for a push that never comes.
    let status = connection
        .sign_in(
            claude::SUBSCRIPTION_LOGIN,
            claude::sign_in_options(Some(WAIT)).with_status_wait(Duration::from_millis(1)),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(agent.is_signed_in());
    assert_eq!(
        connection.auth_pushes(),
        pushes,
        "the agent pushed a status after signing in"
    );
    assert_eq!(status.state, AcpAuthState::Authenticated, "{status:?}");
}

#[test]
fn a_terminal_login_left_waiting_is_stopped_by_the_timeout_and_by_cancel() {
    let agent = claude_like().with_terminal_login(
        TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            "https://claude.ai/oauth/authorize?code=true",
        )
        .waiting(),
    );
    let connection = connect(&agent);
    let started = std::time::Instant::now();
    let result = connection.sign_in(
        claude::SUBSCRIPTION_LOGIN,
        claude::sign_in_options(Some(Duration::from_millis(10))),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(result, Err(AgentError::Timeout { .. })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let cancel = CancelToken::new();
    let events = Arc::new(RecordingAuthEvents::new());
    let canceller = {
        let (cancel, events) = (cancel.clone(), events.clone());
        thread::spawn(move || {
            events.wait_for_event(|_| true, WAIT);
            cancel.cancel();
        })
    };
    let result = connection.sign_in(
        claude::SUBSCRIPTION_LOGIN,
        claude::sign_in_options(None),
        &*events,
        &cancel,
    );
    canceller.join().unwrap();
    assert_eq!(result.unwrap_err(), AgentError::Cancelled);
    assert!(!agent.is_signed_in());
}

/// Cancelling once the method has worked stops the wait for the status the agent pushes next at
/// once, rather than after the status wait (an hour here).
#[test]
fn cancelling_while_the_status_is_read_again_stops_the_sign_in_at_once() {
    let agent = claude_like().with_terminal_login(TerminalLogin::new(
        ["--cli", "auth", "login", "--claudeai"],
        "https://claude.ai/oauth/authorize?code=true",
    ));
    let connection = connect(&agent);
    assert!(!connection.agent_info().auth_status);
    let cancel = CancelToken::new();
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            // The login's last line, printed once it has signed the agent in.
            events.wait_for_event(
                |event| matches!(event, AuthEvent::Status { message } if message == "Login successful."),
                WAIT,
            );
            cancel.cancel();
        });
        connection.sign_in(
            claude::SUBSCRIPTION_LOGIN,
            claude::sign_in_options(None).with_status_wait(Duration::from_secs(3600)),
            &events,
            &cancel,
        )
    });
    assert_eq!(result.unwrap_err(), AgentError::Cancelled);
    assert!(agent.is_signed_in());
}

#[test]
fn a_method_the_agent_doesnt_offer_is_unsupported() {
    let agent = FakeAcpAgent::new();
    let connection = connect(&agent);
    let result = connection.sign_in(
        "nope",
        SignInOptions::new(None),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(result, Err(AgentError::Unsupported { .. })),
        "{result:?}"
    );
    assert!(agent.received("authenticate").is_empty());
}
