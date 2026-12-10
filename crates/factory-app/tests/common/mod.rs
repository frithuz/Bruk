#![allow(dead_code)]

use std::{
    cell::RefCell,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, Once, PoisonError},
};

use factory_module_api::Module;
use nsh_core::{
    ApproxTextEngine, Points, ViewKind,
    element::Registry,
    platform::Os,
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

mod layout;
// Not every test file reads the layout.
#[allow(unused_imports)]
pub use layout::{Edges, Layout, text_reading};

thread_local! {
    /// The modules the apps this test starts load in place of Bruk's built-in ones, while it holds
    /// the [`ModulesInPlace`] that put them there.
    static MODULES: RefCell<Option<Vec<Arc<dyn Module>>>> = const { RefCell::new(None) };
}

/// Modules a test put in place of Bruk's built-in ones ([`use_modules`]), in every app it starts
/// while it holds this. Each test runs on a thread of its own, so tests running side by side give
/// their apps modules of their own.
#[must_use = "the modules are in place only while this is held"]
pub struct ModulesInPlace(());

impl Drop for ModulesInPlace {
    fn drop(&mut self) {
        MODULES.with(|in_place| in_place.borrow_mut().take());
    }
}

/// Puts `modules` in place of Bruk's built-in modules in every app this test starts while it holds
/// what this returns.
pub fn use_modules(modules: Vec<Arc<dyn Module>>) -> ModulesInPlace {
    MODULES.with(|in_place| *in_place.borrow_mut() = Some(modules));
    ModulesInPlace(())
}

/// Has the app `config` starts load the modules this test put in place ([`use_modules`]), or else
/// only the built-in modules that reach nothing until asked to (GitHub Issues, which runs `gh` from
/// the test's own PATH): Bruk's real agent modules stay out, since their status checks reach the
/// ACP Registry over the network. The app's engine puts them in place in its own Bruk before the
/// app starts (a UI set's setup), so the apps other tests start meanwhile keep theirs.
fn load_test_modules(config: &mut EngineConfig) {
    let modules = MODULES
        .with(|in_place| in_place.borrow().clone())
        .unwrap_or_else(factory_store::offline_builtin_modules);
    let mut modules_in_place = Registry::new();
    modules_in_place.setup(move || factory_store::replace_builtin_modules(modules.clone()));
    config.ui_sets.push(modules_in_place);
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

/// [`start_with_db`], with the app keeping its secrets in `store`, such as one that says why the
/// Keychain can't be reached, in place of a new in-memory store of its own. The app's engine puts
/// it in place in its own Bruk before the app starts (a UI set's setup), as it does the modules.
pub fn start_with_db_and_secret_store(
    db_path: PathBuf,
    store: Arc<dyn factory_core::secrets::SecretStore>,
) -> Headless {
    let mut config = db_config(db_path, OsString::new());
    let mut store_in_place = Registry::new();
    store_in_place.setup(move || factory_store::replace_secret_store(Arc::clone(&store)));
    config.ui_sets.push(store_in_place);
    let mut app = Headless::start(config).unwrap();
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
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_path_env(
        db_path, path_env,
    ));
    load_test_modules(&mut config);
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    config
}

/// The clock every app a test starts runs on: a manual one, standing at the time the test starts
/// it, which moves only while a step waits for something (`Headless::wait_for`, `wait_until`,
/// `next_frame`) or when the test moves it. A step is done as soon as the app is idle, rather than
/// once it has drawn nothing for 100 ms of real time as on the system's clock, and timers come due
/// as the waits move the clock, without waiting for them in real time.
pub fn manual_clock() -> nsh_engine::Clock {
    nsh_engine::Clock::manual(factory_types::system_time_now())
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

/// Waits for the work the apps in this process run on worker threads to finish and apply their
/// answers (`factory_store::wait_for_background_jobs`: an agent's status check, a settings page
/// read or saved, secrets deleted), and for `app` to draw what they changed, again while drawing
/// it starts more (a page that shows reads itself). What the test does next then acts on the
/// screen as it stays.
///
/// Never call it while a fake holds such a job until the test lets it go: it would wait for it.
pub fn settle_background_jobs(app: &mut Headless) {
    // Bounded, for an app that keeps drawing (an animation).
    for _ in 0..8 {
        factory_store::wait_for_background_jobs();
        let applied = app.applied();
        app.settle();
        if app.applied() == applied {
            return;
        }
    }
}

/// Lays out the window of the app's own that holds the view `selector` names at `size`, as when
/// the user resizes it: the platform gives the app the window's new size. The headless model of the
/// windows has no step for that, so the window's state (`Headless::window_state`) keeps the size it
/// opened at, and a change the model reports later (a move of the focus) lays it out at that size
/// again.
pub fn resize_window_holding(app: &mut Headless, selector: &str, size: Size<Points>) {
    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let mut id = screen
        .id(selector)
        .unwrap_or_else(|err| panic!("{selector}: {err}"));
    // The window's root, which the core makes a modal's.
    let root = loop {
        let node = nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap_or_else(|| panic!("{selector} isn't in a window of the app's own"));
        if node.kind == ViewKind::Modal {
            break node.id;
        }
        id = node.parent;
    };
    app.engine()
        .control()
        .set_root_size(root, size, Default::default());
    app.settle();
}

/// Lays the Settings window out `width` points wide, at its usual height, as when the user resizes
/// it ([`resize_window_holding`]): it opens 860 points wide and goes down to 760.
pub fn resize_settings(app: &mut Headless, width: f32) {
    resize_window_holding(app, "id:prefs-surface", Size::new(px(width), px(740.0)));
}

/// Presses an agent's row in Preferences, once the launch-time agent checks have landed, and waits
/// for that agent's detail pane to show `pane`.
pub fn select_provider(app: &mut Headless, row: &str, pane: &str) {
    app.wait_for(row).unwrap();
    settle_background_jobs(app);
    app.press(row).unwrap();
    app.wait_for(pane).unwrap();
}

/// A named pipe (`mkfifo`) a shell step waits on, with `read _ < path`, until the test lets it
/// go, rather than sleeping a set time or looking for a file over and over. Dropped before it was
/// opened, it lets go of a step still waiting, so a test that fails leaves none behind.
pub struct Gate {
    path: PathBuf,
    opened: std::cell::Cell<bool>,
}

impl Gate {
    pub fn new(path: PathBuf) -> Self {
        make_fifo(&path);
        Self {
            path,
            opened: std::cell::Cell::new(false),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Lets the step waiting at the gate go, waiting for it to come to the gate first.
    pub fn open(&self) {
        self.opened.set(true);
        std::fs::write(&self.path, "\n").unwrap();
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        if self.opened.get() {
            return;
        }
        // Writing waits for a step to read, which one that never started or was stopped never
        // does: a thread of its own waits, for as long as the test process lasts.
        let path = self.path.clone();
        std::thread::spawn(move || {
            let _ = std::fs::write(path, "\n");
        });
    }
}

/// Makes a named pipe at `path`.
pub fn make_fifo(path: &std::path::Path) {
    let made = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", path.display());
}

/// Makes a named pipe at `path` and reads it on a thread of its own: what was written to it comes
/// once every process that opened it to write has closed it, or ended.
pub fn read_fifo_in_background(path: &std::path::Path) -> std::sync::mpsc::Receiver<String> {
    make_fifo(path);
    let (sent, read) = std::sync::mpsc::channel();
    let path = path.to_owned();
    std::thread::spawn(move || {
        let _ = sent.send(std::fs::read_to_string(path).unwrap_or_default());
    });
    read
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
    look_for_relay_flag();
    enable_demo_mode_in_db(&db_path);
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_path_env(
        db_path,
        OsString::new(),
    ));
    load_test_modules(&mut config);
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Issues resolved").unwrap();
    app
}

/// Starts the app with its menu bar popover open, on `db_path`.
pub fn start_menubar_popover(db_path: PathBuf) -> Headless {
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_menubar_popover(db_path));
    load_test_modules(&mut config);
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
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
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_home_environment(
        environment,
        OsString::new(),
    ));
    load_test_modules(&mut config);
    config.environment.os = Os::MacOs;
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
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

/// Asserts that the history the app at `db_path` saved of `run` rebuilds the view saved with it
/// (BRUK-165), but for what changed in each file of its diff, which the history leaves out. A
/// run's events are written on a thread of their own, so its last ones can land just after its
/// record: this waits for them first (`factory_store::flush_run_history`).
pub fn assert_view_rebuilds_from_history(
    db_path: &std::path::Path,
    run: &factory_core::PersistedWorkflowRun,
) {
    factory_store::flush_run_history();
    let mut saved = run.view.clone();
    saved.diffs = saved
        .diffs
        .iter()
        .map(factory_core::DiffFileChange::without_contents)
        .collect();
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
    assert_eq!(
        rebuilt,
        saved,
        "run #{}'s view, rebuilt from its history of {} events",
        run.run_number,
        history.len()
    );
}
