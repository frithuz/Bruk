//! The `claude` agent provider.

use std::{sync::Arc, time::Duration};

use factory_acp::{
    client::{AcpConnection, ClientOptions, SessionOptions},
    install::{AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec},
    registry::RegistryClient,
    sandbox::claude::ClaudeSandbox,
    sign_in::claude as sign_in,
};
use factory_module_api::{
    AgentProviderId, CancelToken, ModuleContext, ModuleError, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEventSink, AuthStatus, InstallRequest,
        InstallStatus, PromptCapabilities, SessionStartRequest, SignInRequest,
    },
    services::{ProcessEnvMode, ProcessSpec},
    settings::{Notice, NoticeTone, SettingsSchema},
};

use crate::{
    PROVIDER_ID, REGISTRY_ID,
    adapter::ClaudeAdapter,
    costs::CostLedger,
    home::{ClaudeHome, Scratch},
    login,
    session::ClaudeSession,
    settings,
};

/// The registry doesn't give sizes; the spike's archive for Apple silicon was 202 MB.
const ESTIMATED_DOWNLOAD_BYTES: u64 = 202 * 1024 * 1024;

/// How long `status` waits for the adapter to say whether it is signed in.
const AUTH_STATUS_WAIT: Duration = Duration::from_secs(5);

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

    fn client_options(ctx: &ModuleContext) -> ClientOptions {
        // Claude lists no sign-in methods without terminal auth, and reports a failing MCP server
        // as a notice only to clients that take them.
        ClientOptions::for_host(ctx.host())
            .with_terminal_auth(true)
            .with_session_notices(true)
    }

    /// Starts the adapter outside any session, to read or change its login.
    fn connect(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Result<Running, AgentError> {
        let launch = self.installer.launch(ctx)?;
        let home = ClaudeHome::prepare(ctx)?;
        let scratch = Scratch::create(ctx)?;
        let spec = home
            .apply(
                launch.process_spec(),
                scratch.path(),
                settings::mcp_timeout_ms(ctx),
            )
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

    fn auth_status(&self, ctx: &ModuleContext) -> Result<AuthStatus, AgentError> {
        let cancel = CancelToken::new();
        let running = self.connect(ctx, &cancel)?;
        let methods = sign_in::methods(running.connection.agent_info());
        let status = match running.connection.auth_status(AUTH_STATUS_WAIT, &cancel)? {
            Some(status) => sign_in::auth_status(&status, methods),
            None => AuthStatus::Unknown {
                reason: "Claude didn't say whether it is signed in".to_owned(),
                methods,
            },
        };
        if matches!(status, AuthStatus::SignedOut { .. }) {
            login::forget(ctx);
        }
        Ok(login::with_method(status, login::method(ctx)))
    }

    /// The adapter's process for a session.
    fn session_spec(
        ctx: &ModuleContext,
        launch: &AgentLaunch,
        home: &ClaudeHome,
        scratch: &Scratch,
        request: &SessionStartRequest,
    ) -> ProcessSpec {
        home.apply(
            launch.process_spec(),
            scratch.path(),
            settings::mcp_timeout_ms(ctx),
        )
        .with_current_dir(&request.working_dir)
        .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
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
fn caveats() -> [Notice; 3] {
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
            "ad-hoc-signed",
            NoticeTone::Info,
            "The adapter is only ad-hoc signed",
            "claude-agent-acp has no Developer ID signature, so Bruk checks every download against the ACP Registry's SHA-256 before installing it. The claude program beside it is signed by Anthropic.",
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
                .with_capabilities(capabilities),
            AgentDescriptor::with_caveat,
        )
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let config_dir = ClaudeHome::locate(ctx)
            .ok()
            .map(|home| home.config_dir().display().to_string());
        Ok(settings::schema(config_dir.as_deref()))
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let install = self.installer.status(ctx);
        let auth = if install.usable_version().is_some() {
            self.auth_status(ctx)
                .unwrap_or_else(|err| AuthStatus::Unknown {
                    reason: format!("Bruk couldn't ask Claude whether it is signed in: {err}"),
                    methods: Vec::new(),
                })
        } else {
            AuthStatus::Unknown {
                reason: "Claude isn't installed yet".to_owned(),
                methods: Vec::new(),
            }
        };
        Ok(AgentStatus::new(install, auth).with_models(settings::models()))
    }

    fn install_or_update(
        &self,
        ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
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

    /// Runs the method's terminal command (`--cli auth login --claudeai` or `--console`), which
    /// opens the browser itself, so its URL is only shown.
    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        let running = self.connect(ctx, cancel)?;
        let methods = sign_in::methods(running.connection.agent_info());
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
        let status = sign_in::auth_status(&status, methods);
        if status.is_signed_in() {
            login::remember(ctx, &request.method_id);
        }
        Ok(login::with_method(status, Some(request.method_id)))
    }

    /// ACP `logout`, which deletes Bruk's keychain item and account details. The user's own
    /// Claude Code login isn't touched.
    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        let cancel = CancelToken::new();
        let running = self.connect(ctx, &cancel)?;
        running.connection.logout(&cancel)?;
        login::forget(ctx);
        Ok(AuthStatus::signed_out(sign_in::methods(
            running.connection.agent_info(),
        )))
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let launch = self.installer.launch(ctx)?;
        let home = ClaudeHome::prepare(ctx)?;
        let scratch = Scratch::create(ctx)?;
        let spec = Self::session_spec(ctx, &launch, &home, &scratch, &request);
        let estimate = login::cost_is_estimate(login::method(ctx).as_deref());
        let adapter = Arc::new(ClaudeAdapter::new(Self::sandbox(ctx), estimate));
        let connection =
            AcpConnection::spawn(ctx, spec, Self::client_options(ctx), adapter, cancel)?;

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
