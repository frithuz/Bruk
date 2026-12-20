//! Dev-only smoke test. Mount the actual desktop root on a headless Native Shell engine.
//! The launcher owns stdin and the temporary HOME. No path, command or workflow is taken
//! from the caller or a saved project.
mod archive;
mod artifacts;
mod contributions;
mod feature;
mod lifecycle;
mod telemetry;
mod trace_links;
mod workflow_events;

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process,
    sync::{Arc, mpsc},
    time::Duration,
};

use factory_config::{
    ProjectSettings,
    profile::{Launch, dev_base},
};
use factory_module_api::{
    AgentProviderId, CancelToken, IssueSourceId, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentDescriptor, AgentError, AgentProvider, AgentSession, AgentSessionCallbacks,
        AgentStatus, AuthStatus, InstallStatus, SessionStartRequest,
    },
    issues::{
        IssueFilterClause, IssueList, IssueProject, IssueSourceDescriptor, IssueSourceProvider,
        WorkTarget,
    },
    settings::SettingsSchema,
};
use factory_storage::ProjectDatabase;
use factory_store::AppEvent;
use factory_types::ChildCommand;
use factory_workflows::RunExecutionState;
use nsh_core::{
    element::Registry,
    platform::{Idiom, Os},
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use serde_json::json;

const LIMIT: Duration = Duration::from_secs(20);

/// Capture the verified snapshot's peer before announcing readiness. Never
/// reopen a mutable bundle path when the launcher requests a module install.
struct ModuleFixture(Vec<u8>);

impl ModuleFixture {
    fn load(image: &Path) -> io::Result<Self> {
        let contents = image
            .parent()
            .filter(|dir| dir.ends_with("Contents/MacOS"))
            .and_then(Path::parent)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let source = contents.join(factory_types::self_host::MODULE_FIXTURE);
        let helper = source.symlink_metadata()?;
        if !contents.join("Helpers").symlink_metadata()?.is_dir()
            || !helper.is_file()
            || helper.nlink() != 1
            || helper.permissions().mode() & 0o111 == 0
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::read(source).map(Self)
    }

    fn install(&self, destination: &Path) -> Result<(), &'static str> {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(destination)
            .and_then(|mut file| file.write_all(&self.0))
            .map_err(|_| "copy packaged module fixture")
    }
}

#[cfg(test)]
#[test]
fn replacing_the_helper_after_ready_cannot_change_the_installed_peer() {
    let root = tempfile::tempdir().unwrap();
    let contents = root.path().join("Contents");
    let helper = contents.join(factory_types::self_host::MODULE_FIXTURE);
    fs::create_dir_all(contents.join("Helpers")).unwrap();
    fs::write(&helper, b"signed bytes").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let peer = ModuleFixture::load(&contents.join("MacOS/Bruk Dev")).unwrap();
    fs::write(&helper, b"edited").unwrap();
    fs::rename(&helper, contents.join("moved")).unwrap();
    fs::write(&helper, b"replacement").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let installed = root.path().join("peer");
    peer.install(&installed).unwrap();
    assert_eq!(fs::read(&installed).unwrap(), b"signed bytes");
    assert_ne!(
        installed.metadata().unwrap().permissions().mode() & 0o100,
        0
    );
    assert!(peer.install(&installed).is_err());
}

const FLOW: &str = r#"id: self-host
meta: {bruk: {name: Self host}}
initial: verify
states:
  verify:
    invoke:
      id: verify
      src: bruk.shell
      input: {command: "test -f .agents/bruk/workflows/self-host.yaml && echo verified"}
      onDone: {target: done}
  done: {type: final}
"#;

pub fn run(token: &OsStr, option: Option<&OsStr>) -> ! {
    let result = token
        .to_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid launch token")
        .and_then(|token| exercise(token, option));
    if let Err(reason) = result {
        factory_types::terminate_all_children(Duration::from_millis(100));
        eprintln!("Bruk Dev self-host failed ({reason})");
        process::exit(1);
    }
    process::exit(0)
}

fn fixture(repo: &Path, name: &str, flow: &str) -> Result<(), &'static str> {
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).map_err(|_| "fixture folder")?;
    fs::write(workflows.join(format!("{name}.yaml")), flow).map_err(|_| "fixture workflow")?;
    for args in [
        &["init", "-b", "main"][..],
        &["add", ".agents"],
        &[
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "user.name=Fixture",
            "commit",
            "-m",
            "Fixture",
        ],
    ] {
        let git = ChildCommand::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(repo)
            .args(args.iter().copied())
            .timeout(LIMIT)
            .run();
        if !git.is_ok_and(|out| out.success()) {
            return Err("fixture Git repository");
        }
    }
    Ok(())
}

fn prepare_fixture(
    profile: &factory_config::profile::Profile,
    repo: &Path,
    provider: &Offline,
) -> Result<(ProjectDatabase, factory_types::Project), &'static str> {
    let chart;
    let (name, flow) = match provider {
        Offline::Artifacts(a) if a.collector.is_some() => {
            chart = workflow_events::chart(a.document)?;
            (
                if a.document {
                    "documents"
                } else {
                    "artifact-cycle"
                },
                chart.as_str(),
            )
        }
        Offline::Artifacts(_) => ("artifact-cycle", artifacts::FLOW),
        Offline::Telemetry => ("self-host", telemetry::FLOW),
        Offline::Disabled => ("self-host", FLOW),
    };
    fixture(repo, name, flow)?;
    let db = ProjectDatabase::open_profile(profile).map_err(|_| "open")?;
    let project = db
        .register_project("fixture", repo, "main", "")
        .map_err(|_| "project")?;
    let mut settings = ProjectSettings::empty("fixture", &repo.to_string_lossy(), "main");
    settings.inherit_host_path = false;
    if matches!(provider, Offline::Artifacts(_)) {
        settings.default_provider = AgentProviderId::from_static("fixture");
        let mut prefs = factory_config::AppPreferences::empty();
        let provider = &settings.default_provider;
        let personal = prefs.add_agent_account(provider);
        prefs
            .rename_agent_account(&personal, "Personal")
            .map_err(|_| "first fixture account")?;
        let work = prefs
            .add_named_agent_account(provider, "Work")
            .map_err(|_| "second fixture account")?;
        // Keep the original login as provider default. This project must
        // reach its own named account even across a packaged app restart.
        settings.account_defaults.insert(provider.clone(), work);
        db.save_preferences(&prefs)
            .map_err(|_| "fixture preferences")?;
    }
    db.save_project_settings(project.id, &settings)
        .map_err(|_| "project settings")?;
    Ok((db, project))
}

struct Mounted {
    db: String,
    in_memory: bool,
    modules: factory_modules::ModuleHostSlot,
}

thread_local! {
    static OBSERVER: std::cell::RefCell<Option<mpsc::Sender<Mounted>>> = const { std::cell::RefCell::new(None) };
}

/// The UI thread reports what actually opened, independently of what the fixture requested.
pub(crate) fn mounted() {
    if let Some(observer) = OBSERVER.take() {
        let _ = observer.send(Mounted {
            db: factory_store::db_path_display(),
            in_memory: factory_store::uses_memory_secrets(),
            modules: factory_store::module_host_slot(),
        });
    }
}

/// Keep reading after the acknowledgement. A closed pipe means Stop, timeout
/// or a lost parent, including when Git or a step is in its own process group.
fn watch_launcher(token: &str) -> mpsc::Receiver<String> {
    let token = token.to_owned();
    let (ack, ready) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut line = String::new();
        if input.read_line(&mut line).is_err() {
            line.clear();
        }
        if let Some(options) = line.trim_end().strip_prefix(&token) {
            let _ = ack.send(options.to_owned());
            let _ = input.read_line(&mut String::new());
        }
        factory_types::terminate_all_children(Duration::from_millis(100));
        process::exit(1);
    });
    ready
}

struct Desktop {
    app: Headless,
    events: factory_store::EventFeed,
    work: factory_store::WorkInFlight,
    mounted: Mounted,
    modules: Vec<String>,
}

fn mount(
    launch: &Launch,
    offline: Offline,
    links: bool,
    viewer: bool,
) -> Result<Desktop, &'static str> {
    let profile = launch.profile().ok_or("missing profile")?;
    let mut config = EngineConfig::new(crate::root_with_launch(launch.clone()));
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = nsh_engine::Clock::manual(factory_types::system_time_now());
    let mut registry = Registry::new();
    let (send, started) = mpsc::channel();
    let (observer, mounted) = mpsc::channel();
    let receiver = matches!(&offline, Offline::Artifacts(a) if a.collector.is_some());
    registry.setup(move || {
        OBSERVER.set(Some(observer.clone()));
        let mut modules: Vec<Arc<dyn Module>> = vec![Arc::new(offline.clone())];
        if let Offline::Artifacts(agents) = &offline
            && let Some(recorder) = &agents.collector
        {
            modules.push(Arc::new(recorder.clone()));
        }
        if links {
            modules.push(trace_links::fixture());
        } else if viewer {
            modules.push(trace_links::shipped());
        }
        factory_store::replace_builtin_modules(modules);
        let _ = send.send((
            factory_store::work_in_flight(),
            factory_store::app_events().feed(),
        ));
    });
    config.ui_sets.push(registry);
    let mut app = Headless::start(config).map_err(|_| "engine")?;
    let (work, events) = started.recv_timeout(LIMIT).map_err(|_| "mount")?;
    events
        .wait_for(LIMIT, |e| matches!(e, AppEvent::ModuleHostStarted))
        .map_err(|_| "module startup")?;
    app.wait_for("id:app-dev-profile")
        .map_err(|_| "desktop identity")?;
    let mounted = mounted.recv_timeout(LIMIT).map_err(|_| "missing profile")?;
    let host = mounted.modules.current().ok_or("no fixture modules")?;
    let modules: Vec<_> = host
        .modules()
        .iter()
        .map(|m| m.id.as_str().to_owned())
        .collect();
    let mut expected = vec!["fixture.offline"];
    if receiver {
        expected.push("fixture.receiver");
    }
    if links || viewer {
        expected.push(trace_links::ID);
    }
    // The profile provider follows the fixture modules and uses the same memory store.
    expected.push("bruk.keychain");
    if !mounted.in_memory
        || modules != expected
        || !host.failures().is_empty()
        || Path::new(&mounted.db) != profile.home().database_path()
    {
        return Err("unexpected storage or services");
    }

    Ok(Desktop {
        app,
        events,
        work,
        mounted,
        modules,
    })
}

fn exercise(token: &str, option: Option<&OsStr>) -> Result<(), &'static str> {
    // Only the private acknowledgement selects module checks. Bare Dev
    // executables can still exercise the other modes without a bundled peer.
    let module_fixture = env::current_exe()
        .and_then(|image| ModuleFixture::load(&image))
        .map_err(|_| "missing or invalid packaged module fixture");
    let links = option == Some(OsStr::new("--trace-links"));
    let viewer = option == Some(OsStr::new("--telemetry-viewer"));
    let otel = viewer || option == Some(OsStr::new("--telemetry"));
    let ack = watch_launcher(token);
    let restrict = factory_types::self_host::begin();
    let launch = Launch::isolated_dev(&dev_base().map_err(|_| "Dev location")?, None)
        .map_err(|_| "fresh profile")?;
    let profile = launch.profile().ok_or("missing profile")?.clone();
    let root = profile.home().root();
    restrict(root);
    let repo = profile.home().projects_dir().join("fixture");
    let archive = option == Some(OsStr::new("--archive"));
    let artifacts = option == Some(OsStr::new("--artifacts"));
    let document = option == Some(OsStr::new("--document-events"));
    let events = document || option == Some(OsStr::new("--workflow-events"));
    let recorder = workflow_events::Recorder::default();
    let provider = if events || archive {
        Offline::Artifacts(artifacts::Agents::for_collector(recorder.clone(), document))
    } else if artifacts {
        Offline::Artifacts(artifacts::Agents::default())
    } else if otel {
        Offline::Telemetry
    } else {
        Offline::Disabled
    };
    let (db, project) = prepare_fixture(&profile, &repo, &provider)?;
    if links {
        trace_links::save_chat(&db, project.id)?;
    }
    let mut desktop = mount(&launch, provider, links, viewer || archive)?;
    let db_path = desktop.mounted.db.clone();
    let modules = desktop.modules.clone();
    let report = |event| -> Result<(), &'static str> {
        let message = json!({"event":event, "channel":"dev", "pid":process::id(),
                             "token":token, "profile":root, "db":db_path, "modules":modules, "secrets":"memory"});
        let mut out = io::stdout().lock();
        writeln!(out, "{message}")
            .and_then(|_| out.flush())
            .map_err(|_| "launcher disconnected")
    };
    report("ready")?;
    let options = ack.recv_timeout(LIMIT).map_err(|_| "launch cancelled")?;
    if option == Some(OsStr::new("--feature")) {
        if !options.is_empty() {
            return Err("invalid feature options");
        }
        feature::exercise(root, &repo, db, project.id)?;
        return report("complete");
    }
    if archive {
        let probe = archive::Probe::configure(&mut desktop, &db, &options, recorder, root)?;
        drop(db);
        artifacts::exercise(&launch, desktop, probe.events.as_ref(), Some(&probe))?;
        if let Some(events) = &probe.events {
            events.save_recording(root)?;
        }
        return report("complete");
    }
    if events {
        let probe = workflow_events::Probe::configure(&desktop, &options, recorder, document)?;
        if document {
            probe.document(desktop, &db)?;
        } else {
            drop(db);
            artifacts::exercise(&launch, desktop, Some(&probe), None)?;
        }
        probe.save_recording(root)?;
        return report("complete");
    }
    if artifacts {
        if !options.is_empty() {
            return Err("invalid artifact options");
        }
        drop(db);
        artifacts::exercise(&launch, desktop, None, None)?;
        return report("complete");
    }

    let Desktop {
        mut app,
        events,
        work,
        mounted,
        ..
    } = desktop;
    let host = mounted.modules.current().ok_or("no fixture modules")?;
    let check_modules = options == " modules";
    if viewer != options.starts_with(" viewer ") {
        return Err("wrong viewer mode");
    }
    let probe = if otel {
        Some(telemetry::Probe::configure(
            &mut app, &host, root, &options,
        )?)
    } else if options.is_empty() || check_modules {
        None
    } else {
        return Err("invalid launch options");
    };
    if links {
        trace_links::enable(&host)?;
    } else if viewer {
        trace_links::routes(&mut app, &host, &db, &options)?;
    }
    for target in [
        "id:sidebar-workflows-1",
        "id:wfo-row-self-host",
        "id:wfo-inspector-run",
        "id:wfo-run-start",
    ] {
        app.wait_for(target)
            .and_then(|()| app.press(target))
            .map_err(|_| target)?;
    }
    let expected_status = if let Some(probe) = &probe {
        probe.at_gate(&mut app, &host)?
    } else {
        RunExecutionState::Succeeded
    };
    let saved = events
        .wait_for(LIMIT, |e| matches!(e, AppEvent::RunSaved { .. }))
        .map_err(|_| "no saved run")?;
    if !matches!(
        saved,
        AppEvent::RunSaved {
            number: 1,
            status,
            ..
        } if status == expected_status
    ) {
        return Err("workflow failed");
    }
    work.wait_until_idle(LIMIT).map_err(|_| "background work")?;
    if links {
        trace_links::verify(&mut app, &host, &db)?;
    }
    if let Some(probe) = probe {
        probe.chat(&mut app, &host, root, &repo, project.id)?;
    }
    if check_modules {
        let peer = module_fixture?;
        contributions::verify(&mut app, &host, root, &peer)?;
        lifecycle::verify(&mut app, &host, root, &peer)?;
        contributions::check_effects(root)?;
    }
    drop(host);
    drop(mounted.modules);
    drop(app);
    let runs = db.list_all_workflow_runs().map_err(|_| "read result")?;
    if runs.len() != 1
        || runs[0].status != expected_status
        || db
            .list_run_events(&runs[0].id)
            .map_err(|_| "read history")?
            .is_empty()
        || events
            .heard()
            .iter()
            .filter(|e| matches!(e, AppEvent::RunSaved { .. }))
            .count()
            != 1
    {
        return Err("saved result or history");
    }
    drop(db);
    report("complete")
}

/// Synthetic providers only. Only the telemetry fixture allows a scripted chat.
#[derive(Clone)]
enum Offline {
    Disabled,
    Telemetry,
    Artifacts(artifacts::Agents),
}

impl Module for Offline {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::new("fixture.offline").unwrap(),
            "Offline",
            "1.0.0",
        )
        .with_agent_provider(AgentProviderId::from_static("fixture"))
        .with_issue_source(IssueSourceId::from_static("fixture"))
    }
    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(self.clone())]
    }
    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(self.clone())]
    }
}

impl AgentProvider for Offline {
    fn descriptor(&self) -> AgentDescriptor {
        let mut caps = factory_module_api::agent::AgentCapabilities::new()
            .with_session_load(true)
            .with_command_sandbox(true);
        if matches!(self, Self::Artifacts(_)) {
            caps = caps
                .with_enforced_read_only(true)
                .with_cost_reporting(true)
                .with_prompt(
                    factory_module_api::agent::PromptCapabilities::new()
                        .with_additional_directories(true),
                );
        }
        let descriptor =
            AgentDescriptor::new(AgentProviderId::from_static("fixture"), "Fixture", "FX")
                .with_capabilities(caps);
        if matches!(self, Self::Artifacts(_)) {
            descriptor.with_account_method(factory_module_api::agent::AccountMethod::new(
                "offline",
                factory_module_api::agent::LoginOwnership::Managed,
                true,
            ))
        } else {
            descriptor
        }
    }
    fn status(&self, _: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let mut auth = AuthStatus::signed_in();
        if matches!(self, Self::Artifacts(_))
            && let AuthStatus::SignedIn { method_id, .. } = &mut auth
        {
            *method_id = Some("offline".into());
        }
        Ok(AgentStatus::new(InstallStatus::installed("1.0.0"), auth))
    }
    fn open_session(
        &self,
        ctx: &ModuleContext,
        start: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        if let Self::Artifacts(agents) = self {
            if !ctx
                .account()
                .is_some_and(|account| account.id().starts_with("fixture:"))
            {
                return Err(AgentError::other("Wrong fixture account"));
            }
            return Ok(agents.open(start, callbacks));
        }
        if matches!(self, Self::Telemetry) {
            return Ok(Arc::new(telemetry::Peer(
                callbacks,
                start.resume_session_id.is_some(),
            )));
        }
        factory_types::self_host::external("agent session");
        Err(AgentError::other("Offline test"))
    }
}

impl IssueSourceProvider for Offline {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static("fixture"), "Fixture", "FX")
    }
    fn settings_schema(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new())
    }
    fn list_issues(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        factory_types::self_host::external("intake");
        Err(ModuleError::unsupported("intake"))
    }
    fn comment_on_issue(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        factory_types::self_host::external("comments");
        Err(ModuleError::unsupported("comments"))
    }
    fn update_labels(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &[String],
        _: &[String],
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        factory_types::self_host::external("labels");
        Err(ModuleError::unsupported("labels"))
    }
}
