#![allow(dead_code)]

use std::{
    cell::RefCell,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, Once, PoisonError, mpsc},
};

use factory_module_api::Module;
use nsh_core::{
    ApproxTextEngine, Points, ViewKind,
    element::{Registry, Root},
    platform::{Idiom, Os},
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

mod app;
mod layout;
mod menu;
pub use app::App;
pub use factory_store::AppEvent;
#[allow(unused_imports)]
pub use menu::ApplicationMenu;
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
///
/// It also has the app hand over its Bruk's account of its work in flight, for its steps to wait
/// on, and a feed of its events, for [`wait_for_event`]: see [`bruk_app`].
fn load_test_modules(config: &mut EngineConfig) -> BrukHandedOver {
    let modules = MODULES
        .with(|in_place| in_place.borrow().clone())
        .unwrap_or_else(factory_store::offline_builtin_modules);
    let mut modules_in_place = Registry::new();
    modules_in_place.setup(move || factory_store::replace_builtin_modules(modules.clone()));
    config.ui_sets.push(modules_in_place);
    hand_over_bruk(config)
}

/// Where the app a start helper starts hands over its Bruk's account of its work in flight, and a
/// feed of its Bruk's events.
pub struct BrukHandedOver(mpsc::Receiver<(factory_store::WorkInFlight, factory_store::EventFeed)>);

/// Has the app `config` starts hand over its Bruk's account of its work in flight, and a feed of
/// its events, which its engine makes in its own Bruk as the app starts (a UI set's setup): before
/// anything has happened, so the feed hears every event the app publishes.
fn hand_over_bruk(config: &mut EngineConfig) -> BrukHandedOver {
    let (sent, handed_over) = mpsc::channel();
    let mut handing_over = Registry::new();
    handing_over.setup(move || {
        let _ = sent.send((
            factory_store::work_in_flight(),
            factory_store::app_events().feed(),
        ));
    });
    config.ui_sets.push(handing_over);
    BrukHandedOver(handed_over)
}

/// The app `app` runs, whose Bruk handed over to `bruk` its account of its work in flight, for its
/// steps to wait on ([`App::wait_until_idle`]), and a feed of its events ([`wait_for_event`]).
fn bruk_app(app: Headless, bruk: BrukHandedOver) -> App {
    let (work, events) = bruk
        .0
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the app hands over its Bruk's work in flight and events as it starts");
    App::of_bruk(app, work, events)
}

/// Waits for the app to publish an event `matches` takes, one that came already counting, then for
/// the engine to finish the change it came with, so what it changed is on the test's copy of the
/// screen: [`App::wait_for_event`]. Gives the event, and fails the test, saying what came instead,
/// when none does within 10 s.
///
/// Wait for an event where what the test waits for is work whose end the screen shows before it is
/// done, or doesn't show at all: a run saved as it ended, an agent's check landing, a label changed
/// on an issue, the module host starting. Wait for the screen where it is what the test checks.
pub fn wait_for_event(app: &mut App, matches: impl FnMut(&AppEvent) -> bool) -> AppEvent {
    app.wait_for_event(std::time::Duration::from_secs(10), matches)
        .unwrap_or_else(|failure| panic!("{failure}"))
}

/// Waits for the app to save run #`number` as `status` ([`AppEvent::RunSaved`]), as it does once
/// the run's end has landed, and for what that changed to be drawn ([`wait_for_event`]). Gives the
/// run's id.
pub fn wait_for_run_saved(
    app: &mut App,
    number: u32,
    status: factory_core::RunExecutionState,
) -> String {
    wait_for_saved_run_matching(app, |n, state| n == number && state == status)
}

/// A run can check out a worktree and execute several commands before reaching a gate or
/// saving its result. Allow the same time for this work whether waiting on a view or an event.
pub const RUN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits for the first saved run matching `saved` and gives its id.
pub fn wait_for_saved_run_matching(
    app: &mut App,
    saved: impl Fn(u32, factory_core::RunExecutionState) -> bool,
) -> String {
    let saved = app
        .wait_for_event(RUN_WAIT, |event| {
            matches!(
                event,
                AppEvent::RunSaved { number, status, .. } if saved(*number, *status)
            )
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    let AppEvent::RunSaved { run_id, .. } = saved else {
        unreachable!("the wait takes only a run saved");
    };
    run_id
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

pub fn start_with_db(db_path: PathBuf) -> App {
    start_with_db_and_path_env(db_path, OsString::new())
}

/// Starts the app on `db_path`, looking helper CLIs such as `gh` up on `path_env`.
pub fn start_with_db_and_path_env(db_path: PathBuf, path_env: OsString) -> App {
    let (config, work) = db_config(db_path, path_env);
    let mut app = bruk_app(Headless::start(config).unwrap(), work);
    app.wait_for("Dashboard").unwrap();
    app
}

/// [`start_with_db`], with the app keeping its secrets in `store`, such as one that says why the
/// Keychain can't be reached, in place of a new in-memory store of its own. The app's engine puts
/// it in place in its own Bruk before the app starts (a UI set's setup), as it does the modules.
pub fn start_with_db_and_secret_store(
    db_path: PathBuf,
    store: Arc<dyn factory_core::secrets::SecretStore>,
) -> App {
    start_with_db_path_and_secret_store(db_path, OsString::new(), store)
}

pub fn start_with_db_path_and_secret_store(
    db_path: PathBuf,
    path_env: OsString,
    store: Arc<dyn factory_core::secrets::SecretStore>,
) -> App {
    let (mut config, work) = db_config(db_path, path_env);
    let mut store_in_place = Registry::new();
    store_in_place.setup(move || factory_store::replace_secret_store(Arc::clone(&store)));
    config.ui_sets.push(store_in_place);
    let mut app = bruk_app(Headless::start(config).unwrap(), work);
    app.wait_for("Dashboard").unwrap();
    app
}

/// [`start_with_db`], recording the panics on the app's UI thread.
pub fn start_with_db_watching_panics(db_path: PathBuf) -> (App, EnginePanics) {
    let (config, work) = db_config(db_path, OsString::new());
    let (mut app, panics) = EnginePanics::start(config, work);
    app.wait_for("Dashboard").unwrap();
    (app, panics)
}

fn db_config(db_path: PathBuf, path_env: OsString) -> (EngineConfig, BrukHandedOver) {
    look_for_relay_flag();
    bruk_config(factory_app::root_with_db_path_and_path_env(
        db_path, path_env,
    ))
}

/// Starts a custom window with the same test modules and work tracking as the full app.
pub fn start_window(root: Root, setup: impl Fn() + Send + Sync + 'static) -> App {
    start_window_with(root, setup, |_| {})
}

pub fn start_window_with(
    root: Root,
    setup: impl Fn() + Send + Sync + 'static,
    configure: impl FnOnce(&mut EngineConfig),
) -> App {
    let (mut config, work) = bruk_config(root);
    configure(&mut config);
    let mut registry = Registry::new();
    registry.setup(setup);
    config.ui_sets.push(registry);
    bruk_app(Headless::start(config).unwrap(), work)
}

fn bruk_config(root: Root) -> (EngineConfig, BrukHandedOver) {
    let mut config = EngineConfig::new(root);
    let work = load_test_modules(&mut config);
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    (config, work)
}

/// Runs `config`'s app as it runs on a Mac: a desktop app, where a press outside a field ends its
/// editing. The engine starts from a phone otherwise, whatever the system.
pub fn on_a_mac(config: &mut EngineConfig) {
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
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
    /// Starts `config`'s app, which hands over its Bruk's work in flight and events to `bruk`,
    /// recording the panics on its engine thread. The apps other tests start meanwhile have engine
    /// threads of their own, whose panics it leaves out.
    pub fn start(config: EngineConfig, bruk: BrukHandedOver) -> (App, EnginePanics) {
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
        (bruk_app(app, bruk), panics)
    }

    /// The panics so far, as Rust prints them.
    pub fn all(&self) -> Vec<String> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Headless has no desktop window manager. Check the drag region sent
/// to the platform as the native title bar mounts.
pub fn watch_title_bar(app: &mut App, bar: &'static str) -> impl Fn() + use<> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let seen = Arc::new(AtomicBool::new(false));
    let observed = seen.clone();
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let nsh_core::MountItem::ViewProps { props, .. } = item
                && props.test_id.as_deref() == Some(bar)
            {
                observed.store(props.window_drag == Some(true), Ordering::Relaxed);
            }
        }
    });
    move || assert!(seen.load(Ordering::Relaxed), "{bar} should drag the window")
}

/// The native window root for reporting a platform event to a particular window.
pub fn window_holding(app: &App, selector: &str) -> nsh_core::NodeId {
    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let mut id = screen
        .id(selector)
        .unwrap_or_else(|err| panic!("{selector}: {err}"));
    // The window's root, which the core makes a modal's.
    loop {
        let node = nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap_or_else(|| panic!("{selector} isn't in a window of the app's own"));
        if node.kind == ViewKind::Modal {
            break node.id;
        }
        id = node.parent;
    }
}

/// Lays out the window of the app's own that holds the view `selector` names at `size`, as when
/// the user resizes it: the platform gives the app the window's new size. The headless model of the
/// windows has no step for that, so the window's state (`Headless::window_state`) keeps the size it
/// opened at, and a change the model reports later (a move of the focus) lays it out at that size
/// again.
pub fn resize_window_holding(app: &mut App, selector: &str, size: Size<Points>) {
    let root = window_holding(app, selector);
    app.engine()
        .control()
        .set_root_size(root, size, Default::default());
    app.settle();
}

/// Lays the Settings window out `width` points wide, at its usual height, as when the user resizes
/// it ([`resize_window_holding`]): it opens 1040 points wide and goes down to 760.
pub fn resize_settings(app: &mut App, width: f32) {
    resize_window_holding(app, "id:prefs-surface", Size::new(px(width), px(740.0)));
}

/// Opens Settings and selects the Providers tab.
pub fn open_provider_settings(app: &mut App) {
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-providers").unwrap();
}

/// Presses an agent's row in Preferences, once the launch-time agent checks have landed, and waits
/// for that agent's detail pane to show `pane`.
pub fn select_provider(app: &mut App, row: &str, pane: &str) {
    app.wait_for(row).unwrap();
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
pub fn start_with_demo_db(db_path: PathBuf) -> App {
    look_for_relay_flag();
    enable_demo_mode_in_db(&db_path);
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_path_env(
        db_path,
        OsString::new(),
    ));
    let work = load_test_modules(&mut config);
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    let mut app = bruk_app(Headless::start(config).unwrap(), work);
    app.wait_for("Work items processed").unwrap();
    app
}

/// Starts the app with its menu bar popover open, on `db_path`.
pub fn start_menubar_popover(db_path: PathBuf) -> App {
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_db_path_and_menubar_popover(db_path));
    let work = load_test_modules(&mut config);
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    bruk_app(Headless::start(config).unwrap(), work)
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
        cache_dir: temp.join("caches").join("dev.frithuz.bruk"),
    }
}

pub fn start_with_home_environment(environment: factory_core::HomeEnvironment) -> App {
    start_with_home_environment_and_secret_store(
        environment,
        Arc::new(factory_core::secrets::MemoryStore::new()),
    )
}

/// [`start_with_home_environment`], with the app keeping its secrets in `store`, as
/// [`start_with_db_and_secret_store`] does.
pub fn start_with_home_environment_and_secret_store(
    environment: factory_core::HomeEnvironment,
    store: Arc<dyn factory_core::secrets::SecretStore>,
) -> App {
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_home_environment(
        environment,
        OsString::new(),
    ));
    let work = load_test_modules(&mut config);
    let mut store_in_place = Registry::new();
    store_in_place.setup(move || factory_store::replace_secret_store(Arc::clone(&store)));
    config.ui_sets.push(store_in_place);
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    bruk_app(Headless::start(config).unwrap(), work)
}

pub fn start_with_launch(launch: factory_config::profile::Launch) -> App {
    look_for_relay_flag();
    let mut config = EngineConfig::new(factory_app::root_with_launch(launch));
    let work = load_test_modules(&mut config);
    on_a_mac(&mut config);
    config.viewport = Size::new(px(1360.0), px(920.0));
    config.clock = manual_clock();
    bruk_app(Headless::start(config).unwrap(), work)
}

/// The file macOS keeps the icon of the folder `root` in, there while the folder has one of its own.
pub fn folder_icon_file(root: &std::path::Path) -> PathBuf {
    root.join("Icon\r")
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

/// Asserts that the history `app`, on `db_path`, saved of `run` rebuilds the view saved with it
/// (BRUK-165), but for what changed in each file of its diff, which the history leaves out. A
/// run's events are written on a thread of their own, so its last ones can land just after its
/// record: this waits for the app to be idle first, which they count in.
pub fn assert_view_rebuilds_from_history(
    app: &mut App,
    db_path: &std::path::Path,
    run: &factory_core::PersistedWorkflowRun,
) {
    app.wait_until_idle().unwrap();
    assert_saved_view_rebuilds_from_history(db_path, run);
}

/// [`assert_view_rebuilds_from_history`], for an app that has quit, which wrote every event of
/// its runs' histories as it did.
pub fn assert_saved_view_rebuilds_from_history(
    db_path: &std::path::Path,
    run: &factory_core::PersistedWorkflowRun,
) {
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
    let mut rebuilt = factory_core::runner::run_view_from_history(
        &run.project_name,
        &run.workflow_name,
        run.run_number,
        &history,
    );
    // Account labels stay out of the public event stream. Recover them from
    // the independent local checkpoint, as restart recovery does.
    let db = factory_core::ProjectDatabase::open(db_path).unwrap();
    rebuilt.accounts = db
        .workflow_journal(run.project_id, &run.id)
        .unwrap()
        .and_then(|journal| journal.checkpoint().host().accounts.clone());
    assert_eq!(
        rebuilt,
        saved,
        "run #{}'s view, rebuilt from its history of {} events",
        run.run_number,
        history.len()
    );
}
