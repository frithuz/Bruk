//! The `antigravity` agent provider.

use std::{sync::Arc, time::Duration};

use factory_acp::{
    choices::SessionChoices,
    client::{AcpConnection, ClientOptions, SessionOptions, SignInOptions},
    install::{AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec, VersionStore},
    registry::RegistryClient,
    sign_in::antigravity as sign_in,
};
use factory_module_api::{
    AgentProviderId, CancelToken, ModuleContext, ModuleError, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEventSink, AuthMethod, AuthMethodKind, AuthStatus,
        InstallRequest, InstallStatus, PromptCapabilities, SessionStartRequest, SignInRequest,
    },
    services::ProcessEnvMode,
    settings::{Notice, NoticeTone, SettingsSchema},
};

use crate::{
    PROVIDER_ID,
    adapter::{AntigravityAdapter, SignInPrompts, TurnFailures},
    home::GeminiHome,
    launch,
    login::{self, BROWSER_SIGN_IN, Login, LoginProof},
    release,
    session::AntigravitySession,
    settings,
};

/// The CLI stores its credential separately from the choice of method in GEMINI_HOME.
/// Offer local attachment without authenticating or reading another profile's settings.
pub(crate) const USE_CLI: &str = "bruk-use-cli-login";

fn require_shared(ctx: &ModuleContext) -> Result<(), ModuleError> {
    if ctx.host().provider_logins.allows_shared() {
        Ok(())
    } else {
        Err(ModuleError::denied(
            "Antigravity uses a shared CLI account. Open a named Bruk Dev profile to use it.",
        ))
    }
}

fn methods(connection: &AcpConnection) -> Vec<AuthMethod> {
    let mut methods = sign_in::methods(connection.agent_info());
    if methods
        .iter()
        .any(|method| method.id == sign_in::GOOGLE_LOGIN)
    {
        methods.push(AuthMethod::new(USE_CLI, "Use Antigravity CLI login", AuthMethodKind::Other)
            .with_description("Try an existing Google login on this Mac. Sign Out also signs out other apps that share this login."));
    }
    methods
}

/// Size of the 1.5.27 Apple silicon archive, for the download preview.
const ESTIMATED_DOWNLOAD_BYTES: u64 = 87 * 1024 * 1024;

/// How long `status` waits for a server that offers `auth/status` to answer.
const AUTH_STATUS_WAIT: Duration = Duration::from_secs(5);

/// Google Antigravity CLI, served over ACP.
pub struct AntigravityAgent {
    registry: Arc<RegistryClient>,
    installer: BinaryAgentInstaller,
    /// Whether a turn has proved the login since launch or the last sign-in ([`login`]).
    proof: LoginProof,
    /// How long the end of a session's turn waits for the server's error line, when a test says.
    #[cfg(test)]
    error_line_grace: Option<Duration>,
}

impl AntigravityAgent {
    pub fn new() -> Self {
        Self::with_registry(Arc::new(
            RegistryClient::with_url(release::URL)
                .with_manifest_format("Google’s CLI release feed", release::parse),
        ))
    }

    /// An agent reading the registry through `registry` (another URL, in tests).
    pub fn with_registry(registry: Arc<RegistryClient>) -> Self {
        let installer = BinaryAgentInstaller::new(
            BinaryAgentSpec::new(release::ID, "Antigravity CLI")
                .with_estimated_download_bytes(ESTIMATED_DOWNLOAD_BYTES),
            registry.clone(),
        )
        .with_store(VersionStore::in_folder("cli"));
        Self {
            registry,
            installer,
            proof: LoginProof::default(),
            #[cfg(test)]
            error_line_grace: None,
        }
    }

    /// Sessions' turns wait `grace` for the server's error line at their end
    /// ([`AntigravityAdapter::with_error_line_grace`]).
    #[cfg(test)]
    pub(crate) fn with_error_line_grace(mut self, grace: Duration) -> Self {
        self.error_line_grace = Some(grace);
        self
    }

    pub fn registry(&self) -> &Arc<RegistryClient> {
        &self.registry
    }

    pub fn installer(&self) -> &BinaryAgentInstaller {
        &self.installer
    }

    /// Starts the server outside any session, to read or change its login. With `watch`, for a
    /// check that opens a session to read what it offers (BRUK-138), it gets no browser to open and
    /// is stopped should it start a Google sign-in by itself, as a session's server is.
    fn connect(
        &self,
        ctx: &ModuleContext,
        home: &GeminiHome,
        watch: Option<&SignInPrompts>,
        cancel: &CancelToken,
    ) -> Result<Running, AgentError> {
        let launch = self.installer.launch(ctx)?;
        let mut spec = home
            .apply(launch.process_spec())
            .with_current_dir(home.path())
            .with_env_mode(ProcessEnvMode::Minimal);
        if watch.is_some() {
            let (browser, no_browser) = sign_in::NO_BROWSER;
            spec = spec.with_required_env(browser, no_browser);
        }
        let prompts = watch.cloned().unwrap_or_default();
        let adapter = Arc::new(AntigravityAdapter::new(
            TurnFailures::default(),
            prompts.clone(),
        ));
        let connection = AcpConnection::spawn(
            ctx,
            spec,
            ClientOptions::for_host(ctx.host()),
            adapter,
            cancel,
        )?;
        if watch.is_some() {
            prompts.attach(&connection);
        }
        Ok(Running {
            connection,
            _launch: launch,
        })
    }

    /// Whether it is signed in: what the server says, when it answers `auth/status`. CLI
    /// 1.5.27 offers logout only, so a prompt proves its login ([`login`]): with no method
    /// in `settings.json` no session starts, so it is signed out; with one it is signed in once
    /// a turn has worked since launch or the last sign-in, and unknown before.
    fn read_status(
        &self,
        home: &GeminiHome,
        connection: &AcpConnection,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, AgentError> {
        let methods = methods(connection);
        let method = home.auth_type();
        if connection.agent_info().auth_status
            && let Some(status) = connection.auth_status(AUTH_STATUS_WAIT, cancel)?
        {
            return Ok(with_method(sign_in::auth_status(&status, methods), method));
        }
        Ok(match method {
            Some(method) if self.proof.is_proven() => login::proven(method),
            Some(_) => login::unproven(methods),
            None => AuthStatus::signed_out(methods),
        })
    }

    /// Whether it is signed in ([`read_status`](Self::read_status)), and, unless it is signed out,
    /// the models and thinking levels its sessions offer, which depend on the sign-in, read from a
    /// session and kept ([`SessionChoices::read`]). No session starts without a method.
    fn auth_status(&self, ctx: &ModuleContext) -> Result<AuthStatus, AgentError> {
        let cancel = CancelToken::new();
        let home = GeminiHome::prepare(ctx, &cancel)?;
        let prompts = SignInPrompts::default();
        let running = self.connect(ctx, &home, Some(&prompts), &cancel)?;
        let status = self.read_status(&home, &running.connection, &cancel)?;
        if home.auth_type().is_some() && !status.is_signed_out() {
            SessionChoices::read(ctx, &running.connection, &cancel);
        }
        Ok(status)
    }
}

impl Default for AntigravityAgent {
    fn default() -> Self {
        Self::new()
    }
}

/// The server running outside a session. Dropping it stops the server, then gives up its lease
/// on the version.
struct Running {
    connection: Arc<AcpConnection>,
    _launch: AgentLaunch,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.connection.shutdown();
    }
}

/// `status` with the method it was signed in with, when it is signed in and doesn't say.
fn with_method(status: AuthStatus, method: Option<String>) -> AuthStatus {
    match status {
        AuthStatus::SignedIn {
            method_id,
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
        } => AuthStatus::SignedIn {
            method_id: method_id.or(method),
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
        },
        other => other,
    }
}

/// The descriptor's caveats, shown on the settings page.
fn caveats() -> [Notice; 3] {
    [
        Notice::new(
            "unsandboxed-commands",
            NoticeTone::Warning,
            "Commands require sandbox-escape permission",
            "Bruk treats CLI commands as outside the sandbox. In Workspace write the project's Commands outside the sandbox setting decides whether they can run.",
        ),
        Notice::new(
            "read-only",
            NoticeTone::Info,
            "Read-only sessions work in a copy or are checked afterwards",
            "Bruk refuses edits and commands in read-only sessions and protects your checkout with a throwaway copy or checks a dedicated worktree after the turn.",
        ),
        Notice::new(
            "shared-login",
            NoticeTone::Info,
            "Uses the Antigravity CLI login",
            "The CLI can use a credential in the macOS keychain. Signing out can affect other apps using that CLI login.",
        ),
    ]
}

impl AgentProvider for AntigravityAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let capabilities = AgentCapabilities::new()
            .with_session_load(true)
            .with_cancel(true)
            .with_context_window(true)
            .with_mcp_tool_approval(true)
            .with_mcp_stdio(true)
            .with_mcp_http(true)
            .with_mcp_sse(false)
            // Bruk runs the CLI without its command sandbox. The host checks read-only steps
            // and treats a command permission request as a sandbox escape.
            .with_command_sandbox(false)
            .with_enforced_read_only(false)
            .with_sign_out(true)
            // Its login is in the login keychain, shared with every app that runs the server,
            // whether or not Bruk can tell that it's signed in.
            .with_machine_wide_login(true)
            .with_version_pinning(true)
            .with_rollback(true)
            .with_prompt(
                PromptCapabilities::new()
                    .with_images(true)
                    .with_audio(true)
                    .with_embedded_resources(true)
                    .with_additional_directories(true),
            );
        caveats().into_iter().fold(
            AgentDescriptor::new(
                AgentProviderId::from_static(PROVIDER_ID),
                "Antigravity",
                "Ag",
            )
            .with_description("Google Antigravity CLI over the Agent Client Protocol (agy acp).")
            .with_capabilities(capabilities)
            .with_removal_note("Bruk forgets this profile’s Antigravity sign-in method. Apps sharing the CLI login stay signed in."),
            AgentDescriptor::with_caveat,
        )
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let home = GeminiHome::locate(ctx)
            .ok()
            .map(|home| home.path().display().to_string());
        Ok(settings::schema(
            home.as_deref(),
            &SessionChoices::kept(ctx),
        ))
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        if let Err(err) = factory_acp::sign_in::require_live(ctx) {
            return Ok(factory_acp::sign_in::unavailable(err.to_string()));
        }
        let install = self.installer.status(ctx);
        let auth = if let Err(err) = require_shared(ctx) {
            AuthStatus::needs_sign_in(err.to_string(), [])
        } else if install.usable_version().is_some() {
            self.auth_status(ctx)
                .inspect_err(|err| {
                    ctx.log().warn(
                        "sign-in",
                        &format!("agent.status_failed agent=antigravity err={}", err.kind()),
                    )
                })
                .unwrap_or_else(|err| AuthStatus::Unknown {
                    reason: format!("Bruk couldn't ask Antigravity whether it is signed in: {err}"),
                    methods: Vec::new(),
                })
        } else {
            AuthStatus::Unknown {
                reason: "Antigravity isn't installed yet".to_owned(),
                methods: Vec::new(),
            }
        };
        let offered = SessionChoices::kept(ctx);
        Ok(AgentStatus::new(install, auth)
            .with_models(settings::models(&offered))
            .with_efforts(settings::thinking_levels(&offered)))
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

    /// `authenticate`, which prints the Google sign-in URL on stderr for Bruk to open, then
    /// records the method in `settings.json` so sessions start with it. Sessions opened before
    /// it started keep the login they had: one that finds that login gone doesn't forget this one.
    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        require_shared(ctx)?;
        let home = GeminiHome::prepare(ctx, cancel)?;
        let running = self.connect(ctx, &home, None, cancel)?;
        let methods = methods(&running.connection);
        if !methods.iter().any(|method| method.id == request.method_id) {
            return Err(ModuleError::unsupported(format!(
                "signing in to Antigravity with `{}`",
                request.method_id
            )));
        }
        self.proof.renew();
        if request.method_id == USE_CLI {
            // Selecting the CLI's Google login is local. The CLI may not support auth/status,
            // so never report success until the adapter confirms it or a turn succeeds.
            home.lock(cancel)?.remember_sign_in(sign_in::GOOGLE_LOGIN)?;
            return Ok(login::unproven(methods));
        }
        let status = running.connection.sign_in(
            &request.method_id,
            SignInOptions::new(Some(request.timeout())),
            events,
            cancel,
        )?;
        if status.is_signed_in() {
            // A login no turn has used yet: unknown again until one does.
            self.proof.renew();
            // Signed in: note it even if Cancel comes now.
            home.lock(&CancelToken::new())?
                .remember_sign_in(&request.method_id)?;
        }
        Ok(with_method(
            sign_in::auth_status(&status, methods),
            Some(request.method_id),
        ))
    }

    /// ACP `logout`, which removes the login from the keychain (for every app that runs this
    /// server), then forgets the method.
    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        require_shared(ctx)?;
        let cancel = CancelToken::new();
        let home = GeminiHome::prepare(ctx, &cancel)?;
        let running = self.connect(ctx, &home, None, &cancel)?;
        running.connection.logout(&cancel)?;
        ctx.log().info(
            "sign-in",
            "agent.sign_out agent=antigravity outcome=logged_out shared=true",
        );
        self.proof.renew();
        home.lock(&cancel)?.forget_sign_in()?;
        Ok(AuthStatus::signed_out(methods(&running.connection)))
    }

    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        if ctx.host().provider_logins.allows_shared() {
            self.proof.renew();
            GeminiHome::locate(ctx)?
                .lock(&CancelToken::new())?
                .forget_sign_in()?;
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
        require_shared(ctx)?;
        let launch = self.installer.launch(ctx)?;
        callbacks.on_antigravity_launch(&launch.version);
        let home = GeminiHome::prepare(ctx, cancel)?;
        // A login it can't refresh makes it start a Google sign-in by itself: it gets no browser to
        // open, and is stopped once it says so.
        let (browser, no_browser) = sign_in::NO_BROWSER;
        let spec = launch::session_process(home.apply(launch.process_spec()), &request)?
            .with_required_env(browser, no_browser)
            .with_current_dir(&request.working_dir)
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()));
        let failures = TurnFailures::default();
        let prompts = SignInPrompts::default();
        let adapter = AntigravityAdapter::new(failures.clone(), prompts.clone());
        #[cfg(test)]
        let adapter = match self.error_line_grace {
            Some(grace) => adapter.with_error_line_grace(grace),
            None => adapter,
        };
        let adapter = Arc::new(adapter);
        let login = Login::new(ctx, &home, &self.proof);
        let connection = AcpConnection::spawn(
            ctx,
            spec,
            ClientOptions::for_host(ctx.host()),
            adapter,
            cancel,
        )?;
        prompts.attach(&connection);
        let session = connection
            .open_session(&request, callbacks, SessionOptions::new(), cancel)
            .map_err(|err| {
                if prompts.seen() {
                    login.lost(BROWSER_SIGN_IN)
                } else {
                    login.opening_failed(err)
                }
            })?;
        Ok(Arc::new(AntigravitySession::new(
            session, failures, prompts, login, launch,
        )))
    }
}
