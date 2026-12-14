//! Process-level test of a Bruk workflow running two copies of its local Dev output.
//! Run this binary with BRUK_TEST_BUNDLE pointing at the local Dev bundle to use the
//! packaged executable in both lanes. Set BRUK_TEST_BUNDLE=build to package inside
//! each workflow worktree as well. All profiles and repositories are disposable.
#![cfg(all(bruk_dev, unix))]

mod common;

use common::*;
use factory_config::{
    AppPreferences, HomeEnvironment, ProjectSettings,
    profile::{Launch, Profile},
};
use factory_module_api::{
    AgentProviderId, CancelToken, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, PromptOutcome,
        PromptRequest, SessionStartRequest, StopReason,
    },
};
use factory_storage::ProjectDatabase;
use factory_types::Channel;
use factory_workflows::RunExecutionState;
use nsh_core::{
    element::Registry,
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::Duration,
};
use tempfile::tempdir_in;

const WAIT: Duration = Duration::from_secs(45);

#[test]
fn fresh_dev_child() {
    if let Some(token) = env::var_os("BRUK_FIXTURE_TOKEN") {
        factory_app::self_host::run(&token);
    }
}

struct Launcher(PathBuf);

impl Module for Launcher {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::new("fixture.launcher").unwrap(),
            "Launcher",
            "1.0.0",
        )
        .with_agent_provider(AgentProviderId::from_static("claude"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(Self(self.0.clone()))]
    }
}

impl AgentProvider for Launcher {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("claude"), "Fixture", "FX")
            .with_capabilities(
                AgentCapabilities::new()
                    .with_command_sandbox(true)
                    .with_mcp_stdio(true),
            )
    }

    fn status(&self, _: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        _: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        Ok(Arc::new(Session {
            home: self.0.clone(),
            cwd: request.working_dir,
            callbacks,
        }))
    }
}

struct Session {
    home: PathBuf,
    cwd: PathBuf,
    callbacks: Arc<dyn AgentSessionCallbacks>,
}

impl AgentSession for Session {
    fn session_id(&self) -> &str {
        "fixture"
    }

    fn prompt(&self, _: PromptRequest, _: &CancelToken) -> Result<PromptOutcome, AgentError> {
        // Unlike the parallel shell, the agent's command receives only HOME.
        let result = Command::new("/usr/bin/python3")
            .args(["-I", "drive.py", "agent"])
            .current_dir(&self.cwd)
            .env_clear()
            .env("HOME", &self.home)
            .status();
        if !result.is_ok_and(|status| status.success()) {
            return Err(AgentError::other("fixture agent launch failed"));
        }
        self.callbacks.on_event(AgentEvent::message("Verified"));
        self.callbacks.on_event(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    }

    fn cancel(&self) -> Result<(), AgentError> {
        Ok(())
    }
    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

fn desktop(launch: Launch, home: &Path) -> App {
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_launch(launch));
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    let mut registry = Registry::new();
    let (send, recv) = mpsc::channel();
    let home = home.to_owned();
    registry.setup(move || {
        factory_store::replace_builtin_modules(vec![Arc::new(Launcher(home.clone()))]);
        send.send((
            factory_store::work_in_flight(),
            factory_store::app_events().feed(),
        ))
        .unwrap();
    });
    config.ui_sets.push(registry);
    let app = Headless::start(config).unwrap();
    let (work, events) = recv.recv_timeout(WAIT).unwrap();
    let mut app = App::of_bruk(app, work, events);
    wait_for_event(&mut app, |e| matches!(e, AppEvent::AgentCheckLanded { .. }));
    app
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn checkout(home: &Path, root: &Path, control: &Path) -> PathBuf {
    let repo = home.join("checkout");
    write(
        &repo.join("drive.py"),
        include_str!("self_host_flows/drive.py"),
    );
    write(&repo.join(".gitignore"), "target/\n");
    let flow = include_str!("self_host_flows/workflow.yaml")
        .replace("__HOME__", &json!(home).to_string())
        .replace("__PARENT__", &json!(root).to_string());
    write(&repo.join(".agents/bruk/workflows/exercise.yaml"), flow);
    write(
        &repo.join("fixture.json"),
        json!({
            "home": home, "parent": root, "control": control,
            "source": Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap(),
            "test": env::current_exe().unwrap(), "bundle": env::var("BRUK_TEST_BUNDLE").ok(),
        })
        .to_string(),
    );
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "fixture@example.invalid"],
        &["config", "user.name", "Fixture"],
        &["add", "."],
        &["commit", "-m", "Fixture"],
    ] {
        assert!(
            Command::new("/usr/bin/git")
                .args(args)
                .current_dir(&repo)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    repo
}

struct Child {
    control: BufReader<UnixStream>,
    root: PathBuf,
    pid: u64,
}

impl Child {
    fn ready(app: &mut App, listener: UnixListener, route: &str, base: &Path) -> Self {
        listener.set_nonblocking(true).unwrap();
        let mut socket = None;
        let deadline = if env::var("BRUK_TEST_BUNDLE").as_deref() == Ok("build") {
            Duration::from_secs(1900)
        } else {
            WAIT
        };
        let events = app.events().clone();
        app.poll_until(route, deadline, |_| {
            assert!(
                !events
                    .heard()
                    .iter()
                    .any(|e| matches!(e, AppEvent::RunSaved { .. })),
                "{route}: the parent finished before the dev session was ready"
            );
            socket = listener.accept().ok();
            socket.is_some()
        })
        .unwrap_or_else(|_| panic!("{route}: no connection from the dev session"));
        let stream = socket.unwrap().0;
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut control = BufReader::new(stream);
        let mut line = String::new();
        control.read_line(&mut line).unwrap();
        let ready: Value =
            serde_json::from_str(&line).unwrap_or_else(|_| panic!("{route}: no ready event"));
        let root = PathBuf::from(ready["profile"].as_str().unwrap());
        assert_eq!(ready["event"], "ready", "{route}");
        assert_eq!(ready["channel"], "dev", "{route}");
        assert!(
            ready["db"] == json!(root.join("bruk.db")),
            "{route}: dev database"
        );
        assert_eq!(ready["modules"], json!(["fixture.offline"]), "{route}");
        assert_eq!(ready["secrets"], "memory", "{route}");
        assert!(
            root.parent().unwrap() == base.join("Sessions"),
            "{route}: wrong profile"
        );
        let pid = ready["pid"].as_u64().unwrap();
        assert!(
            root.join("projects/fixture/.git").is_dir(),
            "{route}: shared checkout"
        );
        assert!(root.join("bruk.db").is_file(), "{route}: no database");
        assert!(
            Profile::existing_session(base, root.file_name().unwrap().to_str().unwrap()).is_err()
        );
        Self { control, root, pid }
    }

    fn finish(mut self, complete: bool) {
        self.control
            .get_mut()
            .write_all(if complete { b"c" } else { b"x" })
            .unwrap();
        let mut status = String::new();
        self.control.read_line(&mut status).unwrap();
        assert_eq!(status.trim(), if complete { "complete" } else { "stopped" });
    }
}

fn concurrent(channel: Channel) {
    // A private, short path for the two control sockets, including on macOS.
    let tmp = tempdir_in("/tmp").unwrap();
    let control = tmp.path();
    let home = control.canonicalize().unwrap().join("Test User");
    let support = home.join("Library/Application Support");
    let base = support.join("Bruk Dev");
    let release = home.join("Custom Release");
    let locator = support.join("Bruk/location");
    let cache = home.join("Library/Caches/dev.frithuz.bruk");
    let staged = cache.join("updates/staged");
    write(&staged, "unchanged");
    write(&locator, release.as_os_str().as_encoded_bytes());
    fs::create_dir_all(&release).unwrap();
    let env = HomeEnvironment {
        env_override: None,
        default_root: home.join("Bruk"),
        locator_path: locator.clone(),
        cache_dir: cache,
    };
    let launch = match channel {
        Channel::Release => {
            ProjectDatabase::open(release.join("bruk.db")).unwrap();
            Launch::isolated_release(env.clone()).unwrap()
        }
        Channel::Dev => {
            // An old Release database with no marker or lock. Even opening it would upgrade it.
            assert!(
                Command::new("/usr/bin/python3")
                    .args([
                        "-I",
                        "-c",
                        "import sqlite3; sqlite3.connect('bruk.db').execute('CREATE TABLE old(x)')"
                    ])
                    .current_dir(&release)
                    .status()
                    .unwrap()
                    .success()
            );
            Launch::isolated_dev(&base, Some("Parent")).unwrap()
        }
    };
    let old = fs::read(release.join("bruk.db")).unwrap();
    let profile = launch.profile().unwrap();
    let root = profile.home().root().to_owned();
    let repo = checkout(&home, &root, control);
    let marker = profile.home().modules_dir().join("sentinel");
    write(&marker, "untouched");
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let mut prefs = AppPreferences::empty();
    prefs.add_agent_account(&AgentProviderId::from_static("claude"));
    db.save_preferences(&prefs).unwrap();
    let project = db.register_project("fixture", &repo, "main", "").unwrap();
    let mut settings = ProjectSettings::empty("fixture", &repo.to_string_lossy(), "main");
    settings.inherit_host_path = false;
    settings.auto_cleanup_worktrees = false;
    db.save_project_settings(project.id, &settings).unwrap();
    let mut app = desktop(launch, &home);
    let shell = UnixListener::bind(control.join("shell")).unwrap();
    let agent = UnixListener::bind(control.join("agent")).unwrap();
    for target in [
        "id:sidebar-workflows-1",
        "id:wfo-row-exercise",
        "id:wfo-inspector-run",
        "id:wfo-run-start",
    ] {
        app.wait_for(target).unwrap();
        app.press(target).unwrap();
    }

    let shell = Child::ready(&mut app, shell, "shell", &base);
    let agent = Child::ready(&mut app, agent, "agent", &base);
    assert_ne!(shell.pid, agent.pid);
    assert_ne!(shell.root, agent.root);
    let runs = db.list_all_workflow_runs().unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.status, RunExecutionState::Running);
    let journal = || db.workflow_journal(project.id, &run.id).unwrap().unwrap();
    let in_flight = journal();
    assert_eq!(in_flight.issued().len(), 2);
    let pending = in_flight
        .issued()
        .iter()
        .map(|request| request.operation_id())
        .collect::<Vec<_>>();
    let history = db.list_run_events(&run.id).unwrap();
    let worktree = root.join("runs").join(&run.id).join("worktree");
    assert!(worktree.join("target").is_dir());
    assert!(repo.join(".git").is_dir());
    assert!(
        match channel {
            Channel::Release => Launch::isolated_release(env),
            Channel::Dev => Launch::isolated_dev(&base, Some("Parent")),
        }
        .is_err()
    );

    let still_live = journal();
    assert_eq!(still_live.revision(), in_flight.revision());
    assert_eq!(db.list_run_events(&run.id).unwrap(), history);
    assert!(
        still_live
            .issued()
            .iter()
            .all(|request| pending.contains(&request.operation_id()))
    );

    let (stop, finish) = if channel == Channel::Release {
        (agent, shell)
    } else {
        (shell, agent)
    };
    let stopped_root = stop.root.clone();
    stop.finish(false);
    // The killed process leaves the session available for guarded cleanup.
    let stopped =
        Profile::existing_session(&base, stopped_root.file_name().unwrap().to_str().unwrap())
            .unwrap();
    assert!(stopped.is_fresh());
    assert!(
        Profile::existing_session(&base, finish.root.file_name().unwrap().to_str().unwrap())
            .is_err()
    );
    assert_eq!(
        db.get_workflow_run_by_id(&run.id).unwrap().unwrap().status,
        RunExecutionState::Running
    );
    finish.finish(true);
    assert_eq!(
        wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
        run.id
    );
    app.wait_until_idle().unwrap();
    assert_eq!(
        app.events()
            .heard()
            .iter()
            .filter(|e| matches!(e, AppEvent::RunSaved { .. }))
            .count(),
        1
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    assert!(journal().revision() > in_flight.revision());
    assert_eq!(
        fs::read(worktree.join("completions")).unwrap(),
        b"finished\n"
    );
    assert_eq!(fs::read(marker).unwrap(), b"untouched");
    assert_eq!(fs::read(staged).unwrap(), b"unchanged");
    assert_eq!(
        fs::read(locator).unwrap(),
        release.as_os_str().as_encoded_bytes()
    );
    if channel == Channel::Dev {
        assert!(fs::read(release.join("bruk.db")).unwrap() == old);
        assert_eq!(fs::read_dir(release).unwrap().count(), 1);
    }
}

#[test]
fn release_parent_runs_shell_and_agent_children() {
    concurrent(Channel::Release);
}

#[test]
fn named_dev_parent_runs_shell_and_agent_children() {
    concurrent(Channel::Dev);
}
