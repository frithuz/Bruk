//! The `claude` agent provider.

use std::{sync::Arc, time::Duration};

use factory_acp::{
    choices::SessionChoices,
    client::{AcpAuthState, AcpAuthStatus, AcpConnection, ClientOptions, SessionOptions},
    install::{AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec},
    registry::RegistryClient,
    sandbox::claude::{self as sandbox, ClaudeSandbox},
    sign_in::claude as sign_in,
};
use factory_module_api::{
    AgentProviderId, CancelToken, ModuleContext, ModuleError, ProgressSink,
    agent::{
        AccountMethod, AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider,
        AgentSession, AgentSessionCallbacks, AgentStatus, AuthEvent, AuthEventSink, AuthMethod,
        AuthStatus, InstallRequest, InstallStatus, LoginOwnership, PromptCapabilities, SandboxMode,
        SessionStartRequest, SignInRequest,
    },
    services::{ProcessEnvMode, ProcessSpec},
    settings::{Notice, NoticeTone, SettingsSchema},
};

use crate::{
    PROVIDER_ID, REGISTRY_ID,
    adapter::ClaudeAdapter,
    costs::CostLedger,
    credentials::{self, Credentials},
    home::{ClaudeHome, Scratch},
    login,
    session::ClaudeSession,
    settings,
};

const LOGIN_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_AUTH_TOKEN",
    "CLAUDE_CODE_BASE_URL",
    "AWS_BEARER_TOKEN_BEDROCK",
];

const BEDROCK_ENV: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_ROLE_ARN",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_ENDPOINT_URL",
    "AWS_ENDPOINT_URL_BEDROCK",
    "AWS_ENDPOINT_URL_BEDROCK_RUNTIME",
];

const VERTEX_ENV: &[&str] = &[
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "CLOUDSDK_CONFIG",
    "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "CLOUDSDK_CORE_ACCOUNT",
];

fn missing_key() -> AgentError {
    AgentError::AuthRequired {
        message: "The selected Claude API key is missing. Sign in again in Settings › Providers."
            .into(),
    }
}

// A project or local setting can override even a correctly scoped home.
// Do not echo a parser error, which can contain the credential itself.
fn check_repository(request: &SessionStartRequest, method: Option<&str>) -> Result<(), AgentError> {
    use std::{fs, io::Read};
    if !request.include_repo_instructions {
        return Ok(());
    }
    let cloud_env = match method {
        Some(sign_in::BEDROCK_LOGIN) => BEDROCK_ENV,
        Some(sign_in::VERTEX_LOGIN) => VERTEX_ENV,
        _ => &[],
    };
    let root = request
        .working_dir
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(&request.working_dir);
    for dir in request.working_dir.ancestors() {
        for file in ["settings.json", "settings.local.json"] {
            let path = dir.join(".claude").join(file);
            let invalid = || AgentError::AuthRequired {
                message: format!(
                    "Bruk could not check .claude/{file}. Check that it is readable JSON under 1 MiB."
                ),
            };
            let meta = match fs::metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(invalid()),
            };
            const LIMIT: u64 = 1024 * 1024;
            if !meta.is_file() || meta.len() > LIMIT {
                return Err(invalid());
            }
            let input = fs::File::open(&path)
                .map_err(|_| invalid())?
                .take(LIMIT + 1);
            let settings: serde_json::Value =
                serde_json::from_reader(input).map_err(|_| invalid())?;
            if LOGIN_ENV
                .iter()
                .chain(cloud_env)
                .any(|key| settings["env"].get(*key).is_some())
                || [
                    "apiKeyHelper",
                    "awsAuthRefresh",
                    "awsCredentialExport",
                    "gcpAuthRefresh",
                    "forceLoginMethod",
                    "forceLoginOrgUUID",
                    "oauth",
                    "apiProvider",
                ]
                .iter()
                .any(|key| settings.get(*key).is_some())
            {
                return Err(AgentError::AuthRequired {
                    message: format!(
                        "Remove the login override from .claude/{file} before using the selected Claude account."
                    ),
                });
            }
        }
        if dir == root {
            break;
        }
    }
    Ok(())
}

/// The registry doesn't give sizes; the spike's archive for Apple silicon was 202 MB.
const ESTIMATED_DOWNLOAD_BYTES: u64 = 202 * 1024 * 1024;

/// How long `status` waits for the adapter to say whether it is signed in.
const AUTH_STATUS_WAIT: Duration = Duration::from_secs(5);

/// How long signing in with a key or cloud provider waits for Claude to say whether it uses it:
/// the adapter asks `claude auth status`, which it gives up on after 5 seconds.
const SIGN_IN_CHECK_WAIT: Duration = Duration::from_secs(15);

/// The OS Claude's command sandbox works on (Seatbelt). Elsewhere, workspace-write sessions run in
/// `default` and every command counts as leaving the sandbox.
const SANDBOX_OS: &str = "macos";

/// Claude, from the ACP Registry's `claude-acp`.
pub struct ClaudeAgent {
    registry: Arc<RegistryClient>,
    installer: BinaryAgentInstaller,
    costs: Arc<CostLedger>,
}

impl ClaudeAgent {
    pub fn new() -> Self {
        Self::with_registry(Arc::new(RegistryClient::new()))
    }

    /// An agent reading the registry through `registry` (another URL, in tests).
    pub fn with_registry(registry: Arc<RegistryClient>) -> Self {
        let installer = BinaryAgentInstaller::new(
            BinaryAgentSpec::new(REGISTRY_ID, "Claude")
                .with_estimated_download_bytes(ESTIMATED_DOWNLOAD_BYTES),
            registry.clone(),
        );
        Self {
            registry,
            installer,
            costs: Arc::new(CostLedger::new()),
        }
    }

    pub fn registry(&self) -> &Arc<RegistryClient> {
        &self.registry
    }

    pub fn installer(&self) -> &BinaryAgentInstaller {
        &self.installer
    }

    /// How the step's sandbox mode is carried out on this machine.
    fn sandbox(ctx: &ModuleContext) -> ClaudeSandbox {
        ClaudeSandbox::new(ctx.host().os == SANDBOX_OS)
    }

    /// Claude lists no sign-in methods without terminal auth, reports a failing MCP server as a
    /// notice only to clients that take them, and offers its `fast` and `ultracode` switches as
    /// booleans only to clients that take those (`on`/`off` selects otherwise). Opening a
    /// session gets the usual minute, whatever the MCP start timeout on the settings page
    /// (`MCP_TIMEOUT`): `claude-agent-acp` answers `session/new` once Claude Code is up and
    /// connects the servers in the background, reporting those that failed or need signing in on
    /// the first turn that starts after it knows.
    pub(crate) fn client_options(ctx: &ModuleContext) -> ClientOptions {
        ClientOptions::for_host(ctx.host())
            .with_terminal_auth(true)
            .with_session_notices(true)
            .with_boolean_config_options(true)
    }

    /// Starts the adapter outside any session, with `credentials`, to read or change its login.
    fn connect(
        &self,
        ctx: &ModuleContext,
        credentials: &Credentials,
        cancel: &CancelToken,
    ) -> Result<Running, AgentError> {
        let launch = self.installer.launch(ctx)?;
        let home = ClaudeHome::prepare(ctx)?;
        let scratch = Scratch::create(ctx)?;
        let spec = credentials
            .apply(home.apply(
                launch.process_spec(),
                scratch.path(),
                settings::mcp_timeout_ms(ctx),
            ))
            .with_current_dir(home.config_dir())
            .with_env_mode(ProcessEnvMode::Minimal);
        // Not a session: no mode to set, nothing to price.
        let adapter = Arc::new(ClaudeAdapter::new(Self::sandbox(ctx), true));
        let connection =
            AcpConnection::spawn(ctx, spec, Self::client_options(ctx), adapter, cancel)?;
        Ok(Running {
            connection,
            _scratch: scratch,
            _launch: launch,
        })
    }

    /// The status, read from Claude started as sessions are: with the key or cloud settings of
    /// the sign-in Bruk made, so it says whether Claude uses them. A sign-in that can't work (a
    /// cloud one missing a setting, or one Claude reports another login than) needs signing in
    /// again, rather than being unknown, so runs and chats wait for it (BRUK-117); Bruk keeps the
    /// method, which is still the one chosen. Once it is signed in, the models and effort levels its
    /// sessions offer are read from a session and kept ([`SessionChoices::read`]).
    fn auth_status(&self, ctx: &ModuleContext) -> Result<AuthStatus, AgentError> {
        let cancel = CancelToken::new();
        if let Err(err) = self.confirm_pending(ctx, &cancel) {
            ctx.log().warn(
                "sign-in",
                &format!("claude.sign_in_method.confirm_failed err={}", err.kind()),
            );
        }
        let method = login::method(ctx);
        let (credentials, problem) = match Credentials::current(ctx, method.as_deref()) {
            Ok(Some(credentials)) => (credentials, None),
            // A subscription may still be present. Never fall back to it when
            // the selected account was using a key.
            Ok(None) => (
                Credentials::ClaudeLogin,
                Some(ModuleError::from(missing_key())),
            ),
            Err(err) => (Credentials::ClaudeLogin, Some(err)),
        };
        let running = self.connect(ctx, &credentials, &cancel)?;
        let methods = methods(ctx, &running.connection);
        match problem {
            Some(ModuleError::Agent {
                error: AgentError::AuthRequired { message },
            }) => return Ok(AuthStatus::needs_sign_in(message, methods)),
            // The Keychain couldn't be read, say: that says nothing of the login.
            Some(err) => {
                ctx.log().warn(
                    "sign-in",
                    "agent.status_failed agent=claude err=credential_lookup",
                );
                return Ok(AuthStatus::Unknown {
                    reason: err.to_string(),
                    methods,
                });
            }
            None => {}
        }
        let reported = running.connection.auth_status(AUTH_STATUS_WAIT, &cancel)?;
        login::check_identity(ctx, method.as_deref(), reported.as_ref())?;
        let status = match (reported, method.as_deref()) {
            (None, _) => AuthStatus::Unknown {
                reason: "Claude didn't say whether it is signed in".to_owned(),
                methods,
            },
            (Some(reported), Some(own)) if credentials::is_own(own) => {
                own_status(own, &credentials, &reported, methods)
            }
            // Status can race a later sign-in. Only an explicit sign-out
            // or removal is allowed to erase the selected method.
            (Some(reported), _) => sign_in::auth_status(&reported, methods),
        };
        let status = login::with_method(status, method);
        if status.is_signed_in() {
            SessionChoices::read(ctx, &running.connection, &cancel);
        }
        Ok(status)
    }

    /// Commits a browser sign-in whose command succeeded before Claude reported the login, once
    /// Claude reports it for the same identity. Until then a key or cloud sign-in it replaces
    /// stays in use.
    fn confirm_pending(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Result<(), AgentError> {
        let Some(pending) = login::pending(ctx) else {
            return Ok(());
        };
        let running = self.connect(ctx, &Credentials::ClaudeLogin, cancel)?;
        let reported = running.connection.auth_status(AUTH_STATUS_WAIT, cancel)?;
        if !reported.as_ref().is_some_and(AcpAuthStatus::is_signed_in) {
            return Ok(());
        }
        login::check_identity(ctx, Some(&pending), reported.as_ref())?;
        let _login = login::lock(ctx)?;
        // A sign-out or another sign-in may have replaced it meanwhile.
        if login::pending(ctx).as_deref() == Some(pending.as_str()) {
            drop_api_key(ctx);
            login::remember(ctx, &pending)?;
            ctx.log().info("sign-in", "claude.sign_in_method.confirmed");
        }
        Ok(())
    }

    /// Signs in with one of Bruk's own methods: checks that Claude, started with the key or cloud
    /// settings, uses them, then keeps the key in the Keychain and notes the method.
    fn sign_in_with_own(
        &self,
        ctx: &ModuleContext,
        request: &SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        let credentials = Credentials::for_sign_in(ctx, request)?;
        events.emit(AuthEvent::Status {
            message: "Checking that Claude takes it\u{2026}".to_owned(),
        });
        let running = self.connect(ctx, &credentials, cancel)?;
        let reported = running.connection.auth_status(SIGN_IN_CHECK_WAIT, cancel)?;
        let label = method_label(&request.method_id);
        match reported {
            Some(reported) if sign_in::reports_login(&request.method_id, &reported) => {}
            reported => {
                return Err(ModuleError::other(format!(
                    "Claude didn't take the {label}: it reports {}.",
                    describe(reported.as_ref())
                )));
            }
        }
        let _login = login::lock(ctx)?;
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        match &credentials {
            Credentials::ApiKey(key) => credentials::keep_api_key(ctx, key)?,
            _ => drop_api_key(ctx),
        }
        login::remember(ctx, &request.method_id)?;
        Ok(own_signed_in(&request.method_id, &credentials))
    }

    /// The adapter's process for a session.
    fn session_spec(
        ctx: &ModuleContext,
        launch: &AgentLaunch,
        home: &ClaudeHome,
        scratch: &Scratch,
        request: &SessionStartRequest,
        credentials: &Credentials,
    ) -> ProcessSpec {
        credentials
            .apply(home.apply(
                launch.process_spec(),
                &scratch.adapter_path(),
                settings::mcp_timeout_ms(ctx),
            ))
            .with_current_dir(&request.working_dir)
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
    }
}

/// Cloud methods rely on a personal AWS or Google login. The other methods
/// use this profile's private Claude configuration or its Bruk-managed key.
fn methods(
    ctx: &ModuleContext,
    conn: &AcpConnection,
) -> Vec<factory_module_api::agent::AuthMethod> {
    let mut methods = sign_in::methods(conn.agent_info());
    if !ctx.host().provider_logins.allows_shared() {
        methods.retain(|m| !credentials::shared(&m.id) && m.id != sign_in::CONSOLE_LOGIN);
        if let Some(key) = methods.iter_mut().find(|m| m.id == sign_in::API_KEY_LOGIN) {
            key.description = Some(
                "A key from the Anthropic Console, billed per use. This session keeps it in memory until you quit and starts Claude with it as ANTHROPIC_API_KEY.".into(),
            );
        }
    }
    methods
}

/// What people call one of Bruk's own methods, after "the".
fn method_label(method_id: &str) -> &'static str {
    match method_id {
        sign_in::API_KEY_LOGIN => "Anthropic API key",
        sign_in::BEDROCK_LOGIN => "Amazon Bedrock sign-in",
        sign_in::VERTEX_LOGIN => "Google Vertex AI sign-in",
        _ => "sign-in",
    }
}

/// Deletes a kept API key that another sign-in has replaced. The method noted decides what Claude
/// starts with, so a key that couldn't be deleted is no longer used, only left behind.
fn drop_api_key(ctx: &ModuleContext) {
    if let Err(err) = credentials::forget_api_key(ctx) {
        ctx.log().warn(
            "sign-in",
            &format!("couldn't delete the API key another sign-in replaced: {err}"),
        );
    }
}

/// What Claude said about its login, for messages.
fn describe(reported: Option<&AcpAuthStatus>) -> String {
    match reported {
        None => "nothing about its login".to_owned(),
        Some(status) if status.state == AcpAuthState::Unknown => {
            "nothing about its login".to_owned()
        }
        Some(status) if !status.is_signed_in() => "that it isn't signed in".to_owned(),
        Some(status) => match status.account_label() {
            Some(label) => format!("\u{201c}{label}\u{201d} instead"),
            None => "another login".to_owned(),
        },
    }
}

/// [`AuthStatus::SignedIn`] for one of Bruk's own sign-ins.
fn own_signed_in(method_id: &str, credentials: &Credentials) -> AuthStatus {
    AuthStatus::SignedIn {
        method_id: Some(method_id.to_owned()),
        account_label: credentials.account_label(),
        plan: None,
        shared_machine_wide: credentials::shared(method_id),
        linked_login: false,
    }
}

/// The status for one of Bruk's own sign-ins: signed in when Claude reports using it. When Claude
/// reports that it isn't signed in, or another login than the one chosen, the sign-in doesn't work,
/// so it needs signing in again; when Claude says nothing of its login, it is unknown. Either way
/// it says what Claude reports, so it can be signed in again or out. The reason a sign-in that
/// doesn't work gives is shown as why Claude isn't signed in, on its page and in the banners of
/// the runs and chats waiting for it, beside what to do, so it says only what's wrong.
fn own_status(
    method_id: &str,
    credentials: &Credentials,
    reported: &AcpAuthStatus,
    methods: Vec<AuthMethod>,
) -> AuthStatus {
    if sign_in::reports_login(method_id, reported) {
        return own_signed_in(method_id, credentials);
    }
    let reason = format!(
        "Bruk signed Claude in with the {}, but Claude reports {}.",
        method_label(method_id),
        describe(Some(reported))
    );
    if reported.state == AcpAuthState::Unknown {
        AuthStatus::Unknown {
            reason: format!("{reason} Sign in again."),
            methods,
        }
    } else {
        AuthStatus::needs_sign_in(reason, methods)
    }
}

impl Default for ClaudeAgent {
    fn default() -> Self {
        Self::new()
    }
}

/// The adapter running outside a session. Dropping it stops the adapter, then removes its
/// temporary folder and gives up its lease on the version.
struct Running {
    connection: Arc<AcpConnection>,
    _scratch: Scratch,
    _launch: AgentLaunch,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.connection.shutdown();
    }
}

/// The descriptor's caveats, shown on the settings page.
fn caveats() -> [Notice; 6] {
    [
        Notice::new(
            "private-login",
            NoticeTone::Info,
            "Signs in apart from Claude Code",
            "Bruk keeps Claude's login, settings and transcripts in a folder of its own, so your Claude Code login doesn't carry over: sign in here once. Signing out here doesn't sign Claude Code out, and Claude doesn't load your ~/.claude settings, CLAUDE.md, plugins, hooks or MCP servers.",
        ),
        Notice::new(
            "sandbox-folders",
            NoticeTone::Info,
            "The command sandbox leaves three empty folders",
            "The first command Claude runs in its sandbox creates ~/.config/anthropic, /tmp/claude-host-<uid> and /tmp/cc-daemon-<uid>. They stay empty.",
        ),
        Notice::new(
            "local-ports",
            NoticeTone::Info,
            "Local ports and a temporary folder in Workspace write",
            "In workspace-write sessions, commands in Claude's sandbox can listen on and connect to ports on this Mac, other programs' included, so a test suite can start a local server. Commands can write files and use Unix sockets in the session's own temporary folder ($TMPDIR). Bruk removes it when the session ends. Other hosts are still decided by the project's Network & sandbox escapes settings.",
        ),
        Notice::new(
            "ad-hoc-signed",
            NoticeTone::Info,
            "The adapter is only ad-hoc signed",
            "claude-agent-acp has no Developer ID signature, so Bruk checks every download against the ACP Registry's SHA-256 before installing it. The claude program beside it is signed by Anthropic.",
        ),
        Notice::new(
            "sign-in-environment",
            NoticeTone::Info,
            "Claude gets an API key or cloud sign-in in its environment",
            "Signed in with an API key, Amazon Bedrock or Google Vertex AI, Claude starts with them in its environment (ANTHROPIC_API_KEY, AWS_PROFILE and the like), so commands it runs may be able to read them, as they can a project's secrets. The status checks that Claude picks them up; whether Anthropic, AWS or Google accepts them shows at Claude's first request. Remove conflicting project keys and login settings before starting work.",
        ),
        Notice::new(
            "sign-ins-not-offered",
            NoticeTone::Info,
            "Some Claude Code sign-ins aren't offered",
            "Bruk doesn't run an apiKeyHelper command, or awsAuthRefresh and gcpAuthRefresh, and doesn't offer Microsoft Foundry or a custom gateway. Sign in with the key a helper prints instead, and refresh AWS and Google logins with their own CLIs.",
        ),
    ]
}

impl AgentProvider for ClaudeAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let capabilities = AgentCapabilities::new()
            .with_session_load(true)
            .with_cancel(true)
            .with_steering(true)
            .with_cost_reporting(true)
            .with_context_window(true)
            .with_mcp_tool_approval(true)
            .with_mcp_stdio(true)
            .with_mcp_http(true)
            .with_mcp_sse(true)
            .with_command_sandbox(true)
            // Read-only sessions have no file-writing tools, and the command sandbox keeps their
            // folders read-only.
            .with_enforced_read_only(true)
            .with_sign_out(true)
            .with_version_pinning(true)
            .with_rollback(true)
            .with_prompt(
                PromptCapabilities::new()
                    .with_images(true)
                    .with_embedded_resources(true)
                    .with_additional_directories(true),
            );
        caveats().into_iter().fold(
            AgentDescriptor::new(AgentProviderId::from_static(PROVIDER_ID), "Claude", "Cl")
                .with_description(
                    "Anthropic's Claude, through the ACP Registry's claude-agent-acp. It brings its own claude, so Claude Code needn't be installed.",
                )
                .with_capabilities(capabilities)
                .with_login_environment(LOGIN_ENV.iter().copied().map(str::to_owned))
                .with_account_method(AccountMethod::new(sign_in::SUBSCRIPTION_LOGIN, LoginOwnership::Managed, true))
                .with_account_method(AccountMethod::new(sign_in::API_KEY_LOGIN, LoginOwnership::Managed, true))
                // Claude stores a keyless Console login outside CLAUDE_CONFIG_DIR.
                .with_account_method(AccountMethod::new(sign_in::CONSOLE_LOGIN, LoginOwnership::Shared, false))
                .with_account_method(AccountMethod::new(sign_in::BEDROCK_LOGIN, LoginOwnership::Shared, false).with_login_environment(BEDROCK_ENV.iter().copied()))
                .with_account_method(AccountMethod::new(sign_in::VERTEX_LOGIN, LoginOwnership::Shared, false).with_login_environment(VERTEX_ENV.iter().copied()))
                .with_removal_note(credentials::REMOVAL_NOTE),
            AgentDescriptor::with_caveat,
        )
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let config_dir = ClaudeHome::locate(ctx)
            .ok()
            .map(|home| home.config_dir().display().to_string());
        Ok(settings::schema(
            config_dir.as_deref(),
            &SessionChoices::kept(ctx),
        ))
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        if let Err(err) = factory_acp::sign_in::require_live(ctx) {
            return Ok(factory_acp::sign_in::unavailable(err.to_string()));
        }
        let install = self.installer.status(ctx);
        let auth = if install.usable_version().is_some() {
            self.auth_status(ctx)
                .inspect_err(|err| {
                    ctx.log().warn(
                        "sign-in",
                        &format!("agent.status_failed agent=claude err={}", err.kind()),
                    )
                })
                .unwrap_or_else(|err| match err {
                    AgentError::AuthRequired { message } => AuthStatus::needs_sign_in(message, []),
                    _ => AuthStatus::Unknown {
                        reason: format!("Bruk couldn't ask Claude whether it is signed in: {err}"),
                        methods: Vec::new(),
                    },
                })
        } else {
            AuthStatus::Unknown {
                reason: "Claude isn't installed yet".to_owned(),
                methods: Vec::new(),
            }
        };
        // Claude says a cloud sign-in is signed in without asking AWS or Google, so a sign-out a
        // session found stands until the step or chat tries again (BRUK-157).
        let unverified = match &auth {
            AuthStatus::SignedIn {
                method_id: Some(method),
                ..
            } => sign_in::unverified_sign_in(method),
            _ => None,
        };
        let offered = SessionChoices::kept(ctx);
        let status = AgentStatus::new(install, auth)
            .with_models(settings::models(&offered))
            .with_efforts(settings::efforts(&offered));
        Ok(match unverified {
            Some(fix) => status.with_sign_in_unverified(fix),
            None => status,
        })
    }

    fn install_or_update(
        &self,
        ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        self.installer
            .install_or_update(ctx, request, progress, cancel)
    }

    fn pin_version(
        &self,
        ctx: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        self.installer.pin_version(ctx, version)
    }

    fn rollback_version(&self, ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        self.installer.rollback_version(ctx)
    }

    /// Claude's own methods run their terminal command (`--cli auth login --claudeai` or
    /// `--console`), which opens the browser itself, so its URL is only shown. Bruk's own (an API
    /// key, Amazon Bedrock, Google Vertex AI) start Claude with the key or cloud settings and check
    /// that it uses them. Each drops the sign-in made before it, a kept key included.
    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        if credentials::is_own(&request.method_id) {
            return self.sign_in_with_own(ctx, &request, events, cancel);
        }
        let running = self.connect(ctx, &Credentials::ClaudeLogin, cancel)?;
        let methods = methods(ctx, &running.connection);
        if !methods.iter().any(|method| method.id == request.method_id) {
            return Err(ModuleError::unsupported(format!(
                "signing in to Claude with `{}`",
                request.method_id
            )));
        }
        let status = running.connection.sign_in(
            &request.method_id,
            sign_in::sign_in_options(Some(request.timeout())),
            events,
            cancel,
        )?;
        login::check_identity(ctx, Some(&request.method_id), Some(&status))?;
        let status = sign_in::auth_status(&status, methods);
        let _login = login::lock(ctx)?;
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let noted = if status.is_signed_in() {
            drop_api_key(ctx);
            login::remember(ctx, &request.method_id)
        } else {
            // The login command succeeded, but Claude doesn't report the login yet. A later
            // check confirms it, also after a restart.
            login::remember_pending(ctx, &request.method_id)
        };
        if let Err(err) = noted {
            ctx.log().warn(
                "sign-in",
                &format!("couldn't note the sign-in method: {err}"),
            );
        }
        Ok(login::with_method(status, Some(request.method_id)))
    }

    /// Forgets Bruk's own sign-in, deleting the API key from the Keychain, then sends ACP
    /// `logout`, which deletes Bruk's keychain item and account details. The user's own Claude
    /// Code login, and their AWS and Google logins, aren't touched.
    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        let _login = login::lock(ctx)?;
        credentials::forget_api_key(ctx)?;
        ctx.log()
            .info("sign-in", "agent.sign_out agent=claude outcome=key_deleted");
        login::forget(ctx, "sign_out");
        let cancel = CancelToken::new();
        let running = self.connect(ctx, &Credentials::ClaudeLogin, &cancel)?;
        running.connection.logout(&cancel)?;
        ctx.log()
            .info("sign-in", "agent.sign_out agent=claude outcome=logged_out");
        Ok(AuthStatus::signed_out(methods(ctx, &running.connection)))
    }

    /// Deletes the API key from the Keychain, when Bruk keeps one, so Claude added again isn't
    /// signed in with it; the next check forgets that it signed in with a key. Claude's own login,
    /// in its config folder, stays, as what's installed does, and Claude Code's isn't touched:
    /// nothing starts the adapter or sends `logout`.
    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        let _login = login::lock(ctx)?;
        credentials::forget_api_key(ctx)?;
        if login::method(ctx).as_deref() == Some(sign_in::API_KEY_LOGIN) {
            login::forget(ctx, "removed_key");
        }
        Ok(())
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        factory_acp::sign_in::require_live(ctx)?;
        // The repository's deny rules would beat Bruk's allow for its own tools, so a session whose
        // repository has them goes without them, and a new one says so (BRUK-156).
        let mut request = request;
        if let Some(warning) = sandbox::leave_out_denied_bruk_tools(&mut request) {
            if request.workflow_conversation {
                return Err(AgentError::other(
                    "The repository's Claude settings deny Bruk's MCP tools. This workflow requires ask_questions.",
                ));
            }
            if request.resume_session_id.is_none() {
                callbacks.on_event(AgentEvent::warning(warning));
            }
        }
        let method = login::method(ctx);
        check_repository(&request, method.as_deref())?;
        // A cloud sign-in missing a setting fails as needing sign-in, so its run waits for it.
        let credentials = Credentials::current(ctx, method.as_deref())?.ok_or_else(missing_key)?;
        let launch = self.installer.launch(ctx)?;
        let home = ClaudeHome::prepare(ctx)?;
        let mut scratch = Scratch::create(ctx)?;
        let mut sandbox = Self::sandbox(ctx);
        if sandbox.command_sandbox() && request.sandbox_mode == SandboxMode::WorkspaceWrite {
            sandbox = sandbox.with_temp_dir(scratch.prepare_for_commands()?);
        }
        let spec = Self::session_spec(ctx, &launch, &home, &scratch, &request, &credentials);
        let native = crate::native::for_launch(
            &launch,
            home.config_dir(),
            ctx.host(),
            method.as_deref(),
            &request,
            callbacks.as_ref(),
            cancel,
        );
        let spec = match &native {
            Some(env) => env.protect(spec),
            None => spec,
        };
        let estimate = login::cost_is_estimate(method.as_deref());
        let adapter = Arc::new(ClaudeAdapter::new(sandbox, estimate).with_native(native));
        let connection =
            AcpConnection::spawn(ctx, spec, Self::client_options(ctx), adapter, cancel)?;

        if login::checks_identity(ctx, method.as_deref()) {
            let status = connection.auth_status(AUTH_STATUS_WAIT, cancel)?;
            login::check_identity(ctx, method.as_deref(), status.as_ref())?;
        }
        let mut options = SessionOptions::new();
        if let Some(session_id) = &request.resume_session_id
            && let Some(total) = self.costs.total(ctx, session_id)
        {
            options = options.with_cost_baseline_micros(total);
        }
        let session = connection.open_session(&request, callbacks, options, cancel)?;
        Ok(Arc::new(ClaudeSession::new(
            session,
            scratch,
            launch,
            ctx.clone(),
            self.costs.clone(),
        )))
    }
}
