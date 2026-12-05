#![allow(dead_code)]

use std::{
    cell::RefCell,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, Once, PoisonError},
};

use nsh_core::{
    ApproxTextEngine,
    platform::Os,
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

/// Keeps Bruk's real agent modules out of the app: their status checks reach the ACP Registry
/// over the network. Every app a test starts gets only the built-in modules that reach nothing
/// until asked to (GitHub Issues, which runs `gh` from the test's own PATH) unless the test put
/// its own modules in place first (`agent_modules_flows.rs` does, with a fake).
pub fn without_builtin_modules() {
    if !factory_store::builtin_modules_replaced() {
        factory_store::replace_builtin_modules(factory_store::offline_builtin_modules());
    }
}

/// Looks for the relay's flag once, as the app's native module does first thing in the `main`
/// that `nsh` generates, so the module host gives agents this binary as the relay to Bruk's own
/// MCP server, as in the packaged app; the fake agents connect to the socket themselves. Not the
/// whole native module: the rest of it turns on the system log for the process (`boot_log`),
/// which headless tests keep off, and which slows every log call in every test running beside
/// it. `factory-app`'s own tests check that the native module looks for the flag.
pub fn look_for_relay_flag() {
    static LOOKED: Once = Once::new();
    LOOKED.call_once(|| {
        let _ = factory_modules::McpRelay::run_if_asked();
    });
}

pub fn start_with_db(db_path: PathBuf) -> Headless {
    start_with_db_and_path_env(db_path, OsString::new())
}

/// Starts the app on `db_path`, looking helper CLIs such as `gh` up on `path_env`.
pub fn start_with_db_and_path_env(db_path: PathBuf, path_env: OsString) -> Headless {
    let mut app = Headless::start(db_config(db_path, path_env)).unwrap();
    app.wait_for("Dashboard").unwrap();
    app
}

/// [`start_with_db`], recording the panics on the app's UI thread.
pub fn start_with_db_watching_panics(db_path: PathBuf) -> (Headless, EnginePanics) {
    let (mut app, panics) = EnginePanics::start(db_config(db_path, OsString::new()));
    app.wait_for("Dashboard").unwrap();
    (app, panics)
}

fn db_config(db_path: PathBuf, path_env: OsString) -> EngineConfig {
    without_builtin_modules();
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_path_env(
        db_path, path_env,
    ));
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config
}

/// The panics on one app's engine thread, the UI thread its views' code runs on. The core
/// catches a panic in that code, logs it and goes on, so a test passes through one unless it
/// looks.
#[derive(Clone, Default)]
pub struct EnginePanics(Arc<Mutex<Vec<String>>>);

thread_local! {
    /// Where a panic on this thread is recorded: set on the engine thread of an app
    /// [`EnginePanics::start`] started.
    static ENGINE_PANICS: RefCell<Option<EnginePanics>> = const { RefCell::new(None) };
}

impl EnginePanics {
    /// Starts `config`'s app, recording the panics on its engine thread. The apps other tests
    /// start meanwhile have engine threads of their own, whose panics it leaves out.
    pub fn start(config: EngineConfig) -> (Headless, EnginePanics) {
        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let _ = ENGINE_PANICS.try_with(|panics| {
                    if let Some(panics) = &*panics.borrow() {
                        panics.lock().push(info.to_string());
                    }
                });
                previous(info);
            }));
        });
        let panics = EnginePanics::default();
        let recorded = panics.clone();
        // The text engine is made on the engine thread, before the app starts there.
        let app = Headless::start_with_text_engine(config, move || {
            ENGINE_PANICS.with(|panics| *panics.borrow_mut() = Some(recorded));
            ApproxTextEngine
        })
        .unwrap();
        (app, panics)
    }

    /// The panics so far, as Rust prints them.
    pub fn all(&self) -> Vec<String> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Waits for the launch-time agent checks to settle, then presses an agent's row in Preferences
/// until that agent's detail pane shows `pane`.
///
/// Each added agent is checked through its module on a background thread after launch, and what
/// the check finds rebuilds Preferences. `Headless::press` dispatches to the node it found on its
/// last screen snapshot, so a check that lands mid-press swaps that node out and the press is
/// silently dropped (a real pointer would hit-test the new row). Selecting an agent is
/// idempotent, so pressing again is safe.
pub fn select_provider(app: &mut Headless, row: &str, pane: &str) {
    app.wait_for(row).unwrap();
    // Let the launch checks and the redraws they trigger land before pressing anything.
    app.idle(std::time::Duration::from_millis(750)).unwrap();
    for _ in 0..5 {
        app.press(row).unwrap();
        if app
            .wait_for_within(pane, std::time::Duration::from_secs(1))
            .is_ok()
        {
            return;
        }
    }
    app.wait_for(pane).unwrap();
}

pub fn enable_demo_mode_in_db(db_path: &std::path::Path) {
    let db = factory_core::ProjectDatabase::open(db_path).unwrap();
    let mut prefs = db
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty);
    prefs.demo_mode = true;
    db.save_preferences(&prefs).unwrap();
}

/// Starts the app in Demo Mode on `db_path`, with an empty `PATH` so nothing it looks up
/// (`gh`, agent CLIs) comes from this machine.
pub fn start_with_demo_db(db_path: PathBuf) -> Headless {
    without_builtin_modules();
    look_for_relay_flag();
    enable_demo_mode_in_db(&db_path);
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_path_env(
        db_path,
        OsString::new(),
    ));
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Issues resolved").unwrap();
    app
}

/// Starts the app with its menu bar popover open, on `db_path`.
pub fn start_menubar_popover(db_path: PathBuf) -> Headless {
    without_builtin_modules();
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_menubar_popover(db_path));
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    Headless::start(config).unwrap()
}

/// Writes an executable script named `name` into `dir`, for a fake helper CLI such as `gh`.
#[cfg(unix)]
pub fn write_fake_cli(dir: &std::path::Path, name: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

pub fn isolated_home_environment(temp: &std::path::Path) -> factory_core::HomeEnvironment {
    factory_core::HomeEnvironment {
        env_override: None,
        default_root: temp.join("home").join("Bruk"),
        locator_path: temp.join("support").join("Bruk").join("location"),
        legacy_database_paths: vec![
            temp.join("support")
                .join("software-factory")
                .join("factory.db"),
        ],
    }
}

pub fn start_with_home_environment(environment: factory_core::HomeEnvironment) -> Headless {
    without_builtin_modules();
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_home_environment(
        environment,
        OsString::new(),
    ));
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    Headless::start(config).unwrap()
}

/// Creates a git repository with one commit on `trunk` to clone from.
pub fn init_origin_repo(origin: &std::path::Path) -> PathBuf {
    use std::process::{Command, Stdio};

    std::fs::create_dir_all(origin).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(origin)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success(),
            "git {args:?} failed"
        );
    };
    git(&["init", "-b", "trunk"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(origin.join("README.md"), "# billing-api\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    origin.to_path_buf()
}

/// The events the app at `db_path` saved of run `run_id`, oldest first (BRUK-165), with their
/// sequence numbers and when the app received them.
pub fn saved_run_history(
    db_path: &std::path::Path,
    run_id: &str,
) -> Vec<(u64, i64, factory_core::RunnerEvent)> {
    factory_core::ProjectDatabase::open(db_path)
        .unwrap()
        .list_run_events(run_id)
        .unwrap()
        .into_iter()
        .map(|saved| {
            let event = factory_core::RunnerEvent::from_history_json(&saved.event_json)
                .unwrap_or_else(|err| panic!("{err}: {}", saved.event_json));
            (saved.seq, saved.at_ms, event)
        })
        .collect()
}

/// Waits up to ten seconds for the history the app at `db_path` saved of `run` to rebuild the
/// view saved with it (BRUK-165), but for what changed in each file of its diff, which the history
/// leaves out. A run's events are written on a thread of their own, so its last ones can land
/// just after its record.
pub fn assert_view_rebuilds_from_history(
    db_path: &std::path::Path,
    run: &factory_core::PersistedWorkflowRun,
) {
    let mut saved = run.view.clone();
    saved.diffs = saved
        .diffs
        .iter()
        .map(factory_core::DiffFileChange::without_contents)
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let history: Vec<factory_core::RunnerEvent> = saved_run_history(db_path, &run.id)
            .into_iter()
            .map(|(_, _, event)| event)
            .collect();
        let rebuilt = factory_core::runner::run_view_from_history(
            &run.project_name,
            &run.workflow_name,
            run.run_number,
            &history,
        );
        if rebuilt == saved {
            return;
        }
        if std::time::Instant::now() >= deadline {
            assert_eq!(
                rebuilt,
                saved,
                "run #{}'s view, rebuilt from its history of {} events",
                run.run_number,
                history.len()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
