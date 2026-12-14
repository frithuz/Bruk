//! Signing in through the host end to end (BRUK-19): the fake ACP agent made to sign in like
//! Claude, Codex and Antigravity with `factory_acp::sign_in`, and modules that misbehave.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

use factory_acp::{
    client::{
        AcpAdapter, AcpAuthState, AcpAuthStatus, AcpConnection, ClientOptions, ErrorContext,
        RpcError, SignInOptions,
    },
    sign_in::{antigravity, claude, codex},
    testing::{AuthBehavior, FakeAcpAgent, TerminalLogin},
};
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentDescriptor, AgentError, AgentProvider, AgentSession, AgentSessionCallbacks,
        AgentStatus, AuthEvent, AuthEventSink, AuthStatus, InstallStatus, SessionStartRequest,
        SignInRequest,
    },
    services::ProcessSpec,
    testing::RecordingAuthEvents,
};
use serde_json::json;

use crate::{FakeClock, HostError, ModuleHost, ModuleHostConfig, lock, tests::Latch};

/// How long a test waits for what it's sure comes before it fails.
const SURE: Duration = Duration::from_secs(10);

const GOOGLE_URL: &str = "https://accounts.google.com/o/oauth2/auth?client_id=agy&state=1";
const CLAUDE_URL: &str = "https://claude.ai/oauth/authorize?code=true";
const DEVICE_URL: &str = "https://auth.openai.com/codex/device";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Agent {
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    /// The methods `initialize` lists, as each agent does.
    fn auth_methods(self) -> serde_json::Value {
        match self {
            Self::Claude => json!([{
                "id": "claude-ai-login", "name": "Claude subscription",
                "_meta": { "terminal-auth": {
                    "command": "/opt/agents/claude-agent-acp",
                    "args": ["--cli", "auth", "login", "--claudeai"],
                }}
            }]),
            Self::Codex => json!([
                { "id": "chat-gpt-device-code", "name": "ChatGPT (code)" },
                { "id": "chat-gpt", "name": "ChatGPT" },
                { "id": "api-key", "name": "API key" },
            ]),
            Self::Antigravity => json!([{ "id": "oauth-personal", "name": "Sign in with Google" }]),
        }
    }
}

/// The parts of each agent module's adapter that sign in.
struct Adapter(Agent);

impl AcpAdapter for Adapter {
    fn label(&self) -> &str {
        self.0.id()
    }

    fn sign_in_output_events(&self, method_id: &str, line: &str, _stderr: bool) -> Vec<AuthEvent> {
        match self.0 {
            Agent::Codex => codex::sign_in_output_events(method_id, line),
            Agent::Antigravity => antigravity::sign_in_output_events(line),
            Agent::Claude => Vec::new(),
        }
    }

    fn classify_error(&self, error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        match self.0 {
            Agent::Codex => codex::classify_error(error, context),
            _ => None,
        }
    }
}

/// Signs in the way each agent module does.
struct Provider {
    agent: Agent,
    fake: FakeAcpAgent,
    /// Codex's private home, and where the user's own Codex keeps its login.
    codex_home: PathBuf,
    user_auth_file: PathBuf,
}

impl Provider {
    fn connect(&self, cancel: &CancelToken) -> Result<Arc<AcpConnection>, AgentError> {
        let options = ClientOptions::new("0.0.0-test")
            .with_terminal_auth(self.agent == Agent::Claude)
            .with_elicitation_url(self.agent == Agent::Codex)
            .with_cancel_grace(Duration::from_secs(2))
            .with_shutdown_grace(Duration::from_millis(200));
        AcpConnection::spawn(
            &self.fake.context(),
            ProcessSpec::new(format!("/opt/agents/{}", self.agent.id())),
            options,
            Arc::new(Adapter(self.agent)),
            cancel,
        )
    }

    fn status_for(&self, status: &AcpAuthStatus) -> AuthStatus {
        match self.agent {
            Agent::Claude => claude::auth_status(status, Vec::new()),
            Agent::Antigravity => antigravity::auth_status(status, Vec::new()),
            Agent::Codex => codex::auth_status(
                status,
                &codex::PrivateLogin::read(&self.codex_home).unwrap(),
                Vec::new(),
            ),
        }
    }
}

impl AgentProvider for Provider {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static(self.agent.id()), "Fake", "Fk")
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_in(),
        ))
    }

    fn sign_in(
        &self,
        _ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        let timeout = Some(request.timeout());
        let options = match self.agent {
            Agent::Claude => claude::sign_in_options(timeout),
            Agent::Antigravity => SignInOptions::new(timeout),
            Agent::Codex => {
                if request.method_id == codex::USER_LOGIN {
                    codex::use_user_login(&self.codex_home, &self.user_auth_file)
                        .map_err(|err| ModuleError::other(err.to_string()))?;
                    return Ok(self.status_for(&AcpAuthStatus::new(AcpAuthState::Authenticated)));
                }
                codex::prepare_private_sign_in(&self.codex_home)
                    .map_err(|err| ModuleError::other(err.to_string()))?;
                if let Some(status) = codex::sign_in_status(&request.method_id) {
                    events.emit(status);
                }
                codex::sign_in_options(&request)?
            }
        };
        let connection = self.connect(cancel)?;
        let status = connection.sign_in(&request.method_id, options, events, cancel)?;
        Ok(self.status_for(&status))
    }

    fn sign_out(&self, _ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        let cancel = CancelToken::new();
        if self.agent == Agent::Codex {
            codex::sign_out(&self.codex_home, Some(&self.user_auth_file), || {
                self.connect(&cancel)?.logout(&cancel)
            })?;
        } else {
            self.connect(&cancel)?.logout(&cancel)?;
        }
        Ok(AuthStatus::signed_out([]))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        _request: SessionStartRequest,
        _callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        Err(AgentError::Unsupported {
            operation: "sessions".into(),
        })
    }
}

/// A module whose sign-in is a closure.
type Script = dyn Fn(&SignInRequest, &dyn AuthEventSink, &CancelToken) -> Result<AuthStatus, ModuleError>
    + Send
    + Sync;

struct Scripted(Arc<Script>);

impl AgentProvider for Scripted {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("scripted"), "Scripted", "Sc")
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_out([]),
        ))
    }

    fn sign_in(
        &self,
        _ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        (self.0)(&request, events, cancel)
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        _request: SessionStartRequest,
        _callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        Err(AgentError::Unsupported {
            operation: "sessions".into(),
        })
    }
}

struct OneAgent {
    id: &'static str,
    provider: Arc<dyn AgentProvider>,
}

impl Module for OneAgent {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.sign-in-test"), "Test", "1.0.0")
            .with_capability(Capability::process())
            .with_agent_provider(AgentProviderId::from_static(self.id))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::clone(&self.provider)]
    }
}

struct Fixture {
    home: tempfile::TempDir,
    host: ModuleHost,
    fake: FakeAcpAgent,
    /// The pages the host opened in the "browser".
    opened: Arc<Mutex<Vec<String>>>,
    /// What the host's sign-ins read their timeouts by.
    clock: FakeClock,
}

impl Fixture {
    fn codex_home(&self) -> PathBuf {
        self.home.path().join("codex-home")
    }

    fn user_auth_file(&self) -> PathBuf {
        self.home.path().join("user/.codex/auth.json")
    }

    fn opened(&self) -> Vec<String> {
        lock(&self.opened).clone()
    }
}

fn start(id: &'static str, provider: Arc<dyn AgentProvider>, grace: Duration) -> ModuleHost {
    start_configured(id, provider, |config| config.with_sign_in_stop_grace(grace))
}

/// [`start`], with the host's configuration set by `configure`.
fn start_configured(
    id: &'static str,
    provider: Arc<dyn AgentProvider>,
    configure: impl FnOnce(ModuleHostConfig) -> ModuleHostConfig,
) -> ModuleHost {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        configure(ModuleHostConfig::new(home.path().join("modules"))),
        vec![Arc::new(OneAgent { id, provider })],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    host
}

fn with_opener(host: &ModuleHost) -> Arc<Mutex<Vec<String>>> {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&opened);
    host.set_browser_opener(Some(Arc::new(move |url: &str| {
        lock(&record).push(url.to_owned());
        Ok(())
    })));
    opened
}

fn fixture(agent: Agent, behave: impl FnOnce(FakeAcpAgent) -> FakeAcpAgent) -> Fixture {
    let fake = behave(FakeAcpAgent::new().with_auth_methods(agent.auth_methods()));
    let home = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider {
        agent,
        fake: fake.clone(),
        codex_home: home.path().join("codex-home"),
        user_auth_file: home.path().join("user/.codex/auth.json"),
    });
    let clock = FakeClock::new();
    let host = start_configured(agent.id(), provider, |config| {
        config
            .with_sign_in_stop_grace(Duration::from_secs(5))
            .with_clock(clock.clone())
    });
    let opened = with_opener(&host);
    Fixture {
        home,
        host,
        fake,
        opened,
        clock,
    }
}

/// The agent's sign-in as it stands once it has passed on to `events` an event that `shown`
/// likes: a sign-in keeps what it shows before passing it on.
fn progress_once_shown(
    host: &ModuleHost,
    provider: &str,
    events: &RecordingAuthEvents,
    shown: impl Fn(&AuthEvent) -> bool,
) -> crate::SignInProgress {
    assert!(
        events.wait_for_event(shown, SURE).is_some(),
        "the sign-in never got there"
    );
    host.sign_in_progress(provider)
        .expect("the sign-in has ended")
}

#[test]
fn antigravitys_printed_page_is_opened_once_and_its_login_is_shared_machine_wide() {
    let fixture = fixture(Agent::Antigravity, |fake| {
        fake.with_auth(
            antigravity::GOOGLE_LOGIN,
            AuthBehavior::prints_url(GOOGLE_URL),
        )
    });
    let events = RecordingAuthEvents::new();
    let status = thread::scope(|scope| {
        // The agent signs in once the page it printed has come through.
        scope.spawn(|| {
            events.wait_for_event(
                |event| matches!(event, AuthEvent::OpenUrl { .. }),
                Duration::from_secs(10),
            );
            fixture.fake.release_auth();
        });
        fixture.host.sign_in(
            "antigravity",
            SignInRequest::new(antigravity::GOOGLE_LOGIN),
            &events,
            &CancelToken::new(),
        )
    })
    .unwrap();
    assert_eq!(fixture.opened(), [GOOGLE_URL]);
    assert_eq!(events.events(), [AuthEvent::already_opened_url(GOOGLE_URL)]);
    assert!(matches!(
        status,
        AuthStatus::SignedIn {
            shared_machine_wide: true,
            linked_login: false,
            ..
        }
    ));
    assert!(!fixture.host.is_signing_in("antigravity"));
}

#[test]
fn claudes_login_opens_the_browser_itself_so_bruk_only_shows_the_page() {
    let fixture = fixture(Agent::Claude, |fake| {
        fake.with_capabilities(json!({ "auth": { "status": {}, "logout": {} } }))
            .with_terminal_login(TerminalLogin::new(
                ["--cli", "auth", "login", "--claudeai"],
                CLAUDE_URL,
            ))
    });
    let events = RecordingAuthEvents::new();
    let status = fixture
        .host
        .sign_in(
            "claude",
            SignInRequest::new(claude::SUBSCRIPTION_LOGIN),
            &events,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(fixture.opened().is_empty(), "{:?}", fixture.opened());
    assert_eq!(
        events.events()[0],
        AuthEvent::already_opened_url(CLAUDE_URL)
    );
    assert!(status.is_signed_in());
}

#[test]
fn cancel_stops_codexs_browser_login_and_frees_the_agent_for_another_sign_in() {
    let fixture = fixture(Agent::Codex, |fake| {
        fake.with_auth(codex::BROWSER_LOGIN, AuthBehavior::UntilCancelled)
    });
    let host = &fixture.host;
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        let signing_in = scope.spawn(|| {
            host.sign_in(
                "codex",
                SignInRequest::new(codex::BROWSER_LOGIN),
                &events,
                &CancelToken::new(),
            )
        });
        let progress = progress_once_shown(host, "codex", &events, |event| {
            matches!(event, AuthEvent::Status { .. })
        });
        assert_eq!(progress.method_id, codex::BROWSER_LOGIN);
        assert!(!progress.stopping);
        assert!(progress.time_left() > Duration::from_secs(60));
        assert!(
            fixture
                .fake
                .wait_for("authenticate", 1, Duration::from_secs(5))
        );

        // One sign-in at a time.
        let second = host.sign_in(
            "codex",
            SignInRequest::new(codex::DEVICE_CODE),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        );
        assert!(
            matches!(second, Err(HostError::SignInInProgress(_))),
            "{second:?}"
        );

        assert!(host.cancel_sign_in("codex"));
        signing_in.join().unwrap()
    });
    assert!(
        matches!(result, Err(HostError::Agent(AgentError::Cancelled))),
        "{result:?}"
    );
    assert_eq!(fixture.fake.cancelled_requests().len(), 1);
    assert!(!host.is_signing_in("codex"));
    assert!(!host.cancel_sign_in("codex"));

    let status = host
        .sign_in(
            "codex",
            SignInRequest::new(codex::API_KEY).with_secret_input("sk-test-0123456789"),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(status.is_signed_in());
}

#[test]
fn codexs_device_code_is_shown_with_its_page() {
    let fixture = fixture(Agent::Codex, |fake| {
        fake.with_auth(
            codex::DEVICE_CODE,
            AuthBehavior::Elicitation {
                url: DEVICE_URL.into(),
                message: "Enter the code WXYZ-1234 to sign in to Codex".into(),
            },
        )
    });
    let events = RecordingAuthEvents::new();
    fixture
        .host
        .sign_in(
            "codex",
            SignInRequest::new(codex::DEVICE_CODE),
            &events,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(events.events().contains(&AuthEvent::DeviceCode {
        code: "WXYZ-1234".into(),
        verification_url: DEVICE_URL.into(),
    }));
    // The code is shown with its page; nothing is opened by itself.
    assert!(fixture.opened().is_empty());
}

#[test]
fn an_abandoned_sign_in_times_out_and_is_cancelled() {
    let fixture = fixture(Agent::Antigravity, |fake| {
        fake.with_auth(
            antigravity::GOOGLE_LOGIN,
            AuthBehavior::prints_url_and_waits(GOOGLE_URL),
        )
    });
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        let signing_in = scope.spawn(|| {
            fixture.host.sign_in(
                "antigravity",
                SignInRequest::new(antigravity::GOOGLE_LOGIN).with_timeout_secs(1),
                &events,
                &CancelToken::new(),
            )
        });
        // Once its page is shown, nothing more comes for the timeout.
        assert!(
            events
                .wait_for_event(|event| matches!(event, AuthEvent::OpenUrl { .. }), SURE)
                .is_some()
        );
        fixture.clock.advance(Duration::from_secs(1));
        signing_in.join().unwrap()
    });
    assert_eq!(
        result.unwrap_err(),
        HostError::Agent(AgentError::Timeout {
            after_secs: Some(1)
        })
    );
    assert!(
        fixture
            .fake
            .wait_for("$/cancel_request", 1, Duration::from_secs(5))
    );
    assert_eq!(fixture.opened(), [GOOGLE_URL]);
    assert!(!fixture.host.is_signing_in("antigravity"));
}

#[test]
fn quitting_stops_a_sign_in() {
    let fixture = fixture(Agent::Claude, |fake| {
        fake.with_terminal_login(
            TerminalLogin::new(["--cli", "auth", "login", "--claudeai"], CLAUDE_URL).waiting(),
        )
    });
    let host = &fixture.host;
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        let signing_in = scope.spawn(|| {
            host.sign_in(
                "claude",
                SignInRequest::new(claude::SUBSCRIPTION_LOGIN),
                &events,
                &CancelToken::new(),
            )
        });
        let progress = progress_once_shown(host, "claude", &events, |event| {
            matches!(event, AuthEvent::OpenUrl { .. })
        });
        assert!(progress.url().is_some());
        host.shutdown();
        signing_in.join().unwrap()
    });
    assert!(
        matches!(result, Err(HostError::Agent(AgentError::Cancelled))),
        "{result:?}"
    );
    assert!(!fixture.fake.is_signed_in());
}

#[test]
fn signing_out_of_a_linked_codex_login_only_unlinks_it() {
    let fixture = fixture(Agent::Codex, |fake| fake);
    let user = fixture.user_auth_file();
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, r#"{"tokens":"user"}"#).unwrap();
    fixture.fake.set_signed_in(true);

    let status = fixture
        .host
        .sign_in(
            "codex",
            SignInRequest::new(codex::USER_LOGIN),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(matches!(
        status,
        AuthStatus::SignedIn {
            linked_login: true,
            ..
        }
    ));
    assert!(
        codex::PrivateLogin::read(&fixture.codex_home())
            .unwrap()
            .is_user_login()
    );

    fixture.host.sign_out("codex").unwrap();
    assert!(
        fixture.fake.received("logout").is_empty(),
        "logout would revoke the user's own tokens"
    );
    assert_eq!(
        std::fs::read_to_string(&user).unwrap(),
        r#"{"tokens":"user"}"#
    );
    assert_eq!(
        codex::PrivateLogin::read(&fixture.codex_home()).unwrap(),
        codex::PrivateLogin::None
    );

    // Bruk's own login, signed in inside the private home, is signed out with logout.
    fixture
        .host
        .sign_in(
            "codex",
            SignInRequest::new(codex::API_KEY).with_secret_input("sk-test-0123456789"),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    std::fs::write(fixture.codex_home().join(codex::AUTH_FILE), "{}").unwrap();
    fixture.host.sign_out("codex").unwrap();
    assert_eq!(fixture.fake.received("logout").len(), 1);
}

#[test]
fn a_module_that_ignores_cancel_is_left_behind() {
    // Deaf to Cancel, it goes on until the test ends.
    let release = Arc::new(Latch::default());
    let ended = Arc::new(AtomicU32::new(0));
    let script: Arc<Script> = {
        let release = Arc::clone(&release);
        let ended = Arc::clone(&ended);
        Arc::new(move |_request, events, _cancel| {
            events.emit(AuthEvent::Status {
                message: "Waiting forever".into(),
            });
            release.wait_timeout(SURE);
            ended.fetch_add(1, Ordering::SeqCst);
            Ok(AuthStatus::signed_in())
        })
    };
    let host = start(
        "scripted",
        Arc::new(Scripted(Arc::clone(&script))),
        Duration::from_millis(200),
    );
    let host = &host;
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        let signing_in = scope.spawn(|| {
            host.sign_in(
                "scripted",
                SignInRequest::new("browser"),
                &events,
                &CancelToken::new(),
            )
        });
        let progress = progress_once_shown(host, "scripted", &events, |event| {
            matches!(event, AuthEvent::Status { .. })
        });
        assert_eq!(progress.message(), Some("Waiting forever"));
        host.cancel_sign_in("scripted");
        assert!(host.sign_in_progress("scripted").unwrap().stopping);
        signing_in.join().unwrap()
    });
    assert_eq!(result.unwrap_err(), HostError::Agent(AgentError::Cancelled));
    assert_eq!(ended.load(Ordering::SeqCst), 0, "the module is still going");
    assert!(!host.is_signing_in("scripted"));

    // The timeout leaves it behind the same way: here once the clock has passed it, with no grace
    // after it.
    let clock = FakeClock::new();
    let host = start_configured("scripted", Arc::new(Scripted(script)), |config| {
        config
            .with_sign_in_stop_grace(Duration::ZERO)
            .with_clock(clock.clone())
    });
    let events = RecordingAuthEvents::new();
    let result = thread::scope(|scope| {
        let signing_in = scope.spawn(|| {
            host.sign_in(
                "scripted",
                SignInRequest::new("browser").with_timeout_secs(1),
                &events,
                &CancelToken::new(),
            )
        });
        assert!(
            events
                .wait_for_event(|event| matches!(event, AuthEvent::Status { .. }), SURE)
                .is_some()
        );
        clock.advance(Duration::from_secs(1));
        signing_in.join().unwrap()
    });
    assert_eq!(
        result.unwrap_err(),
        HostError::Agent(AgentError::Timeout {
            after_secs: Some(1)
        })
    );
    assert_eq!(ended.load(Ordering::SeqCst), 0, "the module is still going");
    release.open();
}

#[test]
fn a_typed_key_is_redacted_and_only_safe_pages_are_opened() {
    const KEY: &str = "sk-proj-SECRET0123456789";
    let script: Arc<Script> = Arc::new(|request, events, _cancel| {
        let key = request.secret_input.as_ref().unwrap().expose().to_owned();
        events.emit(AuthEvent::Status {
            message: format!("Checking {key}"),
        });
        events.emit(AuthEvent::open_url("file:///etc/passwd"));
        events.emit(AuthEvent::open_url("https://example.com/verify"));
        events.emit(AuthEvent::open_url("https://example.com/verify"));
        Err(ModuleError::from(AgentError::AuthRequired {
            message: format!("The key {key} was refused"),
        }))
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    let opened = with_opener(&host);
    let events = RecordingAuthEvents::new();
    let result = host.sign_in(
        "scripted",
        SignInRequest::new("api-key").with_secret_input(KEY),
        &events,
        &CancelToken::new(),
    );
    match result {
        Err(HostError::Agent(AgentError::AuthRequired { message })) => {
            assert!(!message.contains(KEY), "{message}");
        }
        other => panic!("{other:?}"),
    }
    let shown = format!("{:?}", events.events());
    assert!(!shown.contains(KEY), "{shown}");
    assert_eq!(*lock(&opened), ["https://example.com/verify"]);
    assert_eq!(
        events.events()[1..],
        [
            AuthEvent::Status {
                message: "The agent asked to open file:///etc/passwd, which Bruk doesn't open."
                    .into()
            },
            AuthEvent::already_opened_url("https://example.com/verify"),
            AuthEvent::already_opened_url("https://example.com/verify"),
        ]
    );
}

#[test]
fn a_typed_key_is_redacted_from_the_signed_in_status() {
    const KEY: &str = "sk-proj-SECRET0123456789";
    let script: Arc<Script> = Arc::new(|request, _events, _cancel| {
        let key = request.secret_input.as_ref().unwrap().expose().to_owned();
        Ok(AuthStatus::SignedIn {
            method_id: Some("api-key".into()),
            account_label: Some(format!("Key {key}")),
            plan: None,
            shared_machine_wide: false,
            linked_login: false,
        })
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    let status = host
        .sign_in(
            "scripted",
            SignInRequest::new("api-key").with_secret_input(KEY),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    match status {
        AuthStatus::SignedIn {
            account_label: Some(label),
            ..
        } => {
            assert!(label.starts_with("Key "), "{label}");
            assert!(!label.contains(KEY), "{label}");
        }
        other => panic!("{other:?}"),
    }
}

/// A page Bruk couldn't open the browser for is passed on unopened, with a line saying so, for
/// the user to open themselves.
#[test]
fn a_page_the_browser_couldnt_open_is_passed_on_unopened_with_why() {
    let script: Arc<Script> = Arc::new(|_request, events, _cancel| {
        events.emit(AuthEvent::open_url(GOOGLE_URL));
        Ok(AuthStatus::signed_in())
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    host.set_browser_opener(Some(Arc::new(|_url: &str| -> Result<(), String> {
        Err("no default browser".to_owned())
    })));
    let events = RecordingAuthEvents::new();
    host.sign_in(
        "scripted",
        SignInRequest::new("browser"),
        &events,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        events.events(),
        [
            AuthEvent::open_url(GOOGLE_URL),
            AuthEvent::Status {
                message: "Bruk couldn't open your browser (no default browser). Open the link to \
                          sign in."
                    .into()
            },
        ]
    );
}

#[test]
fn without_an_opener_pages_are_passed_on_for_the_caller_to_open() {
    let script: Arc<Script> = Arc::new(|_request, events, _cancel| {
        events.emit(AuthEvent::open_url(GOOGLE_URL));
        Ok(AuthStatus::signed_in())
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    let events = RecordingAuthEvents::new();
    host.sign_in(
        "scripted",
        SignInRequest::new("browser"),
        &events,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(events.events(), [AuthEvent::open_url(GOOGLE_URL)]);
}

#[test]
fn modules_get_the_default_timeout_when_none_is_asked_for() {
    let seen = Arc::new(Mutex::new(None));
    let record = Arc::clone(&seen);
    let script: Arc<Script> = Arc::new(move |request, _events, _cancel| {
        *lock(&record) = request.timeout_secs;
        Ok(AuthStatus::signed_in())
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    host.sign_in(
        "scripted",
        SignInRequest::new("browser"),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(*lock(&seen), Some(SignInRequest::DEFAULT_TIMEOUT_SECS));
}

#[test]
fn stopping_sign_in_ignores_late_success_and_browser_events() {
    let script: Arc<Script> = Arc::new(|_, events, cancel| {
        events.emit(AuthEvent::Status {
            message: "Waiting".into(),
        });
        assert!(cancel.wait_timeout(SURE));
        events.emit(AuthEvent::open_url(GOOGLE_URL));
        Ok(AuthStatus::signed_in())
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    let opened = with_opener(&host);
    let cancel = CancelToken::new();
    let result = host.sign_in(
        "scripted",
        SignInRequest::new("device"),
        &|_| cancel.cancel(),
        &cancel,
    );
    assert_eq!(result.unwrap_err(), HostError::Agent(AgentError::Cancelled));
    assert!(lock(&opened).is_empty());
    assert!(!host.is_signing_in("scripted"));
}

#[test]
fn a_failed_attempts_key_remains_hidden_in_later_provider_messages() {
    const KEY: &str = "sk-previous-secret-0123456789";
    let script: Arc<Script> = Arc::new(|request, events, _| {
        if request.secret_input.is_some() {
            return Err(ModuleError::denied("invalid key"));
        }
        events.emit(AuthEvent::Status {
            message: format!("Retrying with {KEY}"),
        });
        Err(ModuleError::denied(format!("Failed to sign in with {KEY}")))
    });
    let host = start(
        "scripted",
        Arc::new(Scripted(script)),
        Duration::from_secs(1),
    );
    let events = RecordingAuthEvents::new();
    let sign_in = |request| host.sign_in("scripted", request, &events, &CancelToken::new());
    assert!(sign_in(SignInRequest::new("key").with_secret_input(KEY)).is_err());
    let error = sign_in(SignInRequest::new("retry")).unwrap_err();
    assert!(!error.to_string().contains(KEY));
    assert!(!format!("{:?}", events.events()).contains(KEY));
}
