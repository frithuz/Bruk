//! Run the same module in-process and over the SDK's real stdio transport.
mod agents;
mod artifacts;
mod definitions;
mod github;
mod issues;
mod logs;
mod process;
mod sessions;
mod steps;
mod vault;
mod views;
mod window;

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use factory_config::profile::Launch;
use factory_module_api::{
    CancelToken, Capability, HostInfo, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, ModuleSettingsHandler, NoProgress, ProviderLogins, ViewId,
    commands::RunState,
    secret::SecretString,
    services::{
        ActionTarget, DiffFile, DiffSnapshot, DownloadRequest, HttpError, HttpRequest,
        Notification, NotificationAction, ProcessError, ProcessSpec, ProjectSnapshot, RunSnapshot,
        SettingsScope, StepOutput, StepOutputEntry, StepSnapshot, StepState, StorageError,
    },
    settings::{Field, FieldKind, FieldProblem, SettingsMap, SettingsSchema, SettingsSection},
    testing::MemoryWorkspace,
    views::{ViewContribution, ViewDocument, ViewProvider, ViewRequest},
};
use factory_modules::{
    HostError, ModuleHost, ModuleHostConfig, NotificationSink, PickedSecrets, SettingsBackend,
    SetupItem, SqliteSettings, ViewRefreshSink, packages::EXTERNAL_DIR,
};
use factory_secrets::{MemoryStore, SecretStore};
use serde_json::json;

const MODULE: &str = "acme.services";
const OWNED: &str = "owned-token-0123456789";
const PICKED: &str = "picked-key-9876543210";
const PROJECT: SettingsScope = SettingsScope::Project(7);
const WAIT: Duration = Duration::from_secs(5);
const VERIFICATION: &[&str] = &[factory_module_protocol::VERIFY];

fn main() {
    match env::args().nth(1).as_deref() {
        Some("--fake-child") => return process::fake_child(),
        Some("--fake-agent-model") => return println!("acme/fast"),
        _ => {}
    }
    let executable = PathBuf::from(env::args_os().next().unwrap());
    match executable.file_stem().unwrap().to_str().unwrap() {
        "vault-peer" => {
            eprintln!("wire-only {PICKED}");
            return factory_module_sdk::run_with_features(
                vault::Probe::default(),
                vault::FEATURES,
                vault::FEATURES,
            )
            .unwrap();
        }
        "services-peer" => {
            eprintln!("wire-only {PICKED}");
            return factory_module_sdk::run(Services).unwrap();
        }
        "logs-peer" => {
            return factory_module_sdk::run_with_features(
                logs::Probe,
                logs::FEATURES,
                logs::FEATURES,
            )
            .unwrap();
        }
        "artifacts-peer" => {
            return factory_module_sdk::run_with_features(
                artifacts::Probe,
                artifacts::FEATURES,
                artifacts::FEATURES,
            )
            .unwrap();
        }
        "agents-peer" => return factory_module_sdk::run(agents::Kit("4")).unwrap(),
        "agents-update" => return factory_module_sdk::run(agents::Kit("5")).unwrap(),
        "definitions-peer" => return factory_module_sdk::run(definitions::Kit).unwrap(),
        "github-peer" => return factory_module_sdk::run(github::External::default()).unwrap(),
        "gh" => return github::fake_gh(&executable),
        "issues-peer" => {
            return factory_module_sdk::run_with_features(
                issues::Kit::default(),
                VERIFICATION,
                &[],
            )
            .unwrap();
        }
        "process-peer" => return factory_module_sdk::run(process::Probe).unwrap(),
        "sessions-peer" => return factory_module_sdk::run(sessions::Kit).unwrap(),
        "steps-peer" => {
            return factory_module_sdk::run_with_features(steps::Kit, VERIFICATION, &[]).unwrap();
        }
        "views-peer" => return factory_module_sdk::run(views::Probe).unwrap(),
        "window-peer" => return factory_module_sdk::run(window::Probe).unwrap(),
        "limited-peer" => return factory_module_sdk::run(Limited).unwrap(),
        _ => {}
    }
    // Give each independent agent and cleanup case its own nextest process. If
    // the temp dir is on another filesystem, installing a peer copies it. A
    // concurrent fork in the same process can inherit the writer (ETXTBSY).
    let tests: &[(&str, fn())] = &[
        ("native_service_parity", service_parity),
        ("native_secret_provider_parity", vault::parity),
        ("native_artifact_parity", artifacts::parity),
        ("native_workflow_logs", logs::parity),
        ("native_agent_parity::isolated", || {
            agents::parity(ProviderLogins::Isolated)
        }),
        ("native_agent_parity::private", || {
            agents::parity(ProviderLogins::Private)
        }),
        ("native_agent_parity::shared", || {
            agents::parity(ProviderLogins::Shared)
        }),
        ("native_definition_parity", definitions::parity),
        ("native_github_parity", github::parity),
        ("native_issue_parity", issues::parity),
        ("native_session_parity", sessions::parity),
        ("native_step_parity", steps::parity),
        ("native_view_parity", views::parity),
        ("native_window_parity", window::parity),
        ("native_process_parity", process::parity),
        #[cfg(unix)]
        ("native_process_cleanup::drop", || {
            process::check_cleanup("drop")
        }),
        #[cfg(unix)]
        ("native_process_cleanup::crash", || {
            process::check_cleanup("crash")
        }),
        #[cfg(unix)]
        ("native_process_cleanup::quit", || {
            process::check_cleanup("quit")
        }),
    ];
    if env::args().any(|arg| arg == "--ignored") {
        return;
    }
    if env::args().any(|arg| arg == "--list") {
        for (name, _) in tests {
            println!("{name}: test");
        }
        return;
    }
    let filter = env::args().skip(1).find(|arg| !arg.starts_with('-'));
    for (name, run) in tests {
        if filter.as_ref().is_none_or(|filter| name.contains(filter)) {
            run();
        }
    }
}

fn service_parity() {
    log::set_logger(&LOGS).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    for profile in [None, Some("named")] {
        let direct = exercise(profile, false);
        let remote = exercise(profile, true);
        assert_eq!(remote, direct);
    }
    limited_access();
}

fn install(host: &ModuleHost, root: &Path, peer: &str, module: &dyn Module) {
    let manifest = module.manifest();
    let dir = root.join(EXTERNAL_DIR).join(manifest.id.as_str());
    write_peer(&dir, peer, &manifest);
    host.approve_package(&host.review_package(&manifest.id).unwrap())
        .unwrap();
}

fn install_test_binary(destination: &Path) {
    let binary = env::current_exe().unwrap();
    // On macOS, launching a hard link while other tests link and unlink
    // the same executable can kill the process before main. Give each peer
    // its own file (a copy-on-write clone on APFS).
    if cfg!(target_os = "macos") || fs::hard_link(&binary, destination).is_err() {
        fs::copy(binary, destination).unwrap();
    }
}

fn write_peer(dir: &Path, peer: &str, manifest: &ModuleManifest) {
    fs::create_dir_all(dir).unwrap();
    install_test_binary(&dir.join(peer));
    let declaration = json!({
        "entrypoint": peer,
        "protocol": factory_module_protocol::PROTOCOL,
        "features": match peer {
            "vault-peer" => vault::FEATURES,
            "artifacts-peer" => artifacts::FEATURES,
            "logs-peer" => logs::FEATURES,
            "issues-peer" | "steps-peer" => VERIFICATION,
            _ => &[],
        },
        "required_features": match peer {
            "vault-peer" => vault::FEATURES,
            "artifacts-peer" => artifacts::FEATURES,
            "logs-peer" => logs::FEATURES,
            _ => &[],
        },
        "manifest": manifest,
    });
    fs::write(dir.join("module.json"), declaration.to_string()).unwrap();
}

fn start_peer(host: &Arc<ModuleHost>) -> mpsc::Receiver<()> {
    let (send, changed) = mpsc::channel();
    host.rescan_native(move || {
        let _ = send.send(());
    });
    changed.recv_timeout(WAIT).unwrap();
    changed.recv_timeout(WAIT).unwrap();
    assert!(
        host.native_packages()[0].running,
        "{:?}",
        host.native_packages()
    );
    changed
}

struct Services;

impl Module for Services {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(MODULE), "Services", "1")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Storage)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Notifications)
            .with_capability(Capability::WorkspaceRead)
            .with_settings_pane()
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        assert_eq!(ctx.module_id().as_str(), MODULE);
        let storage = ctx.storage();
        let data = storage.data_dir()?;
        let cache = storage.cache_dir()?;
        let tmp = storage.create_temp_dir("download-")?;
        assert!(matches!(
            storage.create_temp_dir("../escape"),
            Err(StorageError::InvalidPath { .. })
        ));
        ctx.settings().save(
            PROJECT,
            &SettingsMap::from([("pick".into(), json!("project"))]),
        )?;
        ctx.settings().save(
            SettingsScope::Global,
            &SettingsMap::from([
                ("host".into(), json!(ctx.host())),
                ("folders".into(), json!([data, cache, tmp])),
                ("pick".into(), json!("key")),
            ]),
        )?;
        ctx.secrets()
            .set("token", "Token", &SecretString::new(OWNED))?;
        Ok(())
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(Services))
    }
}

impl ModuleSettingsHandler for Services {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let title = ctx.secrets().get("token")?.unwrap();
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("access", format!("Access {}", title.expose()))
                .with_item(Field::new("action", "Action", FieldKind::text())),
        ))
    }

    fn validate_settings(
        &self,
        ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        let settings = ctx.settings();
        assert_eq!(settings.load(PROJECT)?["pick"], "project");
        let global = settings.load(SettingsScope::Global)?;
        let picked = ctx
            .secrets()
            .get_picked(global["pick"].as_str().unwrap())?
            .unwrap();
        assert_eq!(picked.expose(), PICKED);
        let owned = ctx.secrets().get("token")?.unwrap();
        assert_eq!(owned.expose(), OWNED);
        let message = format!("Check {} and {}", owned.expose(), picked.expose());
        match values["action"].as_str().unwrap() {
            "problem" => return Ok(vec![FieldProblem::new("action", message)]),
            "error" => return Err(ModuleError::invalid_input(message)),
            "post" => {
                let workspace = ctx.workspace();
                assert_eq!(workspace.selected_project()?.unwrap().id, 7);
                assert_eq!(workspace.active_run()?.unwrap().run_number, 12);
                let step = workspace.selected_step()?.unwrap();
                assert_eq!(step.number, 3);
                let output = workspace.step_output(step.number)?.unwrap();
                assert_eq!(output.step, 3);
                assert_redacted(&format!("{output:?}"));
                assert_redacted(&workspace.run_diff()?.unwrap().files[0].patch);
                ctx.log().warn(owned.expose(), &message);
                let action = NotificationAction::new(
                    format!("Open {}", picked.expose()),
                    ActionTarget::OpenUrl {
                        url: "https://example.test/help".into(),
                    },
                );
                let item = Notification::new(owned.expose(), &message, &message)
                    .with_action(action)
                    .with_inbox_setup(true);
                ctx.notifications().notify(item.clone())?;
                ctx.notifications().notify(item)?;
            }
            "clear" => {
                ctx.notifications().clear(owned.expose())?;
                ctx.secrets().delete("token")?;
                assert!(ctx.secrets().get("token")?.is_none());
            }
            _ => unreachable!(),
        }
        Ok(vec![])
    }
}

fn assert_redacted(text: &str) {
    for forbidden in [OWNED, PICKED, "jsonrpc", "wire-only"] {
        assert!(!text.contains(forbidden), "unredacted {forbidden}");
    }
}

#[derive(Default)]
struct Window {
    shown: Mutex<Vec<SetupItem>>,
    reads: Mutex<Vec<String>>,
    refreshes: Mutex<Vec<(ModuleId, ViewId)>>,
}

impl PickedSecrets for Window {
    fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
        self.reads.lock().unwrap().push(reference.into());
        Ok(Some(PICKED.into()))
    }
}

impl NotificationSink for Window {
    fn show(&self, module: &ModuleId, notification: &Notification) {
        self.shown.lock().unwrap().push(SetupItem {
            module_id: module.clone(),
            notification: notification.clone(),
        });
    }
}

impl ViewRefreshSink for Window {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId) {
        self.refreshes
            .lock()
            .unwrap()
            .push((module.clone(), view.clone()));
    }
}

fn workspace() -> Arc<MemoryWorkspace> {
    let workspace = Arc::new(MemoryWorkspace::new());
    workspace.set_project(Some(ProjectSnapshot::new(7, "Demo", "/demo")));
    workspace.set_run(Some(
        RunSnapshot::new("Demo", "Test", 12, RunState::Running)
            .with_step(StepSnapshot::new(3, "Test", StepState::Running))
            .with_current_step(3),
    ));
    workspace.set_step_output(
        StepOutput::new(3).with_entry(StepOutputEntry::AgentMessage { text: OWNED.into() }),
    );
    workspace.set_diff(Some(
        DiffSnapshot::new().with_file(DiffFile::new("test", 1, 0).with_patch(PICKED)),
    ));
    workspace
}

struct Logs(Mutex<Vec<String>>);
static LOGS: Logs = Logs(Mutex::new(Vec::new()));

impl log::Log for Logs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }
    fn flush(&self) {}
}

fn exercise(
    profile: Option<&str>,
    remote: bool,
) -> (SettingsSchema, SetupItem, HostError, HostError) {
    let temp = tempfile::tempdir().unwrap();
    let launch = Launch::isolated_dev(temp.path(), profile).unwrap();
    let profile = launch.profile().unwrap();
    let modules = profile.home().modules_dir();
    let logins = if profile.is_fresh() {
        ProviderLogins::Private
    } else {
        ProviderLogins::Shared
    };
    let window = Arc::new(Window::default());
    let store = Arc::new(MemoryStore::new());
    let config = ModuleHostConfig::for_profile(profile)
        .unwrap()
        .with_app_version("9.8.7")
        .with_picked_secrets(window.clone())
        .with_secret_store(store.clone(), "profile");
    let host = Arc::new(ModuleHost::start(
        config,
        if remote {
            vec![]
        } else {
            vec![Arc::new(Services)]
        },
    ));
    host.set_workspace(Some(workspace()));
    host.set_notification_sink(Some(window.clone()));
    if remote {
        install(&host, &modules, "services-peer", &Services);
        start_peer(&host);
    }
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    let id = ModuleId::from_static(MODULE);
    let stored = host.module_settings(MODULE).unwrap();
    assert_eq!(
        stored["host"],
        json!(HostInfo::new("9.8.7").with_provider_logins(logins))
    );
    let folders: Vec<PathBuf> = serde_json::from_value(stored["folders"].clone()).unwrap();
    let root = modules.canonicalize().unwrap().join(MODULE);
    assert_eq!(folders[0], root.join("data"));
    assert_eq!(folders[1], root.join("cache"));
    assert_eq!(folders[2].parent().unwrap(), root.join("tmp"));
    assert!(folders.iter().all(|dir| dir.is_dir()));
    let account = "profile:module:acme.services:token";
    assert!(store.get(account).unwrap().is_some());
    let schema = host.module_settings_schema(MODULE).unwrap();
    assert!(schema.sections[0].title.starts_with("Access "));
    assert_redacted(&schema.sections[0].title);
    if remote {
        // Revoke approval without first stopping the process. The nested
        // secrets.get must consult the profile, even on the same connection.
        let settings = SqliteSettings::open(profile.home().database_path()).unwrap();
        let approved = settings.external_state(&id).unwrap().unwrap();
        settings.save_external_state(&id, None).unwrap();
        assert!(matches!(
            host.module_settings_schema(MODULE),
            Err(HostError::Module(ModuleError::Denied { .. }))
        ));
        settings.save_external_state(&id, Some(&approved)).unwrap();
    }

    let save = |action: &str| {
        host.save_module_settings(
            MODULE,
            &SettingsMap::from([("action".into(), json!(action))]),
        )
    };
    // Neither a saved reference nor a project-only pick authorizes a global call.
    host.set_picked_secret(&id, PROJECT, "token", Some("key"))
        .unwrap();
    assert!(matches!(
        save("post"),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    assert!(window.reads.lock().unwrap().is_empty());
    host.set_picked_secret(&id, SettingsScope::Global, "token", Some("key"))
        .unwrap();
    save("post").unwrap();
    let inbox = host.setup_items();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].module_id, id);
    assert_eq!(*window.shown.lock().unwrap(), inbox);
    let action = inbox[0].notification.action.as_ref().unwrap();
    assert!(action.label.starts_with("Open "));
    assert!(
        matches!(&action.target, ActionTarget::OpenUrl { url } if url == "https://example.test/help")
    );
    assert_redacted(&format!("{inbox:?}"));
    let problem = save("problem").unwrap_err();
    let error = save("error").unwrap_err();
    assert!(matches!(problem, HostError::InvalidSettings(_)));
    assert!(matches!(
        error,
        HostError::Module(ModuleError::InvalidInput { .. })
    ));
    assert_redacted(&format!("{problem:?} {error:?}"));

    host.set_picked_secret(&id, SettingsScope::Global, "token", None)
        .unwrap();
    assert!(matches!(
        save("clear"),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    assert_eq!(host.setup_items(), inbox);
    host.set_picked_secret(&id, SettingsScope::Global, "token", Some("key"))
        .unwrap();
    save("clear").unwrap();
    assert!(host.setup_items().is_empty());
    assert!(store.get(account).unwrap().is_none());
    assert_eq!(*window.reads.lock().unwrap(), ["key"; 4]);
    host.shutdown();
    let records = std::mem::take(&mut *LOGS.0.lock().unwrap());
    assert!(records.iter().any(|line| line.starts_with("bruk::module::acme.services ") && line.contains("Check ")));
    assert_redacted(&records.join("\n"));
    (schema, inbox[0].clone(), problem, error)
}

// No capabilities, just one declared view. A successful init means the SDK
// observed each typed refusal before it asked the window for a valid refresh.
struct Limited;

impl Module for Limited {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.limited"), "Limited", "1")
            .with_view(ViewContribution::new(ViewId::from_static("local"), "Local"))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        assert_eq!(ctx.host().provider_logins, ProviderLogins::Isolated);
        assert!(matches!(
            ctx.storage().cache_dir(),
            Err(StorageError::Denied { .. })
        ));
        assert!(matches!(
            ctx.settings().load(PROJECT),
            Err(StorageError::Denied { .. })
        ));
        assert!(matches!(
            ctx.secrets().get("token"),
            Err(ModuleError::Denied { .. })
        ));
        assert!(matches!(
            ctx.workspace().active_run(),
            Err(ModuleError::Denied { .. })
        ));
        assert!(matches!(
            ctx.notifications().clear("access"),
            Err(ModuleError::Denied { .. })
        ));
        let cancel = CancelToken::new();
        let spec = ProcessSpec::new(env::current_exe().unwrap()).with_arg("--fake-child");
        assert!(matches!(
            ctx.process().run(spec.clone(), &cancel),
            Err(ProcessError::Denied { .. })
        ));
        assert!(matches!(
            ctx.process().spawn_piped(spec, &cancel),
            Err(ProcessError::Denied { .. })
        ));
        assert!(matches!(
            ctx.process().login_shell_path(),
            Err(ProcessError::Denied { .. })
        ));
        let url = "https://example.invalid/denied";
        assert!(matches!(
            ctx.http().get(HttpRequest::get(url), &cancel),
            Err(HttpError::Denied { .. })
        ));
        assert!(matches!(
            ctx.http().send(HttpRequest::get(url), &cancel),
            Err(HttpError::Denied { .. })
        ));
        assert!(matches!(
            ctx.http()
                .download_file(DownloadRequest::new(url, "file"), &NoProgress, &cancel),
            Err(HttpError::Denied { .. })
        ));
        assert!(matches!(
            ctx.ui_refresh().refresh_view(&ViewId::from_static("other")),
            Err(ModuleError::InvalidInput { .. })
        ));
        ctx.ui_refresh().refresh_view(&ViewId::from_static("local"))
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Limited))
    }
}

impl ViewProvider for Limited {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        _: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        ctx.workspace().active_run()?;
        Ok(ViewDocument::new())
    }
}

fn limited_access() {
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path()),
        vec![],
    ));
    let sink = Arc::new(Window::default());
    host.set_view_refresh_sink(Some(sink.clone()));
    install(&host, temp.path(), "limited-peer", &Limited);
    let id = Limited.manifest().id;
    let start = || {
        host.start_native(id.clone())
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    start_peer(&host);
    let old = start();
    let view = ViewId::from_static("local");
    let source = workspace();
    host.set_workspace(Some(source.clone()));
    let error = host
        .render_view(
            id.as_str(),
            ViewRequest::new(view.clone(), Default::default()),
        )
        .unwrap_err();
    assert!(
        matches!(error, HostError::Module(ModuleError::Denied { .. })),
        "{error:?}"
    );
    assert_eq!(source.read_count(), 0);
    assert_eq!(
        *sink.refreshes.lock().unwrap(),
        [(id.clone(), view.clone())]
    );
    host.stop_native(&id);
    let current = start();
    assert!(old.peer().is_closed());
    assert!(matches!(
        old.context().ui_refresh().refresh_view(&view),
        Err(ModuleError::Denied { .. })
    ));
    assert!(!current.peer().is_closed());
    assert_eq!(sink.refreshes.lock().unwrap().len(), 2);
    host.shutdown();
}
