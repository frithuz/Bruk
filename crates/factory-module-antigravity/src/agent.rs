//! The `antigravity` agent provider.

use std::{path::PathBuf, sync::Arc, time::Duration};

use factory_acp::{
    choices::SessionChoices,
    client::{AcpConnection, ClientOptions, SessionOptions, SignInOptions},
    install::{AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec},
    registry::RegistryClient,
    sign_in::antigravity as sign_in,
};
use factory_module_api::{
    AgentProviderId, CancelToken, ModuleContext, ModuleError, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEventSink, AuthStatus, InstallRequest,
        InstallStatus, PromptCapabilities, SandboxMode, SessionStartRequest, SignInRequest,
        WorkspaceSideEffects,
    },
    services::ProcessEnvMode,
    settings::{Notice, NoticeTone, SettingsSchema},
};

use crate::{
    PROVIDER_ID, REGISTRY_ID,
    adapter::{AntigravityAdapter, SignInPrompts, TurnFailures},
    home::{CopyTrust, GeminiHome},
    login::{self, BROWSER_SIGN_IN, Login, LoginProof},
    session::AntigravitySession,
    settings,
};

/// The registry doesn't give sizes; version 1.5.2's archive for Apple silicon was 96 MiB (it
/// unpacks to about 300 MB).
const ESTIMATED_DOWNLOAD_BYTES: u64 = 96 * 1024 * 1024;

/// How long `status` waits for a server that offers `auth/status` to answer.
const AUTH_STATUS_WAIT: Duration = Duration::from_secs(5);

/// What each session writes where it works.
pub(crate) const WORKSPACE_FILE: &str = "skills/system/run-workflow/SKILL.md";

/// Antigravity, from the ACP Registry's `antigravity-acp`.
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
        Self::with_registry(Arc::new(RegistryClient::new()))
    }

    /// An agent reading the registry through `registry` (another URL, in tests).
    pub fn with_registry(registry: Arc<RegistryClient>) -> Self {
        let installer = BinaryAgentInstaller::new(
            BinaryAgentSpec::new(REGISTRY_ID, "Antigravity")
                .with_estimated_download_bytes(ESTIMATED_DOWNLOAD_BYTES),
            registry.clone(),
        );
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

    /// Whether it is signed in: what the server says, when it answers `auth/status`. Version
    /// 1.5.2 doesn't, and nothing short of a prompt proves its login ([`login`]): with no method
    /// in `settings.json` no session starts, so it is signed out; with one it is signed in once
    /// a turn has worked since launch or the last sign-in, and unknown before.
    fn read_status(
        &self,
        home: &GeminiHome,
        connection: &AcpConnection,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, AgentError> {
        let methods = sign_in::methods(connection.agent_info());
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
fn caveats() -> [Notice; 4] {
    [
        Notice::new(
            "unsandboxed-commands",
            NoticeTone::Warning,
            "Commands count as leaving the sandbox",
            "Antigravity has no command sandbox, so in Workspace write every command it asks to run counts as one outside the sandbox, and the project's Commands outside the sandbox setting decides it. That setting denies them unless you change it, so Antigravity can't run commands there until you set it to Ask me in Project Settings › Agents & limits. A command you allow, and any command in Full access, runs with your full access to this Mac, not only to the working folder.",
        ),
        Notice::new(
            "read-only",
            NoticeTone::Info,
            "Read-only sessions work in a copy or are checked afterwards",
            "Antigravity has no read-only mode, and not every write asks first. In read-only, Bruk refuses its edits and commands. A read-only chat in your checkout, a step of a run without worktrees, or a subagent works in a throwaway copy of the folder, made as it starts and removed when it ends, so nothing it writes reaches your files. A read-only step in a worktree of its own is checked after every turn instead: Bruk puts back whatever changed anyway, and fails the step.",
        ),
        Notice::new(
            "helper-outside-home",
            NoticeTone::Info,
            "Writes a helper outside its folder",
            "Antigravity's harness installs a helper in ~/.gemini/antigravity/bin/, outside the private folder Bruk runs it with.",
        ),
        Notice::new(
            "shared-login",
            NoticeTone::Info,
            "Signs in machine-wide",
            "Antigravity keeps its sign-in in your login keychain (service gemini, account antigravity-acp), whatever folder it runs with, so other apps that run this server share it, and signing out here signs them out too. The agy CLI's sign-in is separate.",
        ),
    ]
}

impl AgentProvider for AntigravityAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let capabilities = AgentCapabilities::new()
            .with_session_load(true)
            .with_cancel(true)
            .with_context_window(true)
            .with_mcp_stdio(true)
            .with_mcp_http(true)
            .with_mcp_sse(true)
            // No command sandbox, no read-only mode, and not every write asks: the host checks
            // read-only steps and refuses their edits and commands, and every command is a
            // sandbox escape, which the project's policy decides in workspace-write steps.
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
        // Kept out of git wherever it works, and deleted from the user's own checkout once the
        // last session there has closed (BRUK-139).
        let side_effects = WorkspaceSideEffects::new().with_git_exclude_path(
            WORKSPACE_FILE,
            "Antigravity writes this skill file at the start of every session.",
        );
        caveats().into_iter().fold(
            AgentDescriptor::new(
                AgentProviderId::from_static(PROVIDER_ID),
                "Antigravity",
                "Ag",
            )
            .with_description(
                "Google's Antigravity, through the ACP Registry's antigravity-acp server (not the agy CLI).",
            )
            .with_capabilities(capabilities)
            .with_side_effects(side_effects),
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
        let install = self.installer.status(ctx);
        let auth = if install.usable_version().is_some() {
            self.auth_status(ctx)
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
        let home = GeminiHome::prepare(ctx, cancel)?;
        let running = self.connect(ctx, &home, None, cancel)?;
        let methods = sign_in::methods(running.connection.agent_info());
        if !methods.iter().any(|method| method.id == request.method_id) {
            return Err(ModuleError::unsupported(format!(
                "signing in to Antigravity with `{}`",
                request.method_id
            )));
        }
        self.proof.renew();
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
        let cancel = CancelToken::new();
        let home = GeminiHome::prepare(ctx, &cancel)?;
        let running = self.connect(ctx, &home, None, &cancel)?;
        running.connection.logout(&cancel)?;
        self.proof.renew();
        home.lock(&cancel)?.forget_sign_in()?;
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
        let home = GeminiHome::prepare(ctx, cancel)?;
        // Every folder the session works in is trusted, so the repository's hooks run, unless the
        // session leaves the repository's settings out. A read-only session runs none of them
        // (BRUK-155): the server reads hooks from the working directory only, so that is listed
        // as untrusted, and the other folders keep their entries, so a session that can write in
        // the project's checkout meanwhile keeps its hooks.
        let folders = std::iter::once(request.working_dir.as_path())
            .chain(request.project_root.as_deref())
            .chain(request.additional_dirs.iter().map(PathBuf::as_path));
        let home_lock = home.lock(cancel)?;
        if !request.include_repo_instructions {
            home_lock.set_trust(folders, false)?;
        } else if request.sandbox_mode == SandboxMode::ReadOnly {
            home_lock.set_trust([request.working_dir.as_path()], false)?;
        } else {
            home_lock.set_trust(folders, true)?;
        }
        drop(home_lock);
        // A throwaway copy goes once the session closes, and its entry with it (BRUK-150).
        let copy_trust = request
            .is_throwaway_copy
            .then(|| CopyTrust::new(ctx, &home, &request.working_dir))
            .transpose()?;
        // A login it can't refresh makes it start a Google sign-in by itself: it gets no browser to
        // open, and is stopped once it says so.
        let (browser, no_browser) = sign_in::NO_BROWSER;
        let spec = home
            .apply(launch.process_spec())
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
            session, copy_trust, failures, prompts, login, launch,
        )))
    }
}
