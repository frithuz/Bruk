use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use factory_acp::{
    choices::SessionChoices,
    client::{AcpConnection, ClientOptions, SessionOptions},
    install::{NpmAgentInstaller, NpmAgentSpec},
    registry::RegistryClient,
    sign_in::codex as login,
    toolchain::Toolchain,
};
use factory_module_api::{
    AgentProviderId, CancelToken, ModuleContext, ModuleError, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEventSink, AuthMethod, AuthStatus, InstallRequest,
        InstallStatus, PromptCapabilities, SessionStartRequest, SignInRequest,
    },
    settings::{Notice, NoticeTone, SettingActionOutcome, SettingsMap, SettingsSchema},
};

use crate::{
    PROVIDER_ID, REGISTRY_ID,
    adapter::{CodexAdapter, TurnFailures},
    home::{LockedHome, RepositoryServers, storage_error},
    session::CodexSession,
    settings,
};

/// Codex provider backed by the ACP Registry’s npm distribution.
pub struct CodexAgent {
    pub(crate) installer: NpmAgentInstaller,
    /// Where the user's own Codex may keep its login, in the order Bruk looks.
    pub(crate) user_auth_files: Option<Vec<PathBuf>>,
}

impl CodexAgent {
    pub fn new() -> Self {
        Self {
            installer: NpmAgentInstaller::new(
                NpmAgentSpec::new(REGISTRY_ID, "Codex")
                    .with_component("Codex", "@openai/codex")
                    .with_estimated_download_bytes(160 * 1024 * 1024),
                Arc::new(RegistryClient::new()),
                Arc::new(Toolchain::new()),
            ),
            user_auth_files: None,
        }
    }

    /// Where the user's own Codex may keep its login, in the order Bruk looks: the first of these
    /// files that's there is linked into Bruk's private Codex home. `auth.json` in `CODEX_HOME`
    /// and then in `~/.codex` unless set here ([`login::user_auth_files`]). An empty list never links one.
    #[must_use]
    pub fn with_user_auth_files(mut self, files: impl IntoIterator<Item = PathBuf>) -> Self {
        self.user_auth_files = Some(files.into_iter().collect());
        self
    }

    /// What installs Codex's adapter, and Bruk's Node.js that runs it: its version stores, for
    /// tests that put an install in place as the settings page would.
    pub fn installer(&self) -> &NpmAgentInstaller {
        &self.installer
    }

    /// The user's login to link into `home` now ([`login::find_user_auth_file`]).
    fn user_auth_file(&self, ctx: &ModuleContext, home: &LockedHome) -> Option<PathBuf> {
        if !ctx.host().provider_logins.allows_shared() {
            return None;
        }
        // A shell started by a parent Codex may point CODEX_HOME at that profile's private
        // module. Look only for an external CLI login, and only in interactive persistent hosts.
        let candidates = self
            .user_auth_files
            .clone()
            .unwrap_or_else(login::user_auth_files);
        let candidates: Vec<_> = candidates
            .into_iter()
            .filter(|file| crate::home::external_login(file))
            .collect();
        login::find_user_auth_file(&candidates, &home.path)
    }

    /// `user_file`, when it holds a login found dead that Bruk doesn't link
    /// ([`login::dead_user_login`]): Codex needs signing in, and isn't offered that login.
    fn dead_login<'a>(
        &self,
        home: &LockedHome,
        user_file: Option<&'a Path>,
    ) -> Result<Option<&'a Path>, ModuleError> {
        let Some(file) = user_file else {
            return Ok(None);
        };
        Ok(login::dead_user_login(&home.path, file)
            .map_err(storage_error)?
            .then_some(file))
    }

    /// The user's login to offer to link (`user_file`), unless it was found dead.
    fn offered_user_file<'a>(
        &self,
        home: &LockedHome,
        user_file: Option<&'a Path>,
    ) -> Result<Option<&'a Path>, ModuleError> {
        Ok(match self.dead_login(home, user_file)? {
            Some(_) => None,
            None => user_file,
        })
    }

    fn connect(
        &self,
        ctx: &ModuleContext,
        home: &LockedHome,
        request: Option<&SessionStartRequest>,
        cancel: &CancelToken,
    ) -> Result<Arc<AcpConnection>, AgentError> {
        self.connect_with(ctx, home, request, TurnFailures::default(), None, cancel)
    }

    /// [`Self::connect`], its sessions' event filters leaving the error codex-acp ends a turn
    /// with in `failures` ([`CodexSession`]).
    ///
    /// Check the repository's MCP entries before launching Codex ([`RepositoryServers::read`]).
    fn connect_with(
        &self,
        ctx: &ModuleContext,
        home: &LockedHome,
        request: Option<&SessionStartRequest>,
        failures: TurnFailures,
        callbacks: Option<&dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<AcpConnection>, AgentError> {
        let servers = match request {
            Some(request) => RepositoryServers::read(request)?,
            None => RepositoryServers::default(),
        };
        let launch = self.installer.launch(ctx)?;
        let native =
            callbacks.and_then(|cb| crate::native::for_launch(&launch, &home.path, ctx.host(), cb));
        home.write_config(request, &ctx.host().os, native.as_ref())?;
        let spec = home.process(launch.process_spec(), request, &servers, native.as_ref())?;
        // Codex gives each MCP server 30 s to start (its `startup_timeout_sec` default), but
        // `codex-acp` answers `session/new` without waiting for them unless asked to with
        // `_meta.mcpStartupAwaitTimeoutMs`, which Bruk doesn't send. So opening keeps the usual
        // limit, and a server that fails comes after the session opens, as a failed
        // `mcp__<server>__startup` tool call (`StartupReports`), but for one in `CODEX_CONFIG`
        // (`servers.moved`), which codex-acp 2.13.0 doesn't report.
        let options = ClientOptions::for_host(ctx.host()).with_elicitation_url(true);
        let linked = match login::PrivateLogin::read(&home.path).map_err(storage_error)? {
            login::PrivateLogin::Linked { target } => Some((home.path.clone(), target)),
            _ => None,
        };
        AcpConnection::spawn(
            ctx,
            spec,
            options,
            Arc::new(CodexAdapter {
                _launch: launch,
                linked,
                failures,
                moved_servers: servers.moved_names(),
            }),
            cancel,
        )
    }

    fn methods(&self, conn: &AcpConnection, user_file: Option<&Path>) -> Vec<AuthMethod> {
        login::methods(conn.agent_info(), user_file)
    }

    fn read_status(
        &self,
        conn: &AcpConnection,
        login: &login::PrivateLogin,
        user_file: Option<&Path>,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, AgentError> {
        let methods = self.methods(conn, user_file);
        Ok(match conn.auth_status(Duration::from_secs(5), cancel)? {
            Some(status) => login::auth_status(&status, login, methods),
            None => AuthStatus::Unknown {
                reason: "Codex didn't report its sign-in status".into(),
                methods,
            },
        })
    }

    /// Whether it is signed in, and, once it is, the models and effort levels its sessions offer,
    /// read from a session and kept ([`SessionChoices::read`]).
    ///
    /// A linked login found dead isn't linked again, and its status says to run `codex login`
    /// (BRUK-157): codex-acp's own status, which goes over the network, might still call it signed
    /// in, or not answer in time.
    ///
    /// It lets go of Codex's private home once its process has started, before it reads the
    /// session, as [`AgentProvider::open_session`] does: other checks and sessions waiting for the
    /// home needn't wait for the check's session to open (BRUK-160).
    fn auth_status(&self, ctx: &ModuleContext) -> Result<AuthStatus, AgentError> {
        let cancel = CancelToken::new();
        let home = LockedHome::open(ctx, &cancel)?;
        let user_file = self.user_auth_file(ctx, &home);
        let login = home.current_login(user_file.as_deref())?;
        let dead = self.dead_login(&home, user_file.as_deref())?;
        let offered = self.offered_user_file(&home, user_file.as_deref())?;
        let conn = self.connect(ctx, &home, None, &cancel)?;
        drop(home);
        let status = self.read_status(&conn, &login, offered, &cancel)?;
        let status = match dead {
            Some(file) if !status.is_signed_in() => AuthStatus::needs_sign_in(
                login::dead_user_login_reason(file),
                status.methods().to_vec(),
            ),
            _ => status,
        };
        if status.is_signed_in() {
            SessionChoices::read(ctx, &conn, &cancel);
        }
        Ok(status)
    }
}

impl Default for CodexAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentProvider for CodexAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let capabilities = AgentCapabilities::new()
            .with_session_load(true)
            .with_cancel(true)
            .with_steering(true)
            .with_context_window(true)
            .with_mcp_stdio(true)
            .with_mcp_http(true)
            .with_command_sandbox(true)
            .with_enforced_read_only(true)
            // Its sandbox keeps these from being written, and asks first (BRUK-154).
            .with_protected_folders([".codex", ".agents", ".git"])
            .with_refusal_cancels_turn(true)
            .with_sign_out(true)
            .with_version_pinning(true)
            .with_version_choice(true)
            .with_rollback(true)
            .with_prompt(
                PromptCapabilities::new()
                    .with_images(true)
                    .with_embedded_resources(true)
                    .with_additional_directories(true),
            );
        AgentDescriptor::new(AgentProviderId::from_static(PROVIDER_ID), "Codex", "Cx")
            .with_description("OpenAI’s Codex, installed with its ACP adapter.")
            .with_removal_note("Bruk disconnects any linked Codex login in this profile. Your Codex CLI stays signed in.")
            .with_capabilities(capabilities)
            .with_caveat(Notice::new("temporary-files", NoticeTone::Info, "Writable temporary folders",
                "Workspace-write sessions can write to /tmp and $TMPDIR."))
            .with_caveat(Notice::new("keychain-login", NoticeTone::Info, "Codex logins in the Keychain",
                "Bruk and named Bruk Dev profiles can link your Codex CLI login from auth.json in $CODEX_HOME or ~/.codex. A fresh Bruk Dev session always signs in separately. If your CLI keeps its login in the Keychain, sign in separately here."))
            .with_caveat(Notice::new("login-file", NoticeTone::Warning, "Shell access to credentials",
                "Sandboxed commands can read $CODEX_HOME/auth.json, including your Codex credentials when you use a linked login."))
            .with_caveat(Notice::new("protected-folders", NoticeTone::Info, "Protected folders",
                "Codex asks before changing .codex, .agents or .git. Bruk doesn't approve that on its own in any mode: it asks you when the project's Commands outside the sandbox setting is Ask me, and refuses otherwise."))
            .with_caveat(Notice::new("escalation", NoticeTone::Warning, "Approving an escalation",
                "Approving a command that requests access outside the sandbox lets it run with the sandbox fully disabled."))
            .with_caveat(Notice::new("network", NoticeTone::Info, "No network access in Workspace write",
                "Commands in workspace-write sessions can't reach the network from inside Codex's sandbox. One that needs it asks to run outside the sandbox, which the project's Commands outside the sandbox setting decides: denied unless you set it to Ask me in Project Settings › Agents & limits. Codex's own network_access and writable_roots settings no longer apply."))
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(self.installer.settings_sections(ctx).into_iter().fold(
            settings::schema(&SessionChoices::kept(ctx)),
            SettingsSchema::with_section,
        ))
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        id: &str,
        _: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        self.installer
            .invoke_setting_action(ctx, id)
            .unwrap_or_else(|| Err(ModuleError::unsupported(id)))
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
                        &format!("agent.status_failed agent=codex err={}", err.kind()),
                    )
                })
                .unwrap_or_else(|err| AuthStatus::Unknown {
                    reason: err.to_string(),
                    methods: vec![],
                })
        } else {
            AuthStatus::Unknown {
                reason: "Install Codex to check its sign-in status".into(),
                methods: vec![],
            }
        };
        let offered = SessionChoices::kept(ctx);
        Ok(AgentStatus::new(install, auth)
            .with_models(settings::models(&offered))
            .with_efforts(settings::efforts(&offered)))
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

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        let options = login::sign_in_options(&request)?;
        let home = LockedHome::open(ctx, cancel)?;
        let user_file = self.user_auth_file(ctx, &home);
        if request.method_id == login::USER_LOGIN {
            let file = user_file
                .as_deref()
                .ok_or_else(|| ModuleError::not_found("Your Codex login"))?;
            if self.dead_login(&home, Some(file))?.is_some() {
                return Err(ModuleError::invalid_input(login::dead_user_login_reason(
                    file,
                )));
            }
            if ctx.host().os == "macos"
                && login::PrivateLogin::read(&home.path).map_err(storage_error)?
                    == login::PrivateLogin::None
            {
                let conn = self.connect(ctx, &home, None, cancel)?;
                if self
                    .read_status(&conn, &login::PrivateLogin::None, Some(file), cancel)?
                    .is_signed_in()
                {
                    return Err(ModuleError::invalid_input(
                        "Sign out of Bruk’s private Codex login before linking your CLI login",
                    ));
                }
            }
            let login = login::use_user_login(&home.path, file).map_err(storage_error)?;
            let conn = self.connect(ctx, &home, None, cancel)?;
            return Ok(self.read_status(&conn, &login, Some(file), cancel)?);
        }
        let mut conn = self.connect(ctx, &home, None, cancel)?;
        let methods = self.methods(&conn, self.offered_user_file(&home, user_file.as_deref())?);
        if !methods.iter().any(|m| m.id == request.method_id) {
            return Err(ModuleError::unsupported(format!(
                "Codex sign-in method {}",
                request.method_id
            )));
        }
        if login::PrivateLogin::read(&home.path)
            .map_err(storage_error)?
            .is_user_login()
        {
            // Codex caches the account at startup. Restart after removing the user's login,
            // before authenticate can write a new key through their link.
            drop(conn);
            login::prepare_private_sign_in(&home.path).map_err(storage_error)?;
            conn = self.connect(ctx, &home, None, cancel)?;
        } else {
            login::prepare_private_sign_in(&home.path).map_err(storage_error)?;
        }
        if let Some(event) = login::sign_in_status(&request.method_id) {
            events.emit(event);
        }
        let status = conn.sign_in(&request.method_id, options, events, cancel)?;
        Ok(login::auth_status(
            &status,
            &login::PrivateLogin::Own,
            methods,
        ))
    }

    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        factory_acp::sign_in::require_live(ctx)?;
        let cancel = CancelToken::new();
        let home = LockedHome::open(ctx, &cancel)?;
        let user_file = self.user_auth_file(ctx, &home);
        // The user's own login, linked or in a file that replaced the link, is only removed, which
        // works even if the adapter cannot currently start. Codex's logout would revoke it.
        let mut logged_out = None;
        let outcome = login::sign_out(&home.path, user_file.as_deref(), || {
            let conn = self.connect(ctx, &home, None, &cancel)?;
            conn.logout(&cancel)?;
            logged_out = Some(conn);
            Ok(())
        })?;
        let outcome = match outcome {
            login::SignedOut::Unlinked => "unlinked",
            login::SignedOut::LoggedOut => "logged_out",
            _ => "other",
        };
        ctx.log().info(
            "sign-in",
            &format!("agent.sign_out agent=codex outcome={outcome}"),
        );
        let user_file = self.offered_user_file(&home, user_file.as_deref())?;
        let methods = match logged_out {
            Some(conn) => self.methods(&conn, user_file),
            None => self
                .connect(ctx, &home, None, &cancel)
                .map(|conn| self.methods(&conn, user_file))
                .unwrap_or_else(|_| {
                    user_file
                        .filter(|file| file.is_file())
                        .map(login::user_login_method)
                        .into_iter()
                        .collect()
                }),
        };
        Ok(AuthStatus::signed_out(methods))
    }

    // Removing a provider detaches its link without asking the adapter to revoke a token.
    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        if ctx.host().provider_logins.allows_shared() {
            let home = LockedHome::open(ctx, &CancelToken::new())?;
            login::unlink_user_login(&home.path, None).map_err(storage_error)?;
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
        let home = LockedHome::open(ctx, cancel)?;
        home.current_login(self.user_auth_file(ctx, &home).as_deref())?;
        let failures = TurnFailures::default();
        let conn = self.connect_with(
            ctx,
            &home,
            Some(&request),
            failures.clone(),
            Some(callbacks.as_ref()),
            cancel,
        )?;
        drop(home);
        let session = conn.open_session(&request, callbacks, SessionOptions::new(), cancel)?;
        Ok(Arc::new(CodexSession::new(session, failures)))
    }
}
