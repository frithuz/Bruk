//! Resetting Bruk in Settings › Advanced (BRUK-267). A reset stops every child process Bruk
//! started, as quitting does, so it gets a test binary of its own rather than running beside other
//! tests' runs. What it does to agents' logins and chats is in `agent_modules_flows.rs`, with the
//! fake agents.
#![cfg(unix)]

mod common;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use factory_core::secrets::{
    EnvScope, Exposure, MemoryStore, SecretError, SecretKind, SecretRecord, SecretStore, Sharing,
    StoreStatus, keychain_account_key,
};
use factory_core::storage::TwoStoreSecrets;
use factory_core::{HomeEnvironment, ProjectDatabase};
use nsh_core::Command as ViewCommand;
use tempfile::TempDir;

use common::*;

const WAIT: Duration = Duration::from_secs(30);

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn put(path: PathBuf, content: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

fn repository(path: PathBuf) -> PathBuf {
    put(path.join("README.md"), "# demo\n");
    git(&path, &["init", "--quiet", "-b", "main"]);
    git(&path, &["config", "user.name", "Test"]);
    git(&path, &["config", "user.email", "test@example.com"]);
    git(&path, &["config", "commit.gpgsign", "false"]);
    git(&path, &["add", "."]);
    git(&path, &["commit", "--quiet", "-m", "init"]);
    path
}

/// A worktree of `repository` at `path`, with a change that was never committed.
fn changed_worktree(repository: &Path, path: PathBuf, branch: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    git(
        repository,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            branch,
            path.to_str().unwrap(),
        ],
    );
    put(path.join("unsaved.txt"), "never committed");
    path
}

/// A Bruk folder people have used, remembered from first-launch setup: a linked project and a
/// cloned one, worktrees of a run and a chat, an installed agent linked to the user's own login,
/// secrets, a downloaded update, and a file of the user's own.
struct UsedBruk {
    temp: TempDir,
    environment: HomeEnvironment,
    root: PathBuf,
    keychain: Arc<MemoryStore>,
    linked: PathBuf,
    cloned: PathBuf,
    run_worktree: PathBuf,
    chat_worktree: PathBuf,
    /// Files a reset deletes.
    goes: Vec<PathBuf>,
    /// Files a reset keeps, each with what it holds.
    stays: Vec<(PathBuf, &'static str)>,
}

impl UsedBruk {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let environment = isolated_home_environment(temp.path());
        let root = temp.path().join("Data").join("Bruk");
        let keychain = Arc::new(MemoryStore::new());
        let home = environment.set_up(root.to_str().unwrap()).unwrap().home;

        let linked = repository(temp.path().join("code").join("api"));
        let cloned = repository(home.projects_dir().join("web"));
        let run_worktree = changed_worktree(
            &linked,
            home.run_dir("run-1").join("worktree"),
            "bruk/run-1",
        );
        let chat_worktree = changed_worktree(
            &cloned,
            home.chat_dir("chat-1").join("worktree"),
            "bruk/chat-1",
        );
        let db = ProjectDatabase::open(home.database_path()).unwrap();
        db.register_project("api", &linked, "main", "").unwrap();
        db.register_project("web", &cloned, "main", "").unwrap();
        db.create_keychain_secret(
            keychain.as_ref(),
            SecretRecord::new_keychain(
                "API_TOKEN",
                SecretKind::Env {
                    scope: EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    exposure: Exposure::AgentAndSteps,
                },
                100,
            ),
            &"token-value".to_owned().into(),
            None,
        )
        .unwrap();
        let of_module = keychain_account_key(
            &db.ensure_db_instance_id().unwrap(),
            "module:bruk.claude:api-key",
        );
        for item in [of_module.as_str(), "another-database:secret-1"] {
            keychain
                .set(item, "Bruk", &"value".to_owned().into())
                .unwrap();
        }

        let users_login = put(temp.path().join("codex").join("auth.json"), "login");
        let codex_home = home.modules_dir().join("bruk.codex/data/codex-home");
        std::fs::create_dir_all(&codex_home).unwrap();
        symlink(&users_login, codex_home.join("auth.json")).unwrap();
        let goes = vec![
            put(
                home.modules_dir()
                    .join("bruk.claude/data/home/.credentials.json"),
                "{}",
            ),
            put(home.run_dir("run-1").join("bundles/0/step.json"), "{}"),
            put(home.chat_dir("chat-1").join("attachments/shot.png"), "png"),
            put(environment.cache_dir.join("updates/download-1.tar.gz"), "x"),
        ];
        let stays = vec![
            (users_login, "login"),
            (put(root.join("notes.txt"), "mine"), "mine"),
            (
                put(linked.join(".agents/bruk/workflows/ours.yaml"), "id: ours"),
                "id: ours",
            ),
            (run_worktree.join("unsaved.txt"), "never committed"),
            (chat_worktree.join("unsaved.txt"), "never committed"),
        ];
        Self {
            temp,
            environment,
            root,
            keychain,
            linked,
            cloned,
            run_worktree,
            chat_worktree,
            goes,
            stays,
        }
    }

    fn start(&self) -> App {
        let mut app = start_with_home_environment_and_secret_store(
            self.environment.clone(),
            Arc::clone(&self.keychain) as Arc<dyn SecretStore>,
        );
        app.wait_for("Dashboard").unwrap();
        app
    }

    fn database(&self) -> PathBuf {
        self.root.join("bruk.db")
    }

    fn projects(&self) -> Vec<String> {
        project_names(&self.database())
    }

    fn assert_all_there(&self) {
        for path in &self.goes {
            assert!(path.exists(), "{} went", path.display());
        }
        self.assert_peoples_work_stays();
        assert_eq!(self.projects(), ["api", "web"]);
        assert!(self.environment.locator_path.exists());
    }

    fn assert_peoples_work_stays(&self) {
        for (path, holds) in &self.stays {
            assert_eq!(
                &std::fs::read_to_string(path).unwrap_or_default(),
                holds,
                "{}",
                path.display()
            );
        }
        for (worktree, of, branch) in [
            (&self.run_worktree, &self.linked, "bruk/run-1"),
            (&self.chat_worktree, &self.cloned, "bruk/chat-1"),
        ] {
            assert_eq!(git(worktree, &["branch", "--show-current"]), branch);
            assert_eq!(git(worktree, &["status", "--porcelain"]), "?? unsaved.txt");
            assert!(git(of, &["worktree", "list"]).contains(branch));
        }
        assert_eq!(git(&self.cloned, &["status", "--porcelain"]), "");
    }

    fn assert_bruks_data_gone(&self) {
        for path in &self.goes {
            assert!(!path.exists(), "{} is still there", path.display());
        }
        assert!(!self.root.join("modules").exists());
        assert!(!self.environment.cache_dir.exists());
        assert_eq!(self.keychain.keys(), ["another-database:secret-1"]);
    }
}

fn project_names(database: &Path) -> Vec<String> {
    let mut names: Vec<String> = ProjectDatabase::open(database)
        .unwrap()
        .list_projects()
        .unwrap()
        .into_iter()
        .map(|project| project.name)
        .collect();
    names.sort();
    names
}

fn open_advanced(app: &mut App) {
    app.press_key("mod+,").unwrap();
    app.wait_for_within("id:prefs-tab-advanced", WAIT).unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for_within("id:prefs-reset-bruk", WAIT).unwrap();
}

/// Presses Reset Bruk… and then Reset Bruk.
fn ask_and_confirm(app: &mut App) {
    open_advanced(app);
    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_until_idle().unwrap();
    app.clear_commands();
    app.press("id:prefs-reset-bruk-confirm").unwrap();
}

fn scrolled(app: &App) -> bool {
    app.screen()
        .commands()
        .iter()
        .any(|(_, command)| matches!(command, ViewCommand::ScrollTo { .. }))
}

/// Waits for the reset to stop, and checks that it says why.
fn wait_for_failure(app: &mut App, says: &str) {
    app.wait_for_within("id:prefs-reset-bruk-failure", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(
        app.screen().matches(&text_reading(says)).unwrap(),
        "the reset doesn't say {says:?}"
    );
}

#[test]
fn a_reset_asks_first_then_leaves_a_new_install_and_everyones_work() {
    let bruk = UsedBruk::new();
    let mut app = bruk.start();
    app.wait_for("api").unwrap();
    open_advanced(&mut app);
    // It's apart from the reset of the settings, which stays.
    assert!(app.shows("Reset Settings to Defaults"));
    assert!(app.shows("Reset Bruk…"));
    // Bruk's icon on its folder goes too.
    if cfg!(target_os = "macos") {
        app.press("role:switch[Bruk icon in Finder]").unwrap();
        app.wait_until_idle().unwrap();
        assert!(folder_icon_file(&bruk.root).exists());
    }

    // Asked for, it says what goes, what stays and where, and nothing goes until it's confirmed.
    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for("Reset Bruk? This can't be undone.").unwrap();
    let shown = |path: &Path| factory_core::display_with_tilde(path);
    for says in [
        format!(
            "Bruk's database, with your projects, chats, runs and settings: {}",
            shown(&bruk.database())
        ),
        "The secrets Bruk and its modules keep in the Keychain for this database".to_owned(),
        format!(
            "Local modules, their data, installed agents and Bruk-only logins in {}",
            shown(&bruk.root.join("modules"))
        ),
        format!(
            "Worktrees of runs and chats, with their branches and uncommitted changes: {} and {}",
            shown(&bruk.root.join("runs")),
            shown(&bruk.root.join("chats"))
        ),
        "Values in your secret managers".to_owned(),
        "If you add a project again, the worktrees its runs left are cleaned up as usual, after the days set in Log retention.".to_owned(),
    ] {
        assert!(
            app.screen().matches(&text_reading(&says)).unwrap(),
            "the confirmation doesn't say {says:?}"
        );
    }
    app.press("id:prefs-reset-bruk-cancel").unwrap();
    app.wait_for("id:prefs-reset-bruk").unwrap();
    bruk.assert_all_there();

    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for("id:prefs-reset-bruk-confirm").unwrap();
    app.press("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_for_within("id:home-setup-root", WAIT).unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.shows("id:prefs-tab-advanced"));
    assert!(!app.shows("Dashboard"));
    bruk.assert_bruks_data_gone();
    for name in ["bruk.db", "bruk.db-journal", "bruk.db-wal", "bruk.db-shm"] {
        assert!(!bruk.root.join(name).exists(), "{name} is still there");
    }
    assert!(!bruk.environment.locator_path.exists());
    assert!(!folder_icon_file(&bruk.root).exists());
    bruk.assert_peoples_work_stays();

    // The same folder set up again has nothing of before in it.
    app.clear("id:home-setup-root").unwrap();
    app.type_text("id:home-setup-root", &bruk.root.display().to_string())
        .unwrap();
    app.press("id:home-setup-continue").unwrap();
    app.wait_for(&format!("Bruk folder ready at {}", shown(&bruk.root)))
        .unwrap();
    app.wait_for("id:dashboard-empty-register-project").unwrap();
    app.wait_until_idle().unwrap();
    let db = ProjectDatabase::open(bruk.database()).unwrap();
    assert!(db.list_projects().unwrap().is_empty());
    assert!(db.list_secrets().unwrap().is_empty());
    assert!(db.list_chat_sessions().unwrap().is_empty());
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
    assert_eq!(bruk.keychain.keys(), ["another-database:secret-1"]);
    bruk.assert_peoples_work_stays();
}

/// Cancel gets first focus. Both Cancel and Escape restore the button
/// that opened the dialog without touching the database.
#[test]
fn the_reset_dialog_returns_focus_and_fits_the_narrowest_window() {
    let bruk = UsedBruk::new();
    let mut app = bruk.start();
    open_advanced(&mut app);
    app.tab_to("id:prefs-reset-bruk");
    app.press_key("space").unwrap();
    app.wait_for("role:dialog[Reset Bruk? This can't be undone.]")
        .unwrap();
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:prefs-reset-bruk-panel", WAIT)
        .unwrap();
    bruk.assert_all_there();

    app.press_key("space").unwrap();
    app.wait_for("id:prefs-reset-bruk-panel").unwrap();
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());
    let panel = "id:prefs-reset-bruk-panel";
    layout.assert_within_sides(panel, "id:prefs-surface");
    for inner in [
        "id:prefs-reset-bruk-goes",
        "id:prefs-reset-bruk-stays",
        "id:prefs-reset-bruk-cancel",
        "id:prefs-reset-bruk-confirm",
    ] {
        layout.assert_inside(inner, panel);
    }
    layout.assert_one_line("id:prefs-reset-bruk-confirm >> text:Reset Bruk");
    app.press_key("escape").unwrap();
    app.wait_for_gone(panel, WAIT).unwrap();
    bruk.assert_all_there();
    app.press_key("space").unwrap();
    app.wait_for(panel).unwrap();
    app.press_key("escape").unwrap();
}

#[test]
fn a_locked_keychain_stops_the_reset_before_anything_goes() {
    let bruk = UsedBruk::new();
    let mut app = bruk.start();
    bruk.keychain.set_status(StoreStatus::Locked);
    let items = bruk.keychain.len();

    ask_and_confirm(&mut app);
    wait_for_failure(
        &mut app,
        "Nothing was deleted: the Keychain is locked, or Bruk was refused access to it, so Bruk couldn't delete its secrets there. Unlock the Keychain, then reset Bruk again.",
    );
    bruk.assert_all_there();
    assert_eq!(bruk.keychain.len(), items);
    // Bruk is still open on its folder, behind Settings.
    assert!(app.shows("Dashboard"));

    bruk.keychain.set_status(StoreStatus::Available);
    app.press("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_for_within("id:home-setup-root", WAIT).unwrap();
    bruk.assert_bruks_data_gone();
    bruk.assert_peoples_work_stays();
}

/// The Keychain says it's there, and the user then refuses the prompt it shows for an item.
#[test]
fn a_refused_keychain_prompt_keeps_the_database_and_the_reset_can_run_again() {
    let bruk = UsedBruk::new();
    let mut app = bruk.start();
    app.wait_until_idle().unwrap();
    bruk.keychain.inject_next_delete_error(SecretError::Locked);

    ask_and_confirm(&mut app);
    wait_for_failure(
        &mut app,
        "Bruk kept its database and files, because the Keychain is locked, or Bruk was refused access to it, so some of its secrets are still there. Unlock the Keychain, then reset Bruk again.",
    );
    // Settings closed as the reset began, and opens again on why it stopped.
    assert!(scrolled(&app), "Settings didn't scroll to why it stopped");
    bruk.assert_all_there();
    assert!(app.shows("Dashboard"));

    app.press("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_for_within("id:home-setup-root", WAIT).unwrap();
    bruk.assert_bruks_data_gone();
    bruk.assert_peoples_work_stays();
}

#[test]
fn a_reset_that_cant_delete_everything_says_what_is_left_and_finishes_when_run_again() {
    let bruk = UsedBruk::new();
    let mut app = bruk.start();
    app.wait_until_idle().unwrap();
    // Nothing can be taken out of `modules/`, so the modules' folders stay, emptied.
    let modules = bruk.root.join("modules");
    std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o555)).unwrap();

    ask_and_confirm(&mut app);
    wait_for_failure(
        &mut app,
        "Bruk deleted its secrets from the Keychain, but couldn't delete all its files. It kept its database, so you can reset Bruk again to finish.",
    );
    for module in ["bruk.claude", "bruk.codex"] {
        let left = format!(
            "{} (Permission denied (os error 13))",
            factory_core::display_with_tilde(&modules.join(module))
        );
        assert!(
            app.screen().matches(&text_reading(&left)).unwrap(),
            "it doesn't say {left} is left"
        );
    }
    assert_eq!(bruk.projects(), ["api", "web"]);
    assert!(bruk.environment.locator_path.exists());
    assert_eq!(bruk.keychain.keys(), ["another-database:secret-1"]);

    std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o755)).unwrap();
    app.press("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_for_within("id:home-setup-root", WAIT).unwrap();
    bruk.assert_bruks_data_gone();
    assert!(!bruk.database().exists());
    bruk.assert_peoples_work_stays();
}

#[test]
fn another_bruk_folder_in_the_default_place_isnt_opened_after_a_reset() {
    let bruk = UsedBruk::new();
    let other = bruk.environment.default_root.join("bruk.db");
    ProjectDatabase::open(&other)
        .unwrap()
        .register_project("other", bruk.temp.path().join("other"), "main", "")
        .unwrap();
    let mut app = bruk.start();

    ask_and_confirm(&mut app);
    app.wait_for_within("id:home-setup-root", WAIT).unwrap();
    assert!(!app.shows("Dashboard"));
    assert_eq!(project_names(&other), ["other"]);
}

#[test]
fn with_bruk_home_set_a_reset_opens_the_same_folder_empty() {
    let mut bruk = UsedBruk::new();
    bruk.environment.env_override = Some(bruk.root.clone());
    // The folder remembered is the one Bruk opens without `BRUK_HOME`.
    let remembered = std::fs::read_to_string(&bruk.environment.locator_path).unwrap();
    let mut app = bruk.start();
    app.wait_for("api").unwrap();

    open_advanced(&mut app);
    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for("id:prefs-reset-bruk-confirm").unwrap();
    assert!(app.screen().matches(&text_reading(
        "Runs, chats and agents still going are stopped first. Afterwards Bruk opens the same folder with a new, empty database."
    )).unwrap());
    app.press("id:prefs-reset-bruk-confirm").unwrap();
    app.wait_for_within("id:dashboard-empty-register-project", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.shows("id:home-setup-root"));
    assert!(bruk.projects().is_empty());
    assert_eq!(bruk.keychain.keys(), ["another-database:secret-1"]);
    assert_eq!(
        std::fs::read_to_string(&bruk.environment.locator_path).unwrap(),
        remembered
    );
    bruk.assert_peoples_work_stays();
}

#[test]
fn demo_mode_shows_the_reset_turned_off_and_why() {
    let bruk = UsedBruk::new();
    const WHY: &str = "Turn off Demo Mode in the Bruk menu to reset Bruk.";
    enable_demo_mode_in_db(&bruk.database());
    {
        let mut app = bruk.start();
        open_advanced(&mut app);
        assert!(app.shows(WHY));
        assert!(!app.screen().enabled("id:prefs-reset-bruk").unwrap());
        assert!(app.screen().enabled("id:prefs-reset-defaults").unwrap());
        app.wait_until_idle().unwrap();
    }
    bruk.assert_all_there();

    let db = ProjectDatabase::open(bruk.database()).unwrap();
    let mut prefs = db.load_preferences().unwrap().unwrap();
    prefs.demo_mode = false;
    db.save_preferences(&prefs).unwrap();
    drop(db);
    let mut app = bruk.start();
    open_advanced(&mut app);
    assert!(!app.shows(WHY));
    assert!(app.screen().enabled("id:prefs-reset-bruk").unwrap());
}

#[test]
fn reset_reopens_only_the_active_dev_profile_under_its_original_lock() {
    use factory_config::profile::{LOCK_FILE, Launch, MARKER_FILE};
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let temp = TempDir::new().unwrap();
    let base = temp.path().join("Bruk Dev");
    let release = put(temp.path().join("Bruk/location"), "release");
    let staged = put(temp.path().join("Caches/Bruk/update"), "staged");
    let other = Launch::isolated_dev(&base, Some("Other")).unwrap();
    let sentinel = put(
        other.profile().unwrap().home().root().join(".pasted/file"),
        "pending",
    );
    let other_package = put(
        other
            .profile()
            .unwrap()
            .home()
            .modules_dir()
            .join("external/acme.notes/module.json"),
        "other profile",
    );
    for name in [Some("UI Testing"), None] {
        let launch = Launch::isolated_dev(&base, name).unwrap();
        let profile = launch.profile().unwrap();
        let root = profile.home().root().to_owned();
        let lock = fs::metadata(root.join(LOCK_FILE)).unwrap().ino();
        let marker = fs::read(root.join(MARKER_FILE)).unwrap();
        let clone = put(root.join("projects/mine/README"), "uncommitted");
        let scratch = put(root.join(".pasted/file"), "temporary");
        let package = put(
            root.join("modules/external/acme.notes/module.json"),
            "invalid package",
        );
        let data = put(root.join("modules/acme.notes/data/notes"), "profile data");
        let db = ProjectDatabase::open_profile(profile).unwrap();
        db.register_project("mine", root.join("projects/mine"), "main", "")
            .unwrap();
        drop(db);
        let mut app = start_with_launch(launch);
        app.wait_for("id:app-dev-profile").unwrap();
        open_advanced(&mut app);
        app.press("id:prefs-reset-bruk").unwrap();
        app.wait_for("id:prefs-reset-bruk-confirm").unwrap();
        let label = name.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "Session {}",
                &root.file_name().unwrap().to_str().unwrap()[..8]
            )
        });
        assert!(
            app.screen()
                .matches(&text_reading(&format!(
                    "Reset Bruk Dev · {label}? This can't be undone."
                )))
                .unwrap()
        );
        assert!(!app.screen().matches("text:/Downloaded updates/").unwrap());
        app.press("id:prefs-reset-bruk-confirm").unwrap();
        app.wait_for_within("id:dashboard-empty-register-project", WAIT)
            .unwrap();
        app.wait_until_idle().unwrap();
        assert!(app.shows(&format!("Bruk Dev · {label}")));
        assert!(root.join("bruk.db").is_file());
        assert_eq!(fs::metadata(root.join(LOCK_FILE)).unwrap().ino(), lock);
        assert_eq!(fs::read(root.join(MARKER_FILE)).unwrap(), marker);
        assert!(
            fs::File::open(root.join(LOCK_FILE))
                .unwrap()
                .try_lock()
                .is_err()
        );
        assert!(!scratch.exists());
        assert!(!package.exists());
        assert!(!data.exists());
        assert_eq!(fs::read_to_string(&other_package).unwrap(), "other profile");
        assert_eq!(fs::read_to_string(clone).unwrap(), "uncommitted");
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "pending");
        assert_eq!(fs::read_to_string(&release).unwrap(), "release");
        assert_eq!(fs::read_to_string(&staged).unwrap(), "staged");
    }
}
