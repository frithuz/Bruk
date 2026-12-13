//! A complete module written against the public API, the way a module crate would write it, and
//! tested with the test host. Being an integration test, it can only use what other crates can:
//! every `#[non_exhaustive]` type here is built through its constructor and setters.

use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, ModuleSettingsHandler, NoProgress, ProgressSink, StatusBarItemId, StepTypeId,
    ToolbarItemId,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind,
        AuthStatus, DownloadPreview, FileDiff, InstallRequest, InstallStatus, PermissionDecision,
        PermissionOption, PermissionOptionKind, PermissionRequest, PromptCapabilities,
        PromptContent, PromptOutcome, PromptRequest, SandboxMode, SessionStartRequest,
        SignInRequest, StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind, UsageReport,
        UsageScope, WorkspaceSideEffects,
    },
    commands::{
        CommandContext, CommandContribution, CommandHandler, CommandOutcome, CommandRequest,
        CommandSource, KeyShortcut, MenuItemContribution, ModuleMenu, ProjectRef,
        StatusBarItemContribution, ToolbarItemContribution, ToolbarMenuEntry, View, When,
    },
    definitions::{DefinitionBundle, DefinitionKind},
    services::{
        ActionTarget, Checksum, DownloadRequest, HttpError, HttpRequest, Notification,
        NotificationAction, ProcessEnvMode, ProcessError, ProcessOutput, ProcessSpec,
        SettingsScope,
    },
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, InfoRow, Notice, NoticeTone, SelectChoice,
        SettingAction, SettingActionOutcome, SettingsMap, SettingsSchema, SettingsSection,
    },
    steps::{
        StepExecOutcome, StepExecRequest, StepLogLevel, StepLogSink, StepPort, StepStatus,
        StepTypeDescriptor, StepValueType, WorkflowStepHandler, step_type_uses,
    },
    testing::{
        HttpFixture, RecordingAuthEvents, RecordingProgress, RecordingSessionCallbacks,
        RecordingStepLog, TestHost,
    },
};
use serde_json::json;

const REGISTRY_URL: &str = "https://registry.example.com/echo.json";
const BINARY_URL: &str = "https://registry.example.com/echo-agent-1.2.0";
const BINARY_SHA: &str = "1f2e3d";
const LOGIN_URL: &str = "https://echo.example.com/login";

fn provider_id() -> AgentProviderId {
    AgentProviderId::from_static("echo")
}

// ---- The module ------------------------------------------------------------------------------

struct EchoModule {
    /// Return a provider the manifest doesn't list, to check the host notices.
    extra_provider: bool,
}

impl Module for EchoModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.echo"), "Echo", "1.0.0")
            .with_description("An agent that repeats what you say.")
            .with_license("MIT")
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::Storage)
            .with_capability(Capability::network(["registry.example.com"]))
            .with_capability(Capability::Settings)
            .with_capability(Capability::Notifications)
            .with_agent_provider(provider_id())
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        let mut providers: Vec<Arc<dyn AgentProvider>> = vec![Arc::new(EchoAgent)];
        if self.extra_provider {
            providers.push(Arc::new(UnlistedAgent));
        }
        providers
    }
}

struct EchoAgent;

fn probe_version(ctx: &ModuleContext) -> Result<Option<String>, ModuleError> {
    let spec = ProcessSpec::new("echo-agent")
        .with_arg("--version")
        .with_timeout_secs(10);
    match ctx.process().run(spec, &CancelToken::new()) {
        Ok(output) if output.success() => Ok(Some(output.stdout.trim().to_owned())),
        Ok(output) => Err(ModuleError::other(output.stderr)),
        Err(ProcessError::NotFound { .. }) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

impl AgentProvider for EchoAgent {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(provider_id(), "Echo", "Ec")
            .with_description("Repeats your prompt.")
            .with_license_name("MIT")
            .with_capabilities(
                AgentCapabilities::new()
                    .with_cancel(true)
                    .with_session_load(true)
                    .with_mcp_stdio(true)
                    .with_cost_reporting(true)
                    .with_prompt(PromptCapabilities::new().with_images(true)),
            )
            .with_side_effects(WorkspaceSideEffects::new().with_git_exclude_path(
                ".echo/session.json",
                "Echo keeps the session it repeats in this file.",
            ))
            .with_caveat(Notice::new(
                "no_sandbox",
                NoticeTone::Warning,
                "No command sandbox",
                "Echo runs commands without a sandbox.",
            ))
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let detected = probe_version(ctx)?.unwrap_or_else(|| "not found".to_owned());
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("defaults", "Defaults")
                .with_item(
                    Field::new(
                        "model",
                        "Model",
                        FieldKind::choice([
                            SelectChoice::new("echo-1", "Echo 1"),
                            SelectChoice::new("echo-2", "Echo 2"),
                        ]),
                    )
                    .with_default("echo-1")
                    .with_session_option_key("model"),
                )
                .with_item(InfoRow::new("detected", "Detected", detected).with_monospace(true))
                .with_item(SettingAction::new("redetect", "Re-detect")),
        ))
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
        _values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        match action_id {
            "redetect" => {
                probe_version(ctx)?;
                Ok(SettingActionOutcome::RefreshSchema)
            }
            other => Err(ModuleError::unsupported(format!("the action `{other}`"))),
        }
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let api_key = AuthMethod::new("api_key", "API key", AuthMethodKind::ApiKey);
        let browser = AuthMethod::new("browser", "Sign in with Echo", AuthMethodKind::BrowserOAuth);
        let install = match probe_version(ctx)? {
            Some(version) => InstallStatus::installed(version),
            None => InstallStatus::NotInstalled {
                download_preview: Some(
                    DownloadPreview::new("echo-agent", "1.2.0", BINARY_URL)
                        .with_estimated_size_bytes(11)
                        .with_license_name("MIT"),
                ),
            },
        };
        let signed_in = ctx
            .settings()
            .load(SettingsScope::Global)?
            .get("signed_in")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let auth = if signed_in {
            AuthStatus::signed_in()
        } else {
            AuthStatus::signed_out([api_key, browser])
        };
        Ok(AgentStatus::new(install, auth).with_model(SelectChoice::new("echo-1", "Echo 1")))
    }

    fn install_or_update(
        &self,
        ctx: &ModuleContext,
        _request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        let index = ctx
            .http()
            .get(HttpRequest::get(REGISTRY_URL), cancel)?
            .error_for_status()?
            .json::<serde_json::Value>()?;
        let version = index["version"].as_str().unwrap_or_default().to_owned();
        let destination = ctx.storage().data_dir()?.join(&version).join("echo-agent");
        let download = DownloadRequest::new(index["url"].as_str().unwrap_or_default(), destination)
            .with_checksum(Checksum::Sha256Hex(
                index["sha256"].as_str().unwrap_or_default().to_owned(),
            ))
            .with_max_bytes(1024);
        match ctx.http().download_file(download, progress, cancel) {
            Ok(_) => {
                ctx.notifications().clear("install-failed")?;
                ctx.log()
                    .info("install", &format!("installed Echo {version}"));
                Ok(InstallStatus::installed(version))
            }
            Err(err) => {
                ctx.notifications().notify(
                    Notification::new(
                        "install-failed",
                        "Echo couldn't be installed",
                        err.to_string(),
                    )
                    .with_tone(NoticeTone::Error)
                    .with_inbox_setup(true)
                    .with_action(NotificationAction::new(
                        "Open Settings",
                        ActionTarget::OpenAgentSettings {
                            provider: provider_id(),
                        },
                    )),
                )?;
                Err(err.into())
            }
        }
    }

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        _cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        if request.method_id == "browser" {
            // Like Claude's and Codex's logins, Echo's opens the browser itself, so Bruk only
            // shows the page.
            events.emit(AuthEvent::already_opened_url(LOGIN_URL));
        } else {
            events.emit(AuthEvent::Status {
                message: "Checking the key…".to_owned(),
            });
            let key = request
                .secret_input
                .ok_or_else(|| ModuleError::invalid_input("enter an API key"))?;
            if !key.expose().starts_with("echo-") {
                return Err(ModuleError::invalid_input("that isn't an Echo key"));
            }
        }
        let mut settings = ctx.settings().load(SettingsScope::Global)?;
        settings.insert("signed_in".to_owned(), json!(true));
        ctx.settings().save(SettingsScope::Global, &settings)?;
        Ok(AuthStatus::signed_in())
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        // A real agent module would spawn its agent here, in the session's environment.
        let probe = ProcessSpec::new("echo-agent")
            .with_arg("--check")
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
            .with_env_remove_prefix("npm_config_");
        ctx.process().run(probe, cancel)?;
        Ok(Arc::new(EchoSession {
            id: request
                .resume_session_id
                .clone()
                .unwrap_or_else(|| "echo-session-1".to_owned()),
            callbacks,
            sandbox_mode: request.sandbox_mode,
            cancelled: Arc::new(Mutex::new(None)),
        }))
    }
}

struct UnlistedAgent;

impl AgentProvider for UnlistedAgent {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("unlisted"), "Unlisted", "Un")
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        _request: SessionStartRequest,
        _callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        Err(AgentError::other("unused"))
    }
}

struct EchoSession {
    id: String,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    sandbox_mode: SandboxMode,
    /// The running turn's token, so `cancel` can reach it from another thread.
    cancelled: Arc<Mutex<Option<CancelToken>>>,
}

impl EchoSession {
    /// Starts a tool call, asks the host whether it may go ahead, and reports how it ended.
    fn run_tool(&self, call: ToolCall, request: PermissionRequest) -> ToolCallStatus {
        let id = call.id.clone();
        self.callbacks.on_event(AgentEvent::ToolCallStarted(call));
        let decision = self.callbacks.request_permission(
            request
                .with_option(PermissionOption::new(
                    "once",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "no",
                    "Reject",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        let status = match decision {
            PermissionDecision::Selected { option_id } if option_id == "once" => {
                ToolCallStatus::Completed
            }
            _ => ToolCallStatus::Failed,
        };
        self.callbacks.on_event(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new(id).with_status(status),
        ));
        status
    }
}

impl AgentSession for EchoSession {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        *self.cancelled.lock().unwrap() = Some(cancel.clone());
        let send = |event| self.callbacks.on_event(event);
        let text: String = request
            .content
            .iter()
            .filter_map(|content| match content {
                PromptContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        // "/wait" stands in for a long turn: it only ends when cancelled.
        if text == "/wait" {
            send(AgentEvent::warning("waiting for Stop"));
            return if cancel.wait_timeout(Duration::from_secs(30)) {
                Ok(PromptOutcome::new(StopReason::Cancelled))
            } else {
                Err(AgentError::Timeout {
                    after_secs: Some(30),
                })
            };
        }

        // "/escalate" asks for what a sandbox doesn't give: network access to a host, a command
        // outside the sandbox, and a switch to a mode that skips permission prompts. The module
        // says which is which in the request's fields, so the host never reads `raw_input`.
        if text == "/escalate" {
            self.run_tool(
                ToolCall::new("net", "Reach registry.example.com", ToolKind::Other),
                PermissionRequest::new("net", "Reach registry.example.com", ToolKind::Other)
                    .with_raw_input(json!({ "host": "registry.example.com" }))
                    .with_network_host("registry.example.com"),
            );
            self.run_tool(
                ToolCall::new("make", "make", ToolKind::Execute),
                PermissionRequest::new("make", "Run make outside the sandbox", ToolKind::Execute)
                    .with_command("make")
                    .with_escapes_sandbox(true),
            );
            self.run_tool(
                ToolCall::new("plan", "Approve the plan", ToolKind::SwitchMode),
                PermissionRequest::new("plan", "Approve the plan", ToolKind::SwitchMode)
                    .with_raw_input(json!({ "mode": "bypassPermissions" })),
            );
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }

        send(AgentEvent::thought("The user wants an echo."));
        send(AgentEvent::ThoughtBoundary);

        self.run_tool(
            ToolCall::new("t1", "Write echo.txt", ToolKind::Edit)
                .with_diff(FileDiff::new("echo.txt", "echo")),
            PermissionRequest::new("t1", "Write echo.txt", ToolKind::Edit)
                .with_diff(FileDiff::new("echo.txt", "echo")),
        );

        let (first, second) = text.split_at(text.len() / 2);
        send(AgentEvent::message(first));
        send(AgentEvent::message(second));
        send(AgentEvent::MessageBoundary);
        let usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(text.len() as u64)
            .with_output_tokens(text.len() as u64)
            .with_cost_micros(if self.sandbox_mode == SandboxMode::FullAccess {
                20
            } else {
                10
            })
            // Echo prices tokens from a list rather than reporting what was billed.
            .with_cost_is_estimate(true);
        send(AgentEvent::Usage(usage.clone()));
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
    }

    fn cancel(&self) -> Result<(), AgentError> {
        if let Some(token) = self.cancelled.lock().unwrap().as_ref() {
            token.cancel();
        }
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

// ---- Tests -----------------------------------------------------------------------------------

fn module() -> EchoModule {
    EchoModule {
        extra_provider: false,
    }
}

fn loaded() -> (tempfile::TempDir, TestHost, Arc<dyn AgentProvider>) {
    let dir = tempfile::tempdir().unwrap();
    let module = module();
    let host = TestHost::for_module(&module, dir.path());
    let mut providers = host.load(&module).unwrap();
    assert_eq!(providers.len(), 1);
    (dir, host, providers.remove(0))
}

fn serve_registry(host: &TestHost) {
    host.http().respond(
        REGISTRY_URL,
        HttpFixture::json(&json!({
            "version": "1.2.0",
            "url": BINARY_URL,
            "sha256": BINARY_SHA,
        })),
    );
    host.http().respond(
        BINARY_URL,
        HttpFixture::ok("#!/bin/echo").with_checksum(Checksum::Sha256Hex(BINARY_SHA.to_owned())),
    );
}

#[test]
fn the_module_loads_and_describes_its_agent() {
    let (_dir, host, agent) = loaded();
    let descriptor = agent.descriptor();
    assert_eq!(descriptor.id, "echo");
    assert!(descriptor.capabilities.supports_cancel);
    assert!(descriptor.capabilities.prompt.images);
    let excluded = &descriptor.side_effects.git_exclude_paths;
    assert_eq!(excluded.len(), 1);
    assert_eq!(excluded[0].path, ".echo/session.json");
    assert!(excluded[0].reason.starts_with("Echo "), "{excluded:?}");
    assert_eq!(host.module_root(), host.storage().root());
}

#[test]
fn the_host_refuses_providers_the_manifest_does_not_list() {
    let dir = tempfile::tempdir().unwrap();
    let module = EchoModule {
        extra_provider: true,
    };
    let host = TestHost::for_module(&module, dir.path());
    let err = host.load(&module).err().unwrap();
    assert!(matches!(err, ModuleError::InvalidManifest { .. }), "{err}");
    assert!(err.to_string().contains("unlisted"), "{err}");
}

#[test]
fn status_offers_a_download_until_the_agent_is_found() {
    let (_dir, host, agent) = loaded();
    let ctx = host.context();

    let status = agent.status(&ctx).unwrap();
    let InstallStatus::NotInstalled {
        download_preview: Some(preview),
    } = &status.install
    else {
        panic!("expected a download preview, got {:?}", status.install);
    };
    assert_eq!(preview.source_url, BINARY_URL);
    assert_eq!(status.auth.methods()[0].kind, AuthMethodKind::ApiKey);
    assert!(!status.is_ready());

    host.process().stub(
        "echo-agent",
        ["--version"],
        ProcessOutput::ok(
            "1.2.0
",
        ),
    );
    host.settings()
        .set_value(SettingsScope::Global, "signed_in", true);
    let status = agent.status(&ctx).unwrap();
    assert_eq!(status.install.usable_version(), Some("1.2.0"));
    assert!(status.is_ready());

    let probe = &host.process().specs()[1];
    assert_eq!(probe.args, ["--version"]);
    assert_eq!(probe.timeout_secs, Some(10));
}

#[test]
fn installing_downloads_a_verified_file_into_data_storage() {
    let (_dir, host, agent) = loaded();
    serve_registry(&host);
    let progress = RecordingProgress::new();

    let status = agent
        .install_or_update(
            &host.context(),
            InstallRequest::InstallOrUpdate,
            &progress,
            &CancelToken::new(),
        )
        .unwrap();

    assert_eq!(status, InstallStatus::installed("1.2.0"));
    let installed = host.storage().data_root().join("1.2.0/echo-agent");
    assert_eq!(std::fs::read_to_string(&installed).unwrap(), "#!/bin/echo");
    assert!(!installed.with_file_name("echo-agent.part").exists());
    let last = progress.last().unwrap();
    assert_eq!((last.completed, last.total), (11, Some(11)));
    assert_eq!(host.notifications().cleared(), ["install-failed"]);
    assert!(host.log().contains("installed Echo 1.2.0"));
}

#[test]
fn a_checksum_mismatch_leaves_nothing_behind_and_tells_the_user() {
    let (_dir, host, agent) = loaded();
    serve_registry(&host);
    host.http().fail_checksum(BINARY_URL);

    let err = agent
        .install_or_update(
            &host.context(),
            InstallRequest::InstallOrUpdate,
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap_err();

    assert!(
        matches!(
            err,
            ModuleError::Http {
                error: HttpError::ChecksumMismatch { .. }
            }
        ),
        "{err:?}"
    );
    assert!(!host.storage().data_root().join("1.2.0/echo-agent").exists());
    let notice = host.notifications().get("install-failed").unwrap();
    assert!(notice.surface_in_inbox_setup);
    assert_eq!(notice.tone, NoticeTone::Error);
}

#[test]
fn services_refuse_what_the_manifest_does_not_ask_for() {
    let dir = tempfile::tempdir().unwrap();
    let module = module();
    let host = TestHost::new(module.manifest().id, dir.path())
        .with_capabilities([Capability::process(), Capability::Settings]);
    let agent = host.load(&module).unwrap().remove(0);
    serve_registry(&host);
    let ctx = host.context();

    let err = agent
        .install_or_update(
            &ctx,
            InstallRequest::InstallOrUpdate,
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            ModuleError::Http {
                error: HttpError::Denied { .. }
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("registry.example.com"), "{err}");
    assert!(host.http().requests().is_empty());

    assert!(ctx.process().login_shell_path().is_err());
    assert!(ctx.storage().data_dir().is_err());
    let token = host.environment().add_session(&[], &[("SECRET", "x")]);
    assert!(matches!(
        ctx.environment().agent_env(&token),
        Err(ModuleError::Denied { .. })
    ));
    assert!(ctx.notifications().clear("x").is_err());
}

#[test]
fn downloads_outside_the_module_storage_are_refused() {
    let (dir, host, _agent) = loaded();
    host.http().respond(BINARY_URL, HttpFixture::ok("x"));
    let ctx = host.context();
    let outside = dir.path().join("elsewhere/echo-agent");
    let err = ctx
        .http()
        .download_file(
            DownloadRequest::new(BINARY_URL, &outside),
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(matches!(err, HttpError::Denied { .. }), "{err:?}");
    assert!(!outside.exists());
}

#[test]
fn settings_render_from_the_schema_and_actions_refresh_it() {
    let (_dir, host, agent) = loaded();
    let ctx = host.context();
    host.process().stub(
        "echo-agent",
        ["--version"],
        ProcessOutput::ok(
            "1.2.0
",
        ),
    );

    let schema = agent.settings_schema(&ctx).unwrap();
    schema.validate().unwrap();
    assert_eq!(
        schema.session_options(&SettingsMap::new()),
        [("model".to_owned(), json!("echo-1"))]
            .into_iter()
            .collect::<SettingsMap>()
    );
    assert_eq!(
        agent
            .invoke_setting_action(&ctx, "redetect", &SettingsMap::new())
            .unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    assert!(matches!(
        agent.invoke_setting_action(&ctx, "nope", &SettingsMap::new()),
        Err(ModuleError::Unsupported { .. })
    ));
}

#[test]
fn signing_in_streams_events_and_keeps_the_key_out_of_debug_output() {
    let (_dir, host, agent) = loaded();
    let events = RecordingAuthEvents::new();
    let request = SignInRequest::new("api_key").with_secret_input("echo-123");
    assert!(!format!("{request:?}").contains("echo-123"));

    let status = agent
        .sign_in(&host.context(), request, &events, &CancelToken::new())
        .unwrap();
    assert!(status.is_signed_in());
    assert!(matches!(events.events()[0], AuthEvent::Status { .. }));
    assert_eq!(host.settings().save_count(), 1);
}

#[test]
fn browser_sign_in_shows_the_page_the_agent_opened_itself() {
    let (_dir, host, agent) = loaded();
    let events = RecordingAuthEvents::new();

    let status = agent
        .sign_in(
            &host.context(),
            SignInRequest::new("browser"),
            &events,
            &CancelToken::new(),
        )
        .unwrap();

    assert!(status.is_signed_in());
    // The agent opened the page, so Bruk only shows it rather than opening a second tab.
    assert_eq!(events.events(), [AuthEvent::already_opened_url(LOGIN_URL)]);
}

fn open(
    host: &TestHost,
    agent: &dyn AgentProvider,
    callbacks: Arc<RecordingSessionCallbacks>,
    mode: SandboxMode,
) -> Arc<dyn AgentSession> {
    host.process()
        .stub("echo-agent", ["--check"], ProcessOutput::ok(""));
    let token = host.environment().add_session(
        &[
            ("REGION", "eu"),
            ("npm_config_registry", "https://npm.example"),
        ],
        &[("ECHO_TOKEN", "tok")],
    );
    let request = SessionStartRequest::new("/tmp/work", mode, token).with_model("echo-1");
    agent
        .open_session(&host.context(), request, callbacks, &CancelToken::new())
        .unwrap()
}

#[test]
fn a_turn_streams_events_and_asks_before_editing() {
    let (_dir, host, agent) = loaded();
    let callbacks = Arc::new(RecordingSessionCallbacks::allowing_once());
    let session = open(
        &host,
        agent.as_ref(),
        callbacks.clone(),
        SandboxMode::FullAccess,
    );

    let outcome = session
        .prompt(PromptRequest::text("hello there"), &CancelToken::new())
        .unwrap();

    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    let usage = outcome.usage.unwrap();
    assert_eq!(usage.cost_micros, Some(20));
    assert!(usage.cost_is_estimate);
    assert_eq!(callbacks.message_text(), "hello there");
    assert_eq!(callbacks.thought_text(), "The user wants an echo.");
    assert_eq!(callbacks.permission_requests()[0].kind, ToolKind::Edit);
    let events = callbacks.events();
    assert!(events.contains(&AgentEvent::ToolCallUpdated(
        ToolCallUpdate::new("t1").with_status(ToolCallStatus::Completed)
    )));
    let boundary = events
        .iter()
        .position(|event| *event == AgentEvent::MessageBoundary)
        .unwrap();
    assert!(matches!(
        events[boundary - 1],
        AgentEvent::MessageChunk { .. }
    ));

    // The probe ran in the session's environment, with the session's secrets but not npm config.
    let spec = host.process().specs().pop().unwrap();
    assert!(matches!(spec.env_mode, ProcessEnvMode::Session(_)));
    let env = host.process().resolve_env(&spec).unwrap();
    assert_eq!(env.get("ECHO_TOKEN").map(String::as_str), Some("tok"));
    assert_eq!(env.get("REGION").map(String::as_str), Some("eu"));
    assert!(!env.contains_key("npm_config_registry"));
}

#[test]
fn a_refused_permission_fails_the_tool_call() {
    let (_dir, host, agent) = loaded();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &host,
        agent.as_ref(),
        callbacks.clone(),
        SandboxMode::ReadOnly,
    );
    session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    assert!(callbacks.events().contains(&AgentEvent::ToolCallUpdated(
        ToolCallUpdate::new("t1").with_status(ToolCallStatus::Failed)
    )));
}

#[test]
fn escalations_are_structured_and_mode_switches_are_refused_even_with_full_access() {
    let (_dir, host, agent) = loaded();
    let callbacks = Arc::new(RecordingSessionCallbacks::allowing_once());
    let session = open(
        &host,
        agent.as_ref(),
        callbacks.clone(),
        SandboxMode::FullAccess,
    );

    session
        .prompt(PromptRequest::text("/escalate"), &CancelToken::new())
        .unwrap();

    let requests = callbacks.permission_requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0].network_host.as_deref(),
        Some("registry.example.com")
    );
    assert!(!requests[0].escapes_sandbox);
    assert_eq!(requests[1].network_host, None);
    assert!(requests[1].escapes_sandbox);
    assert_eq!(requests[2].kind, ToolKind::SwitchMode);
    assert!(requests[2].kind.always_refused());

    // Full access allows the network request and the unsandboxed command once, but never lets
    // the agent switch itself into another mode.
    let events = callbacks.events();
    for (id, status) in [
        ("net", ToolCallStatus::Completed),
        ("make", ToolCallStatus::Completed),
        ("plan", ToolCallStatus::Failed),
    ] {
        assert!(
            events.contains(&AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new(id).with_status(status)
            )),
            "{id} should be {status:?}"
        );
    }
}

#[test]
fn cancel_from_another_thread_stops_a_running_turn() {
    let (_dir, host, agent) = loaded();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = open(
        &host,
        agent.as_ref(),
        callbacks.clone(),
        SandboxMode::WorkspaceWrite,
    );

    let turn = {
        let session = Arc::clone(&session);
        thread::spawn(move || session.prompt(PromptRequest::text("/wait"), &CancelToken::new()))
    };
    let started = Instant::now();
    callbacks
        .wait_for_event(
            |event| *event == AgentEvent::warning("waiting for Stop"),
            Duration::from_secs(10),
        )
        .expect("the turn never started");
    session.cancel().unwrap();

    let outcome = turn.join().unwrap().unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn cancelled_turns_and_unknown_programs_fail_cleanly() {
    let (_dir, host, _agent) = loaded();
    let ctx = host.context();
    let cancelled = CancelToken::new();
    cancelled.cancel();
    host.process()
        .stub_any_args("echo-agent", ProcessOutput::ok(""));
    assert_eq!(
        ctx.process()
            .run(ProcessSpec::new("echo-agent"), &cancelled),
        Err(ProcessError::Cancelled)
    );
    assert!(matches!(
        ctx.process()
            .run(ProcessSpec::new("not-installed"), &CancelToken::new()),
        Err(ProcessError::NotFound { .. })
    ));
    host.process().respond_with(|spec| {
        (spec.program_name() == "flaky").then(|| Ok(ProcessOutput::failed(3, "flaked")))
    });
    let output = ctx
        .process()
        .run(
            ProcessSpec::new("/usr/local/bin/flaky"),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(output.status.code, Some(3));
    assert_eq!(host.process().calls().len(), 3);
}

#[cfg(unix)]
#[test]
fn passthrough_runs_real_programs_in_the_session_environment() {
    let (_dir, host, _agent) = loaded();
    host.process().allow_passthrough("sh");
    let token = host
        .environment()
        .add_session(&[], &[("GREETING", "hi from the host")]);
    let ctx = host.context();

    let output = ctx
        .process()
        .run(
            ProcessSpec::new("/bin/sh")
                .with_args(["-c", "printf '%s' \"$GREETING\""])
                .with_env_mode(ProcessEnvMode::Session(token)),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout, "hi from the host");

    let err = ctx
        .process()
        .run(
            ProcessSpec::new("/bin/sh")
                // `exec`, so the timeout stops the sleep itself rather than a shell that leaves it
                // holding the output open.
                .with_args(["-c", "exec sleep 5"])
                .with_timeout_secs(0),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(matches!(err, ProcessError::TimedOut { .. }), "{err:?}");
}

#[cfg(unix)]
#[test]
fn piped_passthrough_talks_over_stdio_and_stops_on_cancel() {
    use std::io::{BufRead, BufReader, Write};

    let (_dir, host, _agent) = loaded();
    host.process().allow_passthrough("cat");
    let cancel = CancelToken::new();
    let child = host
        .context()
        .process()
        .spawn_piped(ProcessSpec::new("cat"), &cancel)
        .unwrap();

    let mut stdin = child.take_stdin().unwrap();
    let mut stdout = BufReader::new(child.take_stdout().unwrap());
    assert!(child.take_stdin().is_none());
    writeln!(stdin, "{{\"jsonrpc\":\"2.0\"}}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "{\"jsonrpc\":\"2.0\"}");
    assert!(child.try_wait().unwrap().is_none());

    cancel.cancel();
    let exit = child.wait().unwrap();
    assert!(!exit.success());
}

// ---- A module with a settings pane ----------------------------------------------------------

const STATUS_URL: &str = "https://api.example.com/v1/status";

/// A module that contributes nothing but a settings pane (`settings.pane`): where to post, and
/// which of Bruk's secrets to post with, picked rather than typed.
struct WebhookModule {
    /// Leave out the settings handler the manifest lists, to check the host notices.
    forget_handler: bool,
}

impl Module for WebhookModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.webhook"), "Webhook", "0.3.0")
            .with_description("Posts run results to a webhook.")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::network(["api.example.com"]))
            .with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        if self.forget_handler {
            None
        } else {
            Some(Arc::new(WebhookSettings))
        }
    }
}

struct WebhookSettings;

impl ModuleSettingsHandler for WebhookSettings {
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("endpoint", "Endpoint")
                .with_item(
                    Field::new("enabled", "Post results", FieldKind::Bool).with_default(false),
                )
                .with_item(
                    Field::new(
                        "token",
                        "Token",
                        FieldKind::SecretPicker {
                            placeholder: Some("Choose the webhook's token".to_owned()),
                        },
                    )
                    .with_required(true)
                    .with_visible_when(FieldCondition::equals("enabled", true)),
                )
                .with_item(
                    Field::new("retries", "Retries", FieldKind::integer(Some(0), Some(5)))
                        .with_default(1),
                )
                .with_item(
                    SettingAction::new("test", "Test Connection")
                        .with_visible_when(FieldCondition::is_set("token")),
                ),
        ))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        // Retrying only makes sense once results are posted at all.
        let enabled = values.get("enabled").and_then(|value| value.as_bool()) == Some(true);
        let retries = values
            .get("retries")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        Ok(if !enabled && retries > 1 {
            vec![FieldProblem::new(
                "retries",
                "can only be more than 1 while results are posted",
            )]
        } else {
            Vec::new()
        })
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if action_id != "test" {
            return Err(ModuleError::unsupported(format!(
                "the action `{action_id}`"
            )));
        }
        let reference = values
            .get("token")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ModuleError::invalid_input("pick a token first"))?;
        let token = ctx
            .secrets()
            .get_picked(reference)?
            .ok_or_else(|| ModuleError::invalid_input("the token was deleted: pick another"))?;
        ctx.http()
            .get(
                HttpRequest::get(STATUS_URL)
                    .with_header("Authorization", format!("Bearer {}", token.expose())),
                &CancelToken::new(),
            )?
            .error_for_status()?;
        Ok(SettingActionOutcome::Ok)
    }
}

#[test]
fn a_settings_pane_validates_and_its_action_reads_the_picked_secret() {
    let dir = tempfile::tempdir().unwrap();
    let module = WebhookModule {
        forget_handler: false,
    };
    let host = TestHost::for_module(&module, dir.path());
    assert!(host.load(&module).unwrap().is_empty());
    let pane = module.settings_handler().unwrap();
    let ctx = host.context();

    let schema = pane.settings_schema(&ctx).unwrap();
    schema.validate().unwrap();
    // The token is only required once results are posted.
    assert!(schema.check_values(&SettingsMap::new()).is_empty());
    let posting: SettingsMap = [("enabled".to_owned(), json!(true))].into_iter().collect();
    assert_eq!(schema.check_values(&posting)[0].field, "token");

    let retrying: SettingsMap = [("retries".to_owned(), json!(3))].into_iter().collect();
    let problems = pane
        .validate_settings(&ctx, &schema.resolve(&retrying))
        .unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].field, "retries");

    host.secrets().insert_picked("secret-7", "whk-0123456789");
    host.http()
        .respond(STATUS_URL, HttpFixture::json(&json!({ "ok": true })));
    let values: SettingsMap = [
        ("enabled".to_owned(), json!(true)),
        ("token".to_owned(), json!("secret-7")),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        pane.invoke_setting_action(&ctx, "test", &values).unwrap(),
        SettingActionOutcome::Ok
    );
    assert_eq!(host.http().requests().len(), 1);

    host.secrets().remove_picked("secret-7");
    assert!(matches!(
        pane.invoke_setting_action(&ctx, "test", &values),
        Err(ModuleError::InvalidInput { .. })
    ));
}

#[test]
fn a_listed_settings_pane_has_to_come_with_a_handler() {
    let dir = tempfile::tempdir().unwrap();
    let module = WebhookModule {
        forget_handler: true,
    };
    let host = TestHost::for_module(&module, dir.path());
    let Err(err) = host.load(&module) else {
        panic!("a module without the settings handler its manifest lists loaded");
    };
    assert!(err.to_string().contains("settings pane"), "{err}");
}

// ---- A module with definitions ---------------------------------------------------------------

/// A module that contributes nothing but definitions (`definitions`): an agent, a composite that
/// runs it, and a skill the agent uses, written as a repository would write them under
/// `.agents/bruk/`. A real module keeps them in files and reads them with `include_str!`.
struct ReviewKitModule {
    /// Return a workflow the manifest doesn't list, to check the host notices.
    extra_workflow: bool,
}

fn review_kit() -> DefinitionBundle {
    DefinitionBundle::new()
        .with_agent(
            "security-reviewer",
            "---\n\
             name: Security reviewer\n\
             description: Reviews a diff for security problems\n\
             provider: claude\n\
             skills: [threat-model]\n\
             ---\n\n\
             Review the diff for injection, secrets and unsafe defaults.\n",
        )
        .with_composite(
            "two-model-review",
            r#"id: two-model-review
meta: {bruk: {name: Two-model review}}
description: Review the diff for security problems
initial: review
states:
  review:
    meta: {bruk: {name: Security review}}
    invoke:
      id: security
      src: bruk.agent
      input: {agent: security-reviewer, prompt: Review the diff.}
      onDone: {target: done}
  done: {type: final}
"#,
        )
        .with_skill(
            "threat-model",
            "---\nname: Threat model\n---\n\nList what an attacker controls.\n",
        )
}

impl Module for ReviewKitModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.review-kit"),
            "Review Kit",
            "0.1.0",
        )
        .with_description("Agents and composites for reviewing changes.")
        .with_definitions(review_kit().manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        let bundle = review_kit();
        Some(if self.extra_workflow {
            bundle.with_workflow("deploy", "id: deploy\nname: Deploy\n")
        } else {
            bundle
        })
    }
}

#[test]
fn a_definitions_module_loads_with_what_its_manifest_lists() {
    let dir = tempfile::tempdir().unwrap();
    let module = ReviewKitModule {
        extra_workflow: false,
    };
    let host = TestHost::for_module(&module, dir.path());
    assert!(host.load(&module).unwrap().is_empty());
    // Definitions are data: the module needs no capability to contribute them.
    assert!(module.manifest().capabilities.is_empty());

    let bundle = module.definitions().unwrap();
    assert_eq!(bundle.len(), 3);
    let agents = bundle.of_kind(DefinitionKind::Agent);
    assert_eq!(agents[0].id, "security-reviewer");
    assert!(
        agents[0]
            .source
            .starts_with("---\nname: Security reviewer\n")
    );
    assert!(bundle.of_kind(DefinitionKind::Workflow).is_empty());
}

#[test]
fn the_host_refuses_definitions_the_manifest_does_not_list() {
    let dir = tempfile::tempdir().unwrap();
    let module = ReviewKitModule {
        extra_workflow: true,
    };
    let host = TestHost::for_module(&module, dir.path());
    let Err(err) = host.load(&module) else {
        panic!("a module returning a workflow its manifest doesn't list loaded");
    };
    assert_eq!(
        err.to_string(),
        "module `acme.review-kit` returns the workflow `deploy`, which its manifest doesn't list"
    );
}

// ---- A module with a workflow step type --------------------------------------------------------

/// A module that contributes one workflow step type (`step.type`): *Post update*, which posts a
/// message to a chat channel with the team's `chat` command, signed in with a token the project
/// keeps among its "Agent and steps" secrets.
struct ChatModule {
    /// Give the step's form a field that isn't one of its inputs, to check the host notices.
    stray_field: bool,
}

struct PostUpdate {
    stray_field: bool,
}

fn post_step_id() -> StepTypeId {
    StepTypeId::from_static("post")
}

impl WorkflowStepHandler for PostUpdate {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(post_step_id(), "Post update", "PU")
            .with_subtitle("Posts a message to a chat channel")
            .with_input(
                StepPort::text("channel", "Channel")
                    .with_required(true)
                    .with_description("Where to post, such as #builds"),
            )
            .with_input(StepPort::text("message", "Message").with_required(true))
            .with_input(StepPort::new("urgent", "Urgent", StepValueType::Bool))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let mut section = SettingsSection::new("post", "Post update")
            .with_item(
                Field::new("channel", "Channel", FieldKind::text())
                    .with_required(true)
                    .with_default(json!("#builds")),
            )
            .with_item(
                Field::new(
                    "message",
                    "Message",
                    FieldKind::Text {
                        placeholder: Some("{{ steps.plan.output }}".to_owned()),
                        multiline: true,
                    },
                )
                .with_required(true),
            )
            .with_item(Field::new("urgent", "Mention the channel", FieldKind::Bool));
        if self.stray_field {
            section = section.with_item(Field::new("colour", "Colour", FieldKind::text()));
        }
        Ok(SettingsSchema::new().with_section(section))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let channel = request.text_input("channel").unwrap_or("#builds");
        let message = request.text_input("message").unwrap_or_default();
        let mut args = vec![
            "post".to_owned(),
            "--channel".to_owned(),
            channel.to_owned(),
        ];
        if request.bool_input("urgent") == Some(true) {
            args.push("--here".to_owned());
        }
        log.info(&format!("Posting to {channel}"));
        // The project's CHAT_TOKEN reaches the command through the step's environment; the module
        // never holds it.
        let spec = ProcessSpec::new("chat")
            .with_args(args)
            .with_current_dir(request.working_dir.clone())
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
            .with_stdin_bytes(message.as_bytes().to_vec())
            .with_timeout_secs(60);
        let output = ctx.process().run(spec, cancel).map_err(|err| match err {
            ProcessError::Cancelled => ModuleError::Cancelled,
            other => ModuleError::from(other),
        })?;
        if !output.success() {
            log.error(output.stderr.trim());
            return Ok(StepExecOutcome::failed(format!(
                "Couldn't post to {channel}: {}",
                output.stderr.trim()
            )));
        }
        let id = output.stdout.trim().trim_start_matches("id=").to_owned();
        Ok(
            StepExecOutcome::succeeded(format!("Posted to {channel}"))
                .with_output("message_id", id),
        )
    }
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "0.1.0")
            .with_description("Workflow steps that post to the team's chat.")
            .with_capability(Capability::process())
            .with_step_type(post_step_id())
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(PostUpdate {
            stray_field: self.stray_field,
        })]
    }
}

#[test]
fn a_step_type_module_loads_and_its_form_fits_its_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let module = ChatModule { stray_field: false };
    let host = TestHost::for_module(&module, dir.path());
    assert!(host.load(&module).unwrap().is_empty());
    assert_eq!(
        step_type_uses(&module.manifest().id, &post_step_id()),
        "acme.chat/post"
    );

    let post = host.step_handlers(&module).unwrap().remove(0);
    let descriptor = post.descriptor();
    let schema = post.settings_schema(&host.context()).unwrap();
    descriptor.check_schema(&schema).unwrap();
    // What Bruk does with a step's `invoke.input` before the step runs.
    let with: SettingsMap = [
        ("message".to_owned(), json!("Plan ready")),
        ("urgent".to_owned(), json!("true")),
    ]
    .into_iter()
    .collect();
    let inputs = descriptor.prepare_inputs(&schema, &with).unwrap();
    assert_eq!(inputs["channel"], json!("#builds"));
    assert_eq!(inputs["urgent"], json!(true));
    let problems = descriptor
        .prepare_inputs(
            &schema,
            &[("channel".to_owned(), json!(" "))].into_iter().collect(),
        )
        .unwrap_err();
    let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(problems, ["channel is required", "message is required"]);
}

#[test]
fn a_step_runs_with_the_session_environment_and_reports_its_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let module = ChatModule { stray_field: false };
    let host = TestHost::for_module(&module, dir.path());
    let post = host.step_handlers(&module).unwrap().remove(0);
    let token = host
        .environment()
        .add_session(&[("TEAM", "core")], &[("CHAT_TOKEN", "xoxb-0123456789")]);
    host.process().stub(
        "chat",
        ["post", "--channel", "#builds", "--here"],
        ProcessOutput::ok("id=m-42\n"),
    );

    let request = StepExecRequest::new("notify", token.clone())
        .with_step_name("Tell the channel")
        .with_inputs(
            [
                ("channel".to_owned(), json!("#builds")),
                ("message".to_owned(), json!("Plan ready")),
                ("urgent".to_owned(), json!(true)),
            ]
            .into_iter()
            .collect(),
        )
        .with_working_dir(dir.path());
    let log = RecordingStepLog::new();
    let outcome = post
        .execute(&host.context(), request.clone(), &log, &CancelToken::new())
        .unwrap();

    assert!(outcome.is_success());
    assert_eq!(outcome.summary, "Posted to #builds");
    assert_eq!(outcome.outputs["message_id"], "m-42");
    assert_eq!(log.messages(), ["Posting to #builds"]);
    let spec = host.process().specs().remove(0);
    assert_eq!(spec.env_mode, ProcessEnvMode::Session(token.clone()));
    assert_eq!(spec.stdin_bytes.as_deref(), Some(&b"Plan ready"[..]));
    let env = host.process().resolve_env(&spec).unwrap();
    assert_eq!(
        env.get("CHAT_TOKEN").map(String::as_str),
        Some("xoxb-0123456789")
    );

    // A post the service refuses is a step that failed, not one that couldn't run.
    host.process().stub(
        "chat",
        ["post", "--channel", "#builds", "--here"],
        ProcessOutput::failed(1, "channel is archived\n"),
    );
    let log = RecordingStepLog::new();
    let failed = post
        .execute(&host.context(), request, &log, &CancelToken::new())
        .unwrap();
    assert_eq!(failed.status, StepStatus::Failed);
    assert_eq!(log.at(StepLogLevel::Error), ["channel is archived"]);
}

#[test]
fn the_host_refuses_a_step_form_with_a_field_that_is_not_an_input() {
    let dir = tempfile::tempdir().unwrap();
    let module = ChatModule { stray_field: true };
    let host = TestHost::for_module(&module, dir.path());
    let Err(err) = host.load(&module) else {
        panic!("a step type whose form edits something other than its inputs loaded");
    };
    assert_eq!(
        err.to_string(),
        "the form of step type `post` has the field `colour`, which isn't one of its inputs"
    );
}

// ---- A module with commands and window chrome ---------------------------------------------------

/// Adds a command palette entry with a shortcut, a Project menu item, a toolbar menu and a status
/// bar item, all running its two commands (`command`, `menu.item`, `toolbar.item`,
/// `statusbar.item`).
struct DeployModule {
    rolled_back: Arc<Mutex<Vec<u64>>>,
}

fn deploy_command(id: &'static str) -> factory_module_api::CommandId {
    factory_module_api::CommandId::from_static(id)
}

impl Module for DeployModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.deploy"),
            "Deploy Watch",
            "1.0.0",
        )
        .with_command(
            CommandContribution::new(deploy_command("sync"), "Sync Deploy Status")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
        )
        .with_command(
            CommandContribution::new(deploy_command("rollback"), "Roll Back Deploy")
                .with_when(When::has_selected_project()),
        )
        .with_menu_item(MenuItemContribution::new(
            ModuleMenu::Project,
            deploy_command("sync"),
        ))
        .with_toolbar_item(
            ToolbarItemContribution::menu(
                ToolbarItemId::from_static("deploys"),
                "Deploys",
                [
                    ToolbarMenuEntry::new(deploy_command("sync")),
                    ToolbarMenuEntry::new(deploy_command("rollback")).with_title("Roll Back"),
                ],
            )
            .with_when(When::parse(r#"view == "work_queue" || view == "workflow_run""#).unwrap()),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
                .with_command(deploy_command("sync")),
        )
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(DeployCommands {
            rolled_back: Arc::clone(&self.rolled_back),
        }))
    }
}

struct DeployCommands {
    rolled_back: Arc<Mutex<Vec<u64>>>,
}

impl CommandHandler for DeployCommands {
    fn run_command(
        &self,
        _ctx: &ModuleContext,
        request: CommandRequest,
        _cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        match request.command.as_str() {
            "sync" => Ok(CommandOutcome::done().with_message("3 environments up to date.")),
            "rollback" => {
                let project = request
                    .context
                    .project
                    .ok_or_else(|| ModuleError::invalid_input("no project is selected"))?;
                self.rolled_back.lock().unwrap().push(project.id);
                Ok(CommandOutcome::done().with_message(format!("Rolled {} back.", project.name)))
            }
            other => Err(ModuleError::unsupported(format!("the command `{other}`"))),
        }
    }
}

#[test]
fn a_commands_module_loads_and_runs_its_commands_with_the_window_context() {
    let dir = tempfile::tempdir().unwrap();
    let module = DeployModule {
        rolled_back: Arc::default(),
    };
    let host = TestHost::for_module(&module, dir.path());
    host.load(&module).unwrap();
    let manifest = module.manifest();
    assert!(manifest.contributions.has_chrome());
    assert_eq!(
        manifest.contributions.menu_items[0].menu,
        ModuleMenu::Project
    );

    // Where the toolbar menu and the rollback apply.
    let queue = CommandContext::new(View::WorkQueue)
        .with_projects(true)
        .with_project(ProjectRef::new(7, "api"));
    let inbox = CommandContext::new(View::Inbox).with_projects(true);
    let toolbar_when = manifest.contributions.toolbar_items[0]
        .when
        .as_ref()
        .unwrap();
    assert!(toolbar_when.matches(&queue));
    assert!(!toolbar_when.matches(&inbox));
    let rollback = manifest.contributions.command("rollback").unwrap();
    assert!(rollback.applies(&queue));
    assert!(!rollback.applies(&inbox));

    let handler = host.command_handler(&module).unwrap().unwrap();
    let outcome = handler
        .run_command(
            &host.context(),
            CommandRequest::new(deploy_command("rollback"), CommandSource::Toolbar, queue),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(outcome.message.as_deref(), Some("Rolled api back."));
    assert_eq!(*module.rolled_back.lock().unwrap(), [7]);
}

#[test]
fn listed_commands_have_to_come_with_a_handler() {
    struct Forgetful;
    impl Module for Forgetful {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.forgetful"), "Forgetful", "1")
                .with_command(CommandContribution::new(deploy_command("sync"), "Sync"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::for_module(&Forgetful, dir.path());
    let Err(err) = host.load(&Forgetful) else {
        panic!("a module without its command handler loaded");
    };
    assert!(
        err.to_string()
            .contains("lists commands but doesn't return a command handler"),
        "{err}"
    );
    assert!(host.command_handler(&Forgetful).is_err());
}
