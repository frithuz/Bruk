//! Exercise setup through the same host surface as Settings › Providers.
use std::sync::atomic::{AtomicBool, Ordering};

use factory_module_api::{
    AgentProviderId, ProgressReport, ProgressSink,
    agent::{
        AccountMethod, AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind,
        AuthStatus, DownloadPreview, InstallRequest, InstallStatus, LoginOwnership,
        SessionStartRequest, SignInRequest,
    },
    settings::{Notice, NoticeTone, SelectChoice, SettingAction, SettingActionOutcome},
};
use factory_modules::packages::AccessError;

use super::*;

const ID: &str = "acme.agent";
const AGENT: &str = "pilot";
const LOGIN: &str = "https://example.test/login";
const INVALID_KEY: &str = "invalid-token-0123456789";
const ACCOUNT: &str = "test:module:acme.agent:key";

pub(super) struct Kit(pub(super) &'static str);

impl Module for Kit {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(ID), "Pilot tools", self.0)
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::Settings)
            .with_capability(Capability::Notifications)
            .with_capability(Capability::Secrets)
            .with_agent_provider(AgentProviderId::from_static(AGENT))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        ctx.secrets()
            .set("installer", "Installer", &SecretString::new(OWNED))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(Pilot {
            version: self.0,
            ..Pilot::default()
        })]
    }
}

#[derive(Default)]
struct Pilot {
    version: &'static str,
    slow_check: AtomicBool,
    resume: CancelToken,
    shared: AtomicBool,
}

fn installed(ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
    let values = ctx.settings().load(SettingsScope::Global)?;
    Ok(match values.get("installed") {
        Some(value) => serde_json::from_value(value.clone()).unwrap(),
        None => InstallStatus::NotInstalled {
            download_preview: Some(DownloadPreview::new(
                "Pilot",
                "2.0",
                "https://example.test/pilot",
            )),
        },
    })
}

fn save(ctx: &ModuleContext, status: InstallStatus) -> Result<InstallStatus, ModuleError> {
    let mut values = ctx.settings().load(SettingsScope::Global)?;
    values.insert("installed".into(), json!(status));
    ctx.settings().save(SettingsScope::Global, &values)?;
    Ok(status)
}

// The entire fake CLI installation, including its machine login, lives in a temporary directory.
fn machine_login(ctx: &ModuleContext) -> Result<PathBuf, ModuleError> {
    assert!(ctx.host().provider_logins.allows_shared());
    Ok(ctx.process().login_shell_path()?[0].join("login"))
}

impl Pilot {
    fn auth(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        let shared = self.shared.load(Ordering::SeqCst);
        if shared || ctx.secrets().get("key")?.is_some() {
            return Ok(AuthStatus::SignedIn {
                method_id: Some(if shared { "cli" } else { "key" }.into()),
                account_label: Some(format!("My account {OWNED}")),
                plan: None,
                shared_machine_wide: shared,
                linked_login: false,
            });
        }
        let mut methods = vec![
            AuthMethod::new("key", "API key", AuthMethodKind::ApiKey),
            AuthMethod::new("device", "Device", AuthMethodKind::DeviceCode),
        ];
        if ctx.host().provider_logins.allows_shared() {
            methods.push(AuthMethod::new(
                "cli",
                "Use CLI login",
                AuthMethodKind::Other,
            ));
        }
        Ok(AuthStatus::signed_out(methods))
    }
}

impl AgentProvider for Pilot {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(
            AgentProviderId::from_static(AGENT),
            format!("Pilot {}", self.version),
            "Pi",
        )
        .with_capabilities(
            AgentCapabilities::new()
                .with_sign_out(true)
                .with_version_pinning(true)
                .with_rollback(true),
        )
        .with_account_method(AccountMethod::new("key", LoginOwnership::Managed, true))
        .with_account_method(AccountMethod::new("device", LoginOwnership::Managed, true))
        .with_account_method(AccountMethod::new("cli", LoginOwnership::Shared, false))
        .with_removal_note("Removing Pilot deletes its saved API key.")
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let title = format!("Defaults ({:?})", ctx.host().provider_logins);
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("defaults", title)
                .with_item(
                    Field::new(
                        "model",
                        "Model",
                        FieldKind::choice([SelectChoice::new("basic", "Basic")]),
                    )
                    .with_default("basic")
                    .with_session_option_key("model"),
                )
                .with_item(SettingAction::new("discover", "Discover models"))
                .with_item(SettingAction::new("resume", "Resume check")),
        ))
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        match action {
            "discover" => {
                assert_eq!(values["model"], "basic");
                assert_eq!(ctx.settings().load(PROJECT)?["model"], "basic");
                self.slow_check.store(true, Ordering::SeqCst);
                Ok(SettingActionOutcome::RefreshStatus)
            }
            "resume" => {
                self.resume.cancel();
                Ok(SettingActionOutcome::Ok)
            }
            _ => unreachable!(),
        }
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let status = AgentStatus::new(installed(ctx)?, self.auth(ctx)?).with_warning(Notice::new(
            "warning",
            NoticeTone::Warning,
            "Check",
            format!("Token {OWNED}"),
        ));
        if self.slow_check.swap(false, Ordering::SeqCst) {
            ctx.notifications().notify(Notification::new(
                "checking",
                "Pilot",
                "Checking models",
            ))?;
            assert!(self.resume.wait_timeout(WAIT * 2));
            return Ok(status.with_model(SelectChoice::new("obsolete", "Old")));
        }
        if status.install.usable_version().is_none() {
            return Ok(status);
        }
        let command = ProcessSpec::new(env::current_exe().unwrap())
            .with_arg("--fake-agent-model")
            .with_timeout_secs(5);
        let output = ctx.process().run(command, &CancelToken::new())?;
        if !output.success() {
            return Err(ModuleError::other(format!(
                "Model discovery failed: {:?}",
                output.status
            )));
        }
        Ok(status
            .with_model(SelectChoice::new(output.stdout.trim(), "Fast"))
            .with_effort(SelectChoice::new("high", "High")))
    }

    fn install_or_update(
        &self,
        ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        let mut current = installed(ctx)?;
        let version = match request {
            InstallRequest::CheckForUpdate => {
                let InstallStatus::Installed {
                    available_update, ..
                } = &mut current
                else {
                    unreachable!()
                };
                *available_update = Some("2.0".into());
                return Ok(current);
            }
            InstallRequest::InstallOrUpdate => {
                if matches!(
                    current,
                    InstallStatus::Installed {
                        pinned_version: Some(_),
                        ..
                    }
                ) {
                    return Ok(current);
                }
                "2.0".into()
            }
            InstallRequest::InstallVersion { version } => version,
            _ => unreachable!(),
        };
        progress.report(ProgressReport::steps(format!("Fetching {OWNED}"), 1, 2));
        if version == "wait" {
            assert!(cancel.wait_timeout(WAIT));
            return Err(ModuleError::Cancelled);
        }
        if version == "broken" {
            return Ok(InstallStatus::Error {
                message: format!("Download failed {OWNED}"),
                retryable: true,
                installed_version: current.usable_version().map(str::to_owned),
            });
        }
        progress.report(ProgressReport::steps("Installed", 2, 2));
        save(
            ctx,
            InstallStatus::Installed {
                version,
                rollback_version: current.usable_version().map(str::to_owned),
                available_update: None,
                pinned_version: None,
                detail: None,
            },
        )
    }

    fn pin_version(
        &self,
        ctx: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        let mut current = installed(ctx)?;
        let InstallStatus::Installed { pinned_version, .. } = &mut current else {
            unreachable!()
        };
        *pinned_version = version;
        save(ctx, current)
    }

    fn rollback_version(&self, ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        let InstallStatus::Installed {
            rollback_version: Some(old),
            ..
        } = installed(ctx)?
        else {
            unreachable!()
        };
        save(ctx, InstallStatus::installed(old))
    }

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        match request.method_id.as_str() {
            "device" => {
                events.emit(AuthEvent::open_url(LOGIN));
                events.emit(AuthEvent::Status {
                    message: format!("Waiting {OWNED}"),
                });
                events.emit(AuthEvent::DeviceCode {
                    code: "ABCD".into(),
                    verification_url: LOGIN.into(),
                });
                assert!(cancel.wait_timeout(WAIT));
                return Err(AgentError::Cancelled.into());
            }
            "key" => {
                let key = request.secret_input.unwrap();
                events.emit(AuthEvent::Status {
                    message: format!("Verifying {}", key.expose()),
                });
                if key.expose() != PICKED {
                    return Err(ModuleError::denied(format!("Invalid key {}", key.expose())));
                }
                ctx.secrets().set("key", "API key", &key)?;
            }
            "cli" if ctx.host().provider_logins.allows_shared() => {
                assert!(machine_login(ctx)?.is_file());
                self.shared.store(true, Ordering::SeqCst);
            }
            _ => return Err(ModuleError::denied("No shared login")),
        }
        self.auth(ctx)
    }

    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        if self.shared.swap(false, Ordering::SeqCst) {
            // Calling logout on a shared CLI would remove the user's actual login.
            fs::remove_file(machine_login(ctx)?).unwrap();
        }
        self.forget_secrets(ctx)?;
        Ok(AuthStatus::needs_sign_in(
            format!("Key cleared {OWNED}"),
            self.auth(ctx)?.methods().to_vec(),
        ))
    }

    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.shared.store(false, Ordering::SeqCst);
        ctx.secrets().delete("key")
    }

    fn open_session(
        &self,
        _: &ModuleContext,
        _: SessionStartRequest,
        _: Arc<dyn AgentSessionCallbacks>,
        _: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        unreachable!()
    }
}

fn installation(host: &ModuleHost) {
    let version = |v: &str| InstallRequest::InstallVersion { version: v.into() };
    let cancel = CancelToken::new();
    let id = ModuleId::from_static(ID);
    // The handler won't finish until a live progress callback cancels it.
    let stopped = host.install_or_update(
        AGENT,
        version("wait"),
        &|report: ProgressReport| {
            assert_eq!(report.fraction(), Some(0.5));
            assert_redacted(&report.phase);
            if host.is_native(ID) {
                assert!(matches!(
                    host.set_package_enabled(&id, false),
                    Err(AccessError::Busy(_))
                ));
            } else {
                assert!(matches!(
                    host.set_module_enabled(ID, false),
                    Err(HostError::ModuleBusy { .. })
                ));
            }
            cancel.cancel();
        },
        &cancel,
    );
    assert_eq!(stopped, Err(HostError::Module(ModuleError::Cancelled)));
    assert!(cancel.is_cancelled());
    assert!(matches!(
        host.status(AGENT).unwrap().install,
        InstallStatus::NotInstalled {
            download_preview: Some(_)
        }
    ));

    let reports = Mutex::new(Vec::new());
    let run = |request| {
        host.install_or_update(
            AGENT,
            request,
            &|report| reports.lock().unwrap().push(report),
            &CancelToken::new(),
        )
        .unwrap()
    };
    assert_eq!(run(version("1.0")), InstallStatus::installed("1.0"));
    {
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 2);
        assert!(reports[0].phase.starts_with("Fetching "));
        assert_redacted(&reports[0].phase);
        assert_eq!(reports[1], ProgressReport::steps("Installed", 2, 2));
    }
    let failed = run(version("broken"));
    assert_eq!(failed.usable_version(), Some("1.0"));
    assert!(matches!(
        failed,
        InstallStatus::Error {
            retryable: true,
            ..
        }
    ));
    assert_redacted(&format!("{failed:?}"));
    assert!(matches!(run(InstallRequest::CheckForUpdate),
        InstallStatus::Installed { available_update: Some(v), .. } if v == "2.0"));
    let pinned = host.pin_version(AGENT, Some("1.0".into())).unwrap();
    assert!(
        matches!(&pinned, InstallStatus::Installed { pinned_version: Some(v), .. } if v == "1.0")
    );
    assert_eq!(run(InstallRequest::InstallOrUpdate), pinned);
    assert_eq!(
        host.pin_version(AGENT, None).unwrap(),
        InstallStatus::installed("1.0")
    );
    let updated = run(InstallRequest::InstallOrUpdate);
    assert_eq!(updated.usable_version(), Some("2.0"));
    assert!(
        matches!(updated, InstallStatus::Installed { rollback_version: Some(v), .. } if v == "1.0")
    );
    assert_eq!(host.module_for_agent(AGENT).unwrap().manifest.version, "4");
    assert_eq!(
        host.rollback_version(AGENT).unwrap(),
        InstallStatus::installed("1.0")
    );
}

struct Checking(mpsc::Sender<()>);

impl NotificationSink for Checking {
    fn show(&self, _: &ModuleId, _: &Notification) {
        self.0.send(()).unwrap();
    }
}

fn discovery(host: &ModuleHost, values: &SettingsMap) -> AgentStatus {
    host.save_settings(AGENT, PROJECT, values).unwrap();
    assert!(matches!(
        host.save_settings(
            AGENT,
            PROJECT,
            &SettingsMap::from([("model".into(), json!("bad"))])
        ),
        Err(HostError::InvalidSettings(_))
    ));
    assert_eq!(
        host.invoke_setting_action(AGENT, "discover", values),
        Ok(SettingActionOutcome::RefreshStatus)
    );
    let (checking, started) = mpsc::channel();
    host.set_notification_sink(Some(Arc::new(Checking(checking))));
    let (old, stale) = mpsc::channel();
    host.refresh_status(AGENT, move |result| old.send(result).unwrap())
        .unwrap();
    started.recv_timeout(WAIT).unwrap();
    let (send, latest) = mpsc::channel();
    host.refresh_status(AGENT, move |result| send.send(result).unwrap())
        .unwrap();
    let status = latest.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(
        status.available_models,
        [SelectChoice::new("acme/fast", "Fast")]
    );
    assert_eq!(
        status.available_efforts,
        [SelectChoice::new("high", "High")]
    );
    assert_eq!(status.warnings.len(), 1);
    assert_redacted(&format!("{status:?}"));
    host.invoke_setting_action(AGENT, "resume", values).unwrap();
    // The older callback drops its sender without publishing, even in the model cache.
    assert_eq!(
        stale.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(host.offered_models(AGENT), status.available_models);
    status
}

fn device_login(host: &ModuleHost) {
    let (opened, browser) = mpsc::channel();
    host.set_browser_opener(Some(Arc::new(move |url: &str| {
        opened.send(url.to_owned()).unwrap();
        Ok(())
    })));
    let device = SignInRequest::new("device");
    let result = host.sign_in(
        AGENT,
        device.clone(),
        &|event| {
            if matches!(event, AuthEvent::DeviceCode { .. }) {
                let progress = host.sign_in_progress(AGENT).unwrap();
                assert_eq!(progress.url(), Some((LOGIN, true)));
                assert_eq!(progress.device_code(), Some(("ABCD", LOGIN)));
                assert!(progress.message().unwrap().starts_with("Waiting "));
                assert_redacted(&format!("{progress:?}"));
                assert!(matches!(
                    host.sign_in(AGENT, device.clone(), &|_| {}, &CancelToken::new()),
                    Err(HostError::SignInInProgress(_))
                ));
                assert!(host.cancel_sign_in(AGENT));
            }
        },
        &CancelToken::new(),
    );
    assert_eq!(browser.try_recv().unwrap(), LOGIN);
    assert_eq!(result, Err(HostError::Agent(AgentError::Cancelled)));
    assert!(!host.is_signing_in(AGENT));
    assert_eq!(
        host.sign_in(
            AGENT,
            device.with_timeout_secs(1),
            &|_| {},
            &CancelToken::new()
        ),
        Err(HostError::Agent(AgentError::Timeout {
            after_secs: Some(1)
        }))
    );
    assert!(!host.is_signing_in(AGENT));
}

fn credentials(host: &ModuleHost, store: &MemoryStore, policy: ProviderLogins) {
    let sign_in = |request| {
        host.sign_in(
            AGENT,
            request,
            &|event| {
                let text = format!("{event:?}");
                assert_redacted(&text);
                assert!(!text.contains(INVALID_KEY));
            },
            &CancelToken::new(),
        )
    };
    let key = |value| SignInRequest::new("key").with_secret_input(SecretString::new(value));
    let error = sign_in(key(INVALID_KEY)).unwrap_err();
    assert!(matches!(
        error,
        HostError::Module(ModuleError::Denied { .. })
    ));
    assert!(!error.to_string().contains("invalid-token"));
    assert!(store.get(ACCOUNT).unwrap().is_none());
    let signed_in = sign_in(key(PICKED)).unwrap();
    assert!(signed_in.is_signed_in());
    assert_redacted(&format!("{signed_in:?}"));
    assert!(host.status(AGENT).unwrap().is_ready());
    assert!(store.get(ACCOUNT).unwrap().is_some());
    let second = "pilot:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert!(host.status(second).unwrap().auth.is_signed_out());
    host.sign_in(second, key(PICKED), &|_| {}, &CancelToken::new())
        .unwrap();
    assert!(host.status(second).unwrap().auth.is_signed_in());
    host.forget_secrets(second).unwrap();
    assert!(host.status(second).unwrap().auth.is_signed_out());
    assert!(
        host.sign_in(second, key(PICKED), &|_| {}, &CancelToken::new())
            .is_err()
    );
    assert!(host.status(AGENT).unwrap().is_ready());
    let signed_out = host.sign_out(AGENT).unwrap();
    assert!(signed_out.is_signed_out());
    assert_redacted(signed_out.reason().unwrap());
    assert!(store.get(ACCOUNT).unwrap().is_none());

    sign_in(key(PICKED)).unwrap();
    let cli = sign_in(SignInRequest::new("cli"));
    if policy.allows_shared() {
        assert!(matches!(
            cli,
            Ok(AuthStatus::SignedIn {
                shared_machine_wide: true,
                ..
            })
        ));
    } else {
        assert!(matches!(
            cli,
            Err(HostError::Module(ModuleError::Denied { .. }))
        ));
    }
    assert!(store.get(ACCOUNT).unwrap().is_some());
    host.forget_secrets(AGENT).unwrap();
    assert!(store.get(ACCOUNT).unwrap().is_none());
    assert!(
        store
            .get("test:module:acme.agent:installer")
            .unwrap()
            .is_some()
    );
    let after = host.status(AGENT).unwrap();
    assert!(after.auth.is_signed_out());
    assert_eq!(after.install, InstallStatus::installed("1.0"));
}

fn exercise(policy: ProviderLogins, remote: bool) -> (SettingsSchema, AgentStatus) {
    let temp = tempfile::tempdir().unwrap();
    let launch =
        Launch::isolated_dev(temp.path(), policy.allows_shared().then_some("test")).unwrap();
    let profile = launch.profile().unwrap();
    let modules = profile.home().modules_dir();
    let config = ModuleHostConfig::for_profile(profile).unwrap();
    let config = if policy == ProviderLogins::Isolated {
        config.isolated()
    } else {
        config
    };
    let store = Arc::new(MemoryStore::new());
    let login = temp.path().join("login");
    fs::write(&login, "other-app-login").unwrap();
    let kit = Kit("4");
    let id = kit.manifest().id;
    let host = Arc::new(ModuleHost::start(
        config
            .with_secret_store(store.clone(), "test")
            .with_tool_path([temp.path().to_owned()]),
        if remote {
            vec![]
        } else {
            vec![Arc::new(Kit("4"))]
        },
    ));
    if remote {
        install(&host, &modules, "agents-peer", &kit);
        assert!(host.agents().is_empty());
        start_peer(&host);
    }
    assert_eq!(host.agents().len(), 1);
    assert_eq!(
        host.agent(AGENT).unwrap().descriptor,
        kit.agent_providers()[0].descriptor()
    );
    let schema = host.settings_schema(AGENT).unwrap();
    assert_eq!(schema.sections[0].title, format!("Defaults ({policy:?})"));
    assert_eq!(
        host.offered_models(AGENT),
        [SelectChoice::new("basic", "Basic")]
    );
    installation(&host);
    let settings = schema.defaults();
    let status = discovery(&host, &settings);
    assert_eq!(
        status
            .auth
            .methods()
            .iter()
            .any(|method| method.id == "cli"),
        policy.allows_shared()
    );
    device_login(&host);
    credentials(&host, &store, policy);

    if remote {
        if policy == ProviderLogins::Shared {
            // Replacing the module must change its descriptor without updating the agent.
            let source = temp.path().join("update");
            write_peer(&source, "agents-update", &Kit("5").manifest());
            host.replace_package(&id, &source, &CancelToken::new())
                .unwrap();
            assert!(!host.provides(AGENT));
            start_peer(&host);
            assert_eq!(host.agent(AGENT).unwrap().descriptor.name, "Pilot 5");
            assert_eq!(
                host.offered_models(AGENT),
                [SelectChoice::new("basic", "Basic")]
            );
            assert_eq!(host.settings(AGENT, PROJECT).unwrap(), settings);
            assert_eq!(
                host.status(AGENT).unwrap().install,
                InstallStatus::installed("1.0")
            );
        }
        host.set_package_enabled(&id, false).unwrap();
    } else {
        host.set_module_enabled(ID, false).unwrap();
    }
    assert!(host.agents().is_empty());
    assert!(host.offered_models(AGENT).is_empty());
    assert!(matches!(
        host.status(AGENT),
        Err(HostError::ModuleOff { .. })
    ));
    if remote {
        host.uninstall_package(&id).unwrap();
        host.rescan_native(|| {});
        assert!(host.module_for_agent(AGENT).is_none());
    }
    host.shutdown();
    assert_eq!(fs::read_to_string(login).unwrap(), "other-app-login");
    (schema, status)
}

pub(super) fn parity(policy: ProviderLogins) {
    assert_eq!(exercise(policy, false), exercise(policy, true));
}
