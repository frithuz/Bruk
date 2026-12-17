//! Headless Native Shell UI tests for first-launch home setup and git clone/init.
//!
//! Chat flows run an agent, so they live in `agent_modules_flows.rs` with a fake agent module.

mod common;

use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

#[test]
fn first_launch_sets_up_custom_bruk_folder_and_remembers_it() {
    let temp = TempDir::new().unwrap();
    let environment = isolated_home_environment(temp.path());
    let custom_root = temp.path().join("Data").join("Bruk");

    {
        let mut app = start_with_home_environment(environment.clone());
        app.wait_for("Welcome to Bruk").unwrap();
        assert!(app.screen().shows("Create Bruk Folder"));

        app.clear("id:home-setup-root").unwrap();
        app.type_text("id:home-setup-root", &custom_root.display().to_string())
            .unwrap();
        let folder = app
            .screen()
            .accessibility(Some("id:home-setup-root"))
            .unwrap()
            .unwrap();
        assert_eq!(folder.label.as_deref(), Some("Bruk folder"));
        app.press("id:home-setup-continue").unwrap();
        app.wait_for(&format!(
            "Bruk folder ready at {}",
            factory_core::display_with_tilde(&custom_root),
        ))
        .unwrap();
        assert!(!app.screen().shows("Create Bruk Folder"));
        // Startup jobs still hold the profile lock after the folder is on screen.
        app.wait_until_idle().unwrap();
    }

    assert!(custom_root.join("bruk.db").is_file());
    assert!(custom_root.join("projects").is_dir());
    assert!(custom_root.join("runs").is_dir());
    assert_eq!(
        std::fs::read_to_string(&environment.locator_path)
            .unwrap()
            .trim(),
        custom_root.display().to_string()
    );
    assert!(!environment.default_root.exists());
    assert!(
        !folder_icon_file(&custom_root).exists(),
        "a folder people picked got Bruk's icon unasked"
    );

    // Relaunching opens the remembered folder directly.
    factory_core::ProjectDatabase::open(custom_root.join("bruk.db"))
        .unwrap()
        .register_project("billing-api", "/workspace/billing-api", "main", "")
        .unwrap();
    let mut reopened = start_with_home_environment(environment);
    reopened.wait_for("billing-api").unwrap();
    assert!(!reopened.screen().shows("Create Bruk Folder"));
}

#[test]
fn first_launch_uses_a_folder_that_already_has_a_database_as_it_is() {
    let temp = TempDir::new().unwrap();
    let environment = isolated_home_environment(temp.path());
    let existing_root = temp.path().join("Data").join("Bruk");
    factory_core::ProjectDatabase::open(existing_root.join("bruk.db"))
        .unwrap()
        .register_project("billing-api", "/workspace/billing-api", "main", "")
        .unwrap();

    let mut app = start_with_home_environment(environment);
    app.wait_for("Welcome to Bruk").unwrap();
    app.clear("id:home-setup-root").unwrap();
    app.type_text("id:home-setup-root", &existing_root.display().to_string())
        .unwrap();
    app.wait_for("Use This Folder").unwrap();
    app.press("id:home-setup-continue").unwrap();
    app.wait_for(&format!(
        "Using existing Bruk folder at {}",
        factory_core::display_with_tilde(&existing_root),
    ))
    .unwrap();
    app.wait_for("billing-api").unwrap();
}

#[test]
fn first_launch_sets_up_the_default_folder() {
    let temp = TempDir::new().unwrap();
    let environment = isolated_home_environment(temp.path());

    let mut app = start_with_home_environment(environment.clone());
    app.wait_for("Welcome to Bruk").unwrap();
    app.press("id:home-setup-continue").unwrap();
    app.wait_for("Dashboard").unwrap();

    assert!(environment.default_root.join("bruk.db").is_file());
    assert!(
        !environment.locator_path.exists(),
        "the default folder needs no locator file"
    );
}

/// A new `~/Bruk` has Bruk's icon from the start, and a folder anywhere else once it's turned on in
/// Settings › Advanced, where it can be turned off again.
#[cfg(target_os = "macos")]
#[test]
fn the_bruk_folder_has_bruks_icon_by_default_or_when_asked() {
    for by_default in [true, false] {
        let temp = TempDir::new().unwrap();
        let environment = isolated_home_environment(temp.path());
        let root = if by_default {
            environment.default_root.clone()
        } else {
            temp.path().join("Data").join("Bruk")
        };
        let icon = folder_icon_file(&root);

        let mut app = start_with_home_environment(environment);
        app.wait_for("Welcome to Bruk").unwrap();
        app.clear("id:home-setup-root").unwrap();
        app.type_text("id:home-setup-root", &root.display().to_string())
            .unwrap();
        app.press("id:home-setup-continue").unwrap();
        app.wait_for("Dashboard").unwrap();
        app.wait_until_idle().unwrap();
        assert_eq!(icon.exists(), by_default, "{}", root.display());

        // The switch starts where the folder is, and each press turns it over.
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-tab-advanced").unwrap();
        app.press("id:prefs-tab-advanced").unwrap();
        app.wait_for("Bruk icon in Finder").unwrap();
        for on in [!by_default, by_default] {
            app.press("role:switch[Bruk icon in Finder]").unwrap();
            app.wait_until_idle().unwrap();
            assert_eq!(icon.exists(), on, "{}", root.display());
        }
        assert!(!app.shows("id:prefs-folder-icon-error"));
    }
}

/// Setup leaves the icon of a `~/Bruk` that was there before it.
#[cfg(target_os = "macos")]
#[test]
fn first_launch_keeps_the_icon_a_folder_already_has() {
    let temp = TempDir::new().unwrap();
    let environment = isolated_home_environment(temp.path());
    let icon = folder_icon_file(&environment.default_root);
    std::fs::create_dir_all(&environment.default_root).unwrap();
    std::fs::write(&icon, "theirs").unwrap();

    let mut app = start_with_home_environment(environment.clone());
    app.wait_for("Welcome to Bruk").unwrap();
    app.press("id:home-setup-continue").unwrap();
    app.wait_for("Dashboard").unwrap();
    app.wait_until_idle().unwrap();

    assert!(environment.default_root.join("bruk.db").is_file());
    assert_eq!(std::fs::read(&icon).unwrap(), b"theirs");
}

#[test]
fn clones_repository_into_bruk_folder_registers_it_and_keeps_clone_on_remove() {
    let temp = TempDir::new().unwrap();
    let home_root = temp.path().join("Bruk");
    let db_path = home_root.join("bruk.db");
    let origin = init_origin_repo(&temp.path().join("origin").join("billing-api"));

    let clone = home_root.join("projects").join("billing-api");
    let origin_str = origin.display().to_string();

    let mut app = start_with_db(db_path.clone());
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Clone Repository]")
            .unwrap()
    );

    // The project name follows the repository name and previews the destination.
    app.type_text("id:register-clone-source", &origin_str)
        .unwrap();
    app.wait_for(&format!(
        "Clones into {}",
        factory_core::display_with_tilde(&clone)
    ))
    .unwrap();
    app.press("role:button[Clone Repository]").unwrap();
    app.wait_for("Registered project 'billing-api'").unwrap();
    assert!(app.screen().shows("In Bruk folder"));
    assert!(clone.join("README.md").is_file());

    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let projects = db.list_projects().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].root_path, clone);
    assert_eq!(projects[0].default_branch, "trunk");

    // A name a project already has is refused before anything is cloned.
    app.type_text("id:register-clone-source", &origin_str)
        .unwrap();
    app.press("role:button[Clone Repository]").unwrap();
    app.wait_for("a project named 'billing-api' is already registered; pick another name")
        .unwrap();

    // Removing the project leaves the clone on disk.
    app.open_alert("role:button[Remove]");
    app.choose_alert("Remove Project");
    app.wait_for(&format!(
        "Removed project 'billing-api'. Its clone is still at {}.",
        factory_core::display_with_tilde(&clone)
    ))
    .unwrap();
    assert!(clone.join("README.md").is_file());

    // Cloning into the folder it left is refused with guidance.
    app.press("role:button[Clone Repository]").unwrap();
    app.wait_for(&format!(
        "'{}' already exists. Link it as an existing clone or choose another project name.",
        clone.display()
    ))
    .unwrap();
}

#[test]
fn default_projects_dir_follows_bruk_folder_and_redirects_clones_when_changed() {
    let temp = TempDir::new().unwrap();
    let home_root = temp.path().join("Bruk");
    let db_path = home_root.join("bruk.db");
    let origin = init_origin_repo(&temp.path().join("origin").join("billing-api"));
    let origin_str = origin.display().to_string();
    let custom_dir = temp.path().join("src");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let saved_projects_dir = || {
        factory_core::ProjectDatabase::open(&db_path)
            .unwrap()
            .load_preferences()
            .unwrap()
            .map(|prefs| prefs.general.default_projects_dir)
    };

    let mut app = start_with_db(db_path.clone());

    // By default, clones land in the Bruk folder's projects/.
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.wait_for(&format!(
        "Clones into {}/",
        factory_core::display_with_tilde(&home_root.join("projects"))
    ))
    .unwrap();

    // Point the default projects directory somewhere else in Settings › General.
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-general").unwrap();
    app.wait_for("Default projects directory").unwrap();
    app.clear("id:prefs-default-projects-dir").unwrap();
    app.type_text(
        "id:prefs-default-projects-dir",
        &custom_dir.display().to_string(),
    )
    .unwrap();
    app.press("role:button[Apply]").unwrap();
    assert_eq!(
        saved_projects_dir().as_deref(),
        Some(custom_dir.display().to_string().as_str())
    );
    app.press_window_close("preferences").unwrap();

    // Clones now go to the custom directory.
    app.type_text("id:register-clone-source", &origin_str)
        .unwrap();
    let custom_clone = custom_dir.join("billing-api");
    app.wait_for(&format!(
        "Clones into {}",
        factory_core::display_with_tilde(&custom_clone)
    ))
    .unwrap();
    app.press("role:button[Clone Repository]").unwrap();
    app.wait_for("Registered project 'billing-api'").unwrap();
    assert!(custom_clone.join("README.md").is_file());
    assert!(!home_root.join("projects").join("billing-api").exists());

    // Clearing the field goes back to following the Bruk folder.
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-general").unwrap();
    app.wait_for("Default projects directory").unwrap();
    app.clear("id:prefs-default-projects-dir").unwrap();
    app.press("role:button[Apply]").unwrap();
    assert_eq!(saved_projects_dir().as_deref(), Some(""));
    app.press_window_close("preferences").unwrap();
    app.wait_for(&format!(
        "Clones into {}/",
        factory_core::display_with_tilde(&home_root.join("projects"))
    ))
    .unwrap();
}

#[test]
fn creates_new_local_repository_in_bruk_folder_and_custom_location() {
    use std::process::{Command, Stdio};

    let temp = TempDir::new().unwrap();
    let home_root = temp.path().join("Bruk");
    let db_path = home_root.join("bruk.db");
    let custom_dir = temp.path().join("my-repos");
    std::fs::create_dir_all(&custom_dir).unwrap();

    let default_repo = home_root.join("projects").join("local-tool");
    let custom_repo = custom_dir.join("scratch-pad");

    let mut app = start_with_db(db_path.clone());
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-create").unwrap();
    app.wait_for(&format!(
        "Creates in {}/",
        factory_core::display_with_tilde(&home_root.join("projects"))
    ))
    .unwrap();
    assert!(!app.screen().enabled("id:register-create-submit").unwrap());

    // Create a local repository in the default Bruk projects folder on a custom default branch.
    app.type_text("id:register-create-name", "local-tool")
        .unwrap();
    app.wait_for(&format!(
        "Creates {}",
        factory_core::display_with_tilde(&default_repo)
    ))
    .unwrap();
    app.clear("id:register-create-branch").unwrap();
    app.type_text("id:register-create-branch", "trunk").unwrap();
    app.press("id:register-create-submit").unwrap();
    app.wait_for("Registered project 'local-tool'").unwrap();
    assert!(app.screen().shows("In Bruk folder"));
    assert!(default_repo.join(".git").is_dir());
    assert_eq!(
        std::fs::read_to_string(default_repo.join("README.md")).unwrap(),
        "# local-tool\n"
    );
    assert!(
        Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(&default_repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );

    // A second repository with the same name is refused before anything is created, and so
    // is one whose name gives the same folder.
    app.type_text("id:register-create-name", "local-tool")
        .unwrap();
    app.press("id:register-create-submit").unwrap();
    app.wait_for("a project named 'local-tool' is already registered; pick another name")
        .unwrap();
    app.clear("id:register-create-name").unwrap();
    app.type_text("id:register-create-name", "local tool")
        .unwrap();
    app.press("id:register-create-submit").unwrap();
    app.wait_for(&format!(
        "A project is already registered at '{}'.",
        default_repo.display()
    ))
    .unwrap();

    // Create another local repository in a custom folder without a starter README.
    app.clear("id:register-create-name").unwrap();
    app.type_text("id:register-create-name", "scratch-pad")
        .unwrap();
    app.type_text(
        "id:register-create-location",
        &custom_dir.display().to_string(),
    )
    .unwrap();
    app.wait_for(&format!(
        "Creates {}",
        factory_core::display_with_tilde(&custom_repo)
    ))
    .unwrap();
    let readme = "role:checkbox[Create a starter README.md]";
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().checked,
        Some(nsh_core::Checked::True)
    );
    app.press(readme).unwrap();
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().checked,
        Some(nsh_core::Checked::False)
    );
    app.press("id:register-create-submit").unwrap();
    app.wait_for("Registered project 'scratch-pad'").unwrap();
    assert!(custom_repo.join(".git").is_dir());
    assert!(!custom_repo.join("README.md").exists());
    assert!(
        Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(&custom_repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );

    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let projects = db.list_projects().unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0].name, "local-tool");
    assert_eq!(projects[0].root_path, default_repo);
    assert_eq!(projects[0].default_branch, "trunk");
    assert_eq!(projects[1].name, "scratch-pad");
    assert_eq!(projects[1].root_path, custom_repo);
    assert_eq!(projects[1].default_branch, "main");
}
