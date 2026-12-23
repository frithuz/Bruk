//! Settings › Modules and the window with a local executable and an isolated Bruk folder.
#![cfg(unix)]

#[path = "module_packages_flows/approval.rs"]
mod approval;
mod common;
#[path = "module_packages_flows/verification.rs"]
mod verification;

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

use common::*;
use factory_config::profile::Launch;
use factory_module_api::{Capability, ModuleId, services::SettingsScope};
use factory_modules::{SettingsBackend, SqliteSettings, packages::ExternalState};
use factory_test_peer::Peer;
use factory_test_support::package_example;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);
const INSTALL: &str = "id:prefs-module-install";
const ROW: &str = "id:prefs-module-row-acme-notes";
const APPROVE: &str = "id:prefs-module-acme-notes-approve";
const DECLINE: &str = "id:prefs-module-acme-notes-decline";
const SWITCH: &str = "id:prefs-module-acme-notes-switch";
const NOTE: &str = "id:prefs-module-acme-notes-setting-note";
const REPLACE: &str = "id:prefs-module-acme-notes-replace";
const UNINSTALL: &str = "id:prefs-module-acme-notes-uninstall";
const RESCAN: &str = "id:prefs-module-rescan";
const ERROR: &str = "id:prefs-module-package-error";

fn modules(home: &Path) -> App {
    open_modules(start_with_db(home.join("factory.db")))
}

fn open_modules(mut app: App) -> App {
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::ModuleHostStarted)
    });
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for(INSTALL).unwrap();
    app
}

fn notes_package() -> Value {
    serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap()
}

// The approval peer counts launches outside the installation so a replacement
// or uninstall can't erase the evidence of an unexpected start.
fn notes(dir: &Path, version: &str, hosts: &[&str]) {
    let mut package = notes_package();
    package["entrypoint"] = json!(Peer::Approval.name());
    package["manifest"]["version"] = json!(version);
    package["manifest"]["capabilities"] = json!([
        Capability::Settings,
        Capability::network(hosts.iter().copied())
    ]);
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("module.json"), package.to_string()).unwrap();
    Peer::Approval.install(dir).unwrap();
}

fn state(home: &Path) -> Option<ExternalState> {
    SqliteSettings::open(home.join("factory.db"))
        .unwrap()
        .external_state(&ModuleId::from_static("acme.notes"))
        .unwrap()
}

fn release(root: &Path) -> Launch {
    let mut environment = isolated_home_environment(root);
    environment.env_override = Some(environment.default_root.clone());
    Launch::isolated_release(environment).unwrap()
}

#[test]
fn packaged_themes_require_approval_and_fall_back_to_macos_on_removal() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("packages");
    let package = package_example("themes", &out).unwrap();
    let mut app = modules(temp.path());
    app.on_open_dialog(vec![package.zip]).unwrap();
    app.press(INSTALL).unwrap();
    let approve = "id:prefs-module-acme-themes-approve";
    app.wait_for_within(approve, WAIT).unwrap();
    assert!(app.shows("Paper, Indigo"));
    app.press("id:prefs-tab-appearance").unwrap();
    app.press("id:prefs-color-theme").unwrap();
    assert!(!app.screen().matches("role:option[Paper · Studio]").unwrap());
    app.press_key("escape").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.press(approve).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.press("id:prefs-color-theme").unwrap();
    app.press("role:option[Paper · Studio]").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-module-acme-themes-uninstall").unwrap();
    app.press("id:prefs-module-acme-themes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone("id:prefs-module-row-acme-themes", WAIT)
        .unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.wait_for("macOS (saved theme unavailable)").unwrap();
}

// Follow the author guide with the actual standalone Rust executable, its
// resource and ZIP. Each profile gets its own database and installation.
#[test]
fn packaged_greeting_uses_the_name_saved_in_each_profile() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("packages");
    let greeting = package_example("greeting", &out).unwrap();
    let base = temp.path().join("Bruk Dev");
    let named = || Launch::isolated_dev(&base, Some("Review")).unwrap();
    let fresh = || Launch::isolated_dev(&base, None).unwrap();
    let row = "id:prefs-module-row-acme-greeting";
    let approve = "id:prefs-module-acme-greeting-approve";
    let input = "id:prefs-module-acme-greeting-setting-name";
    let greet = |mut app: App, name: &str| {
        app.press_window_close("preferences").unwrap();
        app.press_key("mod+k").unwrap();
        let command = "id:palette-module-acme-greeting-acme-greeting-greet";
        app.wait_for(command).unwrap();
        assert_eq!(app.screen().count(command).unwrap(), 1);
        assert!(app.shows("Show greeting"));
        app.press(command).unwrap();
        app.wait_for_within(&format!("Hello, {name}!"), WAIT)
            .unwrap();
    };
    for (launch, package, name) in [
        (release(temp.path()), greeting.zip.clone(), "Ada"),
        (named(), greeting.folder.join("module.json"), "Lin"),
        (fresh(), greeting.folder.join("module.json"), "Sam"),
    ] {
        let home = launch.profile().unwrap().home().clone();
        let installed = home.modules_dir().join("external/acme.greeting");
        let mut app = open_modules(start_with_launch(launch));
        assert!(!installed.exists());
        app.on_open_dialog(vec![package]).unwrap();
        app.press(INSTALL).unwrap();
        app.wait_for_within(approve, WAIT).unwrap();
        let binary = installed.join("bin/greeting");
        assert!(binary.is_file());
        assert_ne!(binary.metadata().unwrap().permissions().mode() & 0o111, 0);
        let resource = installed.join("resources/greeting.txt");
        assert_eq!(resource.metadata().unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(
            fs::read(resource).unwrap(),
            include_bytes!("../../../examples/native-module/greeting/resources/greeting.txt")
        );
        assert!(app.shows("Keep settings"));
        assert!(!app.screen().matches(input).unwrap());
        app.press(approve).unwrap();
        app.wait_for_within(input, WAIT).unwrap();
        assert_eq!(app.screen().input_text(input).unwrap(), Some("World"));
        app.clear(input).unwrap();
        app.type_text(input, name).unwrap();
        app.press(&format!("{input}-save")).unwrap();
        greet(app, name);
    }

    // Isolated launches leave discovery to Rescan. A new session starts
    // empty. Returning to either persistent profile needs no new approval.
    let mut app = open_modules(start_with_launch(fresh()));
    app.press(RESCAN).unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().matches(row).unwrap());
    drop(app);
    for (launch, name) in [(named(), "Lin"), (release(temp.path()), "Ada")] {
        let mut app = open_modules(start_with_launch(launch));
        app.press(RESCAN).unwrap();
        app.wait_for_within(row, WAIT).unwrap();
        app.press(row).unwrap();
        app.wait_for_within(input, WAIT).unwrap();
        assert_eq!(app.screen().input_text(input).unwrap(), Some(name));
        greet(app, name);
    }
}

#[test]
fn reviewing_a_local_package_and_declining_it_never_starts_the_executable() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    notes(&source, "1.2.0", &["notes.example.org"]);
    let mut app = modules(home);

    app.on_open_dialog(vec![]).unwrap();
    app.press(INSTALL).unwrap();
    app.wait_until_idle().unwrap();
    assert!(matches!(
        app.screen().file_requests().last(),
        Some(nsh_core::file_dialog::FileRequest::OpenDialog(_))
    ));
    assert!(!app.screen().matches(ROW).unwrap());
    assert!(!app.screen().matches(ERROR).unwrap());

    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    assert!(app.screen().selected(ROW).unwrap());
    for label in [
        "acme.notes",
        "1.2.0",
        "Origin · Local folder",
        "A settings pane, here",
        "Keep settings",
        "notes.example.org",
    ] {
        assert!(app.shows(label), "review omitted {label}");
    }
    let review = app.screen().texts().join(" ");
    for phrase in ["your privileges", "Bruk checks", "same ID", "publisher"] {
        assert!(review.contains(phrase), "missing {phrase} in {review}");
    }
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());
    for control in [
        APPROVE,
        DECLINE,
        "id:prefs-module-acme-notes-origin",
        "id:prefs-module-acme-notes-trust",
    ] {
        layout.assert_within_sides(control, "id:prefs-surface");
    }
    assert!(!app.screen().matches(NOTE).unwrap());
    assert_eq!(state(home), None);
    app.press(DECLINE).unwrap();
    app.wait_for_within("text:/^Declined ·/", WAIT).unwrap();
    assert_eq!(
        state(home),
        Some(ExternalState {
            enabled: false,
            approved: None
        })
    );
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-cancel-uninstall")
        .unwrap();
    assert!(home.join("modules/external/acme.notes").exists());
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone(ROW, WAIT).unwrap();
    assert!(!home.join("modules/external/acme.notes").exists());
    assert_eq!(state(home), None);
    assert!(!home.join("modules/launches").exists());
}

// Also exercise installation from a ZIP with a single enclosing directory.
fn archive_notes(source: &Path, archive: &Path) {
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    let mut zip = ZipWriter::new(fs::File::create_new(archive).unwrap());
    zip.add_directory("download/", SimpleFileOptions::default())
        .unwrap();
    for name in ["module.json", Peer::Approval.name()] {
        let mut file = fs::File::open(source.join(name)).unwrap();
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(file.metadata().unwrap().permissions().mode());
        zip.start_file(format!("download/{name}"), options).unwrap();
        std::io::copy(&mut file, &mut zip).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn a_zip_with_a_non_executable_entrypoint_is_rejected_before_review() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    notes(&source, "1.2.0", &["notes.example.org"]);
    fs::set_permissions(
        source.join(Peer::Approval.name()),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let archive = home.join("invalid notes.zip");
    archive_notes(&source, &archive);
    let mut app = modules(home);
    app.on_open_dialog(vec![archive]).unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(ERROR, WAIT).unwrap();
    let messages = app.screen().texts().join(" ");
    assert!(
        messages.contains("The entrypoint `start` is not executable"),
        "{messages}"
    );
    assert!(!app.screen().matches(ROW).unwrap());
    assert!(!home.join("modules/external/acme.notes").exists());
    assert!(!home.join("modules/launches").exists());
}

#[test]
fn failed_update_preserves_the_live_pane_and_broader_access_preserves_the_off_choice() {
    let shortcut = "id:prefs-tab-module-acme-notes";
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    notes(&source, "1.2.0", &["notes.example.org"]);
    let mut app = modules(home);
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    assert!(!app.screen().matches(shortcut).unwrap());
    app.press(APPROVE).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    app.wait_for(shortcut).unwrap();
    let launches = home.join("modules/launches");
    assert_eq!(fs::read_to_string(&launches).unwrap(), "start\n");

    fs::write(source.join("module.json"), "{").unwrap();
    app.press(REPLACE).unwrap();
    app.wait_for_within(ERROR, WAIT).unwrap();
    assert!(app.shows("1.2.0"));
    assert!(app.screen().matches(NOTE).unwrap());
    assert_eq!(fs::read_to_string(&launches).unwrap(), "start\n");

    // The previous process can still validate and save changes after a bad update.
    app.type_text(NOTE, "Keep this note").unwrap();
    app.press("id:prefs-module-acme-notes-setting-note-save")
        .unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
    assert!(!app.screen().matches(NOTE).unwrap());
    notes(&source, "2.0.0", &["notes.example.org", "sync.example.org"]);
    let archive = home.join("notes.zip");
    archive_notes(&source, &archive);
    app.on_open_dialog(vec![archive]).unwrap();
    app.press(REPLACE).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    assert!(app.shows("2.0.0"));
    assert!(!app.screen().matches(shortcut).unwrap());
    assert!(app.shows("Approve All & Keep Off"));
    assert!(app.shows("notes.example.org, sync.example.org"));
    assert!(
        app.screen()
            .matches("id:prefs-module-acme-notes-additional >> text:sync.example.org")
            .unwrap()
    );
    app.press(APPROVE).unwrap();
    app.wait_for_gone(APPROVE, WAIT).unwrap();
    let approved = state(home).unwrap();
    assert!(!approved.enabled);
    assert_eq!(
        approved.approved.unwrap(),
        [
            Capability::Settings,
            Capability::network(["notes.example.org", "sync.example.org"])
        ]
    );
    assert!(!app.screen().matches(NOTE).unwrap());
    assert_eq!(fs::read_to_string(&launches).unwrap(), "start\n");

    app.press(shortcut).unwrap();
    assert!(!app.screen().matches(UNINSTALL).unwrap());
    app.press(SWITCH).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert_eq!(
        app.screen().input_text(NOTE).unwrap(),
        Some("Keep this note")
    );
    assert_eq!(fs::read_to_string(&launches).unwrap(), "start\nstart\n");
    app.press("id:prefs-tab-modules").unwrap();
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone(ROW, WAIT).unwrap();
    assert!(!app.screen().matches(shortcut).unwrap());
    assert_eq!(state(home), None);
}

#[test]
fn rescan_isolates_a_broken_package_and_approval_cannot_cover_a_later_edit() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut app = modules(home);
    let installed = home.join("modules/external/acme.notes");
    let broken = home.join("modules/external/acme.broken");
    notes(&installed, "1.2.0", &["notes.example.org"]);
    fs::create_dir(&broken).unwrap();
    let mut incompatible: Value =
        serde_json::from_slice(&fs::read(installed.join("module.json")).unwrap()).unwrap();
    incompatible["manifest"]["id"] = json!("acme.broken");
    incompatible["protocol"]["major"] = json!(99);
    fs::write(broken.join("module.json"), incompatible.to_string()).unwrap();
    app.press(RESCAN).unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();

    assert!(
        app.screen()
            .matches("id:prefs-module-invalid-0 >> text:/requires protocol major 99/")
            .unwrap()
    );
    let remove = "id:prefs-module-invalid-0-remove";
    app.press(remove).unwrap();
    app.press("id:prefs-module-invalid-0-confirm-remove")
        .unwrap();
    app.wait_for_gone(remove, WAIT).unwrap();
    assert!(!broken.exists());
    app.press(ROW).unwrap();
    app.wait_for(APPROVE).unwrap();
    assert!(app.shows("notes.example.org"));

    notes(&installed, "1.3.0", &["sync.example.org"]);
    app.press(APPROVE).unwrap();
    app.wait_for_within(ERROR, WAIT).unwrap();
    assert_eq!(state(home), None);
    app.wait_for_within("sync.example.org", WAIT).unwrap();
    assert!(app.shows("1.3.0"));
    assert!(app.screen().matches(APPROVE).unwrap());
    assert!(!home.join("modules/launches").exists());
}

#[test]
fn failed_start_can_be_repaired_by_hand_and_rescanned_without_another_grant() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let installed = home.join("modules/external/acme.notes");
    let mut app = modules(home);
    notes(&installed, "1.2.0", &["notes.example.org"]);
    fs::write(installed.join("start"), "#!/bin/sh\nexit 1\n").unwrap();
    app.press(RESCAN).unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-error", WAIT)
        .unwrap();
    assert!(!app.screen().matches(NOTE).unwrap());
    assert!(app.screen().enabled(UNINSTALL).unwrap());
    assert!(app.screen().enabled(REPLACE).unwrap());

    notes(&installed, "1.2.1", &["notes.example.org"]);
    app.press(RESCAN).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert!(app.shows("1.2.1"));
    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
}

// The same local install path with an executable that contributes commands and views.
fn install_window_module(home: &Path) -> App {
    let mut package = notes_package();
    package["entrypoint"] = json!("notes");
    package["manifest"]["name"] = json!("Notebook");
    package["manifest"]["capabilities"] = json!([Capability::Settings, Capability::Secrets]);
    package["manifest"]["contributions"] = json!({
        "settings_pane": true,
        "commands": [
            {"id": "sync", "title": "Sync Notes", "shortcut": "mod+shift+x"},
            {"id": "add", "title": "Add Note", "shortcut": "mod+k"},
            {"id": "report", "title": "Run Notes", "when": "has_run"}
        ],
        "menu_items": [
            {"menu": "view", "command": "add"},
            {"menu": "project", "command": "sync"},
            {"menu": "workflow", "command": "add"},
            {"menu": "run", "command": "report"}
        ],
        "toolbar_items": [
            {"id": "sync", "title": "Sync", "when": "view == \"dashboard\"",
             "action": {"kind": "command", "command": "sync"}},
            {"id": "notes", "title": "Notes",
             "action": {"kind": "menu", "entries": [{"command": "add"}, {"command": "report"}]}}
        ],
        "statusbar_items": [
            {"id": "sync", "text": "Sync Now", "command": "sync"},
            {"id": "inbox", "text": "Read Notes", "view": "inbox"}
        ],
        "views": [
            {"id": "inbox", "title": "Note Inbox"},
            {"id": "pins", "title": "Pinned Notes"},
            {"id": "history", "title": "Note History"},
            {"id": "task", "title": "Task Notes"}
        ],
        "sidebar_sections": [{"view": "pins"}],
        "run_tabs": [{"view": "history", "when": "has_run"}],
        "inspector_panels": [{"view": "task", "step_kinds": ["agent_task"]}]
    });
    let source = home.join("download");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("module.json"), package.to_string()).unwrap();
    Peer::Notes.install(&source).unwrap();
    let mut app = modules(home);
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    app
}

#[test]
fn an_outage_restarts_only_the_peer_and_offers_one_inbox_action_at_the_limit() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = install_window_module(temp.path());
    let outage = temp.path().join("modules/outage");
    let history = temp.path().join("modules/dispatches");
    let preview = "id:prefs-module-acme-notes-setting-action-preview";
    let restart = "id:prefs-module-acme-notes-restart";
    fs::write(&outage, "").unwrap();
    app.press(preview).unwrap();
    // Real production timers. The host tests control the clock to check
    // the precise boundaries of the rolling window.
    app.wait_for_within(restart, Duration::from_secs(25))
        .unwrap();
    let attempts = "settings.invoke_setting_action\nmodule.init\nmodule.init\nmodule.init\n";
    assert_eq!(fs::read_to_string(&history).unwrap(), attempts);
    assert!(!app.screen().matches(NOTE).unwrap());
    assert!(!app.shows("private diagnostic 8096"));
    app.press(RESCAN).unwrap();
    app.wait_for_within(restart, WAIT).unwrap();
    assert_eq!(fs::read_to_string(&history).unwrap(), attempts);

    fs::remove_file(&outage).unwrap();
    app.press(restart).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert_eq!(fs::read_to_string(&history).unwrap(), attempts);

    // Manual recovery doesn't grant three more automatic starts. A
    // second outage within the window must still be actionable.
    fs::write(&outage, "").unwrap();
    app.press(preview).unwrap();
    app.wait_for_within(restart, WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app.press("id:sidebar-inbox-btn").unwrap();
    let item = "label:Select Notebook stopped";
    app.wait_for_within(item, WAIT).unwrap();
    app.press(item).unwrap();
    app.wait_for_within("id:inbox-module-restart", WAIT)
        .unwrap();
    assert!(app.shows("All 1"));
    assert!(!app.shows("private diagnostic 8096"));
    fs::remove_file(&outage).unwrap();
    app.press("id:inbox-module-restart").unwrap();
    app.wait_for_gone("id:inbox-module-restart", WAIT).unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert_eq!(
        fs::read_to_string(history).unwrap(),
        format!("{attempts}settings.invoke_setting_action\n")
    );
}

#[test]
fn external_settings_validate_edits_pick_a_secret_and_refresh_after_an_action() {
    use factory_core::{EnvScope, Exposure, ProjectDatabase, SecretKind, SecretRecord, Sharing};

    let temp = tempfile::tempdir().unwrap();
    let token = SecretRecord::new_keychain(
        "NOTES_TOKEN",
        SecretKind::Env {
            scope: EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            exposure: Exposure::AgentAndSteps,
        },
        0,
    );
    ProjectDatabase::open(temp.path().join("factory.db"))
        .unwrap()
        .insert_secret_row(&token)
        .unwrap();
    let mut app = install_window_module(temp.path());
    let settings = SqliteSettings::open(temp.path().join("factory.db")).unwrap();
    let module = ModuleId::from_static("acme.notes");
    let save = "id:prefs-module-acme-notes-setting-note-save";
    let picker = "id:prefs-module-acme-notes-setting-token";
    let preview = "id:prefs-module-acme-notes-setting-action-preview";
    app.wait_for("No preview").unwrap();
    app.type_text(NOTE, "draft").unwrap();
    app.press(save).unwrap();
    app.wait_for("text:/is still a draft/").unwrap();
    assert!(
        !settings
            .load(&module, SettingsScope::Global)
            .unwrap()
            .contains_key("note")
    );

    app.clear(NOTE).unwrap();
    app.type_text(NOTE, "Packing list").unwrap();
    app.press(save).unwrap();
    app.press(preview).unwrap();
    app.wait_for("text:/Choose a token first/").unwrap();
    assert!(!app.screen().matches("text:/Raw RPC message/").unwrap());
    app.press(picker).unwrap();
    app.wait_for("NOTES_TOKEN").unwrap();
    app.press(&format!("{picker}-option-{}", token.id)).unwrap();
    app.press(preview).unwrap();
    app.wait_for("Ready to send: Packing list").unwrap();
    assert!(!app.screen().matches("text:/is still a draft/").unwrap());

    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
    assert!(!app.screen().matches(preview).unwrap());
    app.press(SWITCH).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert_eq!(app.screen().input_text(NOTE).unwrap(), Some("Packing list"));
    assert_eq!(
        app.screen().input_text(picker).unwrap(),
        Some("NOTES_TOKEN")
    );
    assert!(
        settings
            .permits_secret(&module, SettingsScope::Global, &token.id)
            .unwrap()
    );
    app.wait_for("No preview").unwrap();
    app.press(preview).unwrap();
    app.wait_for("Ready to send: Packing list").unwrap();
}

#[test]
fn external_commands_and_a_popover_follow_the_window_and_module_switch() {
    let temp = tempfile::tempdir().unwrap();
    enable_demo_mode_in_db(&temp.path().join("factory.db"));
    let mut app = install_window_module(temp.path());
    let toolbar = "id:module-toolbar-acme-notes-sync";
    let menu = "id:module-toolbar-acme-notes-notes";
    let status = "id:module-status-acme-notes-sync";
    let inbox = "id:module-status-acme-notes-inbox";
    let card = "id:module-view-acme-notes-inbox";
    let palette = "id:palette-module-acme-notes-acme-notes-sync";
    assert!(app.shows("Sync Notes (⇧⌘X), Add Note, Run Notes"));
    assert!(app.shows(concat!(
        "View menu: Add Note · Project menu: Sync Notes · Workflow menu: Add Note · ",
        "Run menu: Run Notes · Toolbar: Sync, Notes · Status bar: Sync Now, Read Notes"
    )));

    // The focused text editor takes precedence over the window's key binding.
    // The application menu still handles the Project item's shortcut.
    app.type_text(NOTE, "focus").unwrap();
    app.press_key("mod+shift+x").unwrap();
    app.wait_for("sync from menu on dashboard").unwrap();
    app.press_window_close("preferences").unwrap();
    app.press_key("mod+shift+x").unwrap();
    app.wait_for("sync from shortcut on dashboard").unwrap();
    app.press(toolbar).unwrap();
    app.wait_for("sync from toolbar on dashboard").unwrap();
    app.press(menu).unwrap();
    let items = app.menu().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].label, "Add Note");
    assert_eq!(items[1].label, "Run Notes");
    assert!(items[1].disabled);
    app.choose_menu_item("Add Note").unwrap();
    app.wait_for("add from toolbar on dashboard").unwrap();
    app.press(status).unwrap();
    app.wait_for("sync from status_bar on dashboard").unwrap();

    app.press_key("mod+k").unwrap();
    app.wait_for(palette).unwrap();
    assert!(app.shows("Notebook"));
    assert!(app.shows("⇧⌘X"));
    assert!(app.shows("Add Note"));
    assert!(!app.shows("Run Notes"));
    app.press(palette).unwrap();
    app.wait_for("sync from palette on dashboard").unwrap();

    app.press(inbox).unwrap();
    app.wait_for("One unread note").unwrap();
    assert!(app.screen().matches(&format!("{card}-badge")).unwrap());
    app.press(&format!("{card}-action-read")).unwrap();
    app.wait_for("All caught up").unwrap();
    app.wait_for("Marked as read").unwrap();

    app.press_key("mod+,").unwrap();
    app.wait_for(SWITCH).unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
    for item in [toolbar, menu, status, inbox, card] {
        assert!(!app.screen().matches(item).unwrap(), "{item}");
    }
    app.press_window_close("preferences").unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for("Go to Dashboard").unwrap();
    assert!(!app.screen().matches(palette).unwrap());
    app.press_key("escape").unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for(SWITCH).unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    for item in [toolbar, menu, status, inbox] {
        assert_eq!(app.screen().count(item).unwrap(), 1, "{item}");
    }
    assert!(!app.screen().matches(card).unwrap());
    app.press_key("mod+k").unwrap();
    app.wait_for(palette).unwrap();
    assert_eq!(app.screen().count(palette).unwrap(), 1);
    app.press_key("escape").unwrap();
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    assert!(!app.screen().matches(toolbar).unwrap());
    app.press(menu).unwrap();
    app.choose_menu_item("Run Notes").unwrap();
    app.wait_for("report from toolbar on workflow_run for api-gateway (running)")
        .unwrap();
    app.press(inbox).unwrap();
    app.wait_for("One unread note").unwrap();
}

const PINS: &str = "id:module-sidebar-acme-notes-pins";
const HISTORY_TAB: &str = "id:wf-tab-module-acme-notes-history";
const HISTORY: &str = "id:module-view-acme-notes-history";
const TASK: &str = "id:module-view-acme-notes-task";

fn open_notes_run(home: &Path) -> App {
    enable_demo_mode_in_db(&home.join("factory.db"));
    let mut app = install_window_module(home);
    assert!(app.shows(
        "Sidebar: Pinned Notes · Run view: Note History · Step inspector: Task Notes (agent tasks)"
    ));
    app.press_window_close("preferences").unwrap();
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("Pin Fix until tests pass").unwrap();
    app.wait_for("api-gateway pins: 0").unwrap();
    assert!(!app.screen().matches(HISTORY).unwrap());
    app.press(HISTORY_TAB).unwrap();
    app.wait_for("Notes for Fix until tests pass").unwrap();
    app
}

#[test]
fn external_views_follow_project_and_step_selection_and_refresh_only_the_requested_section() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = open_notes_run(temp.path());
    assert!(app.screen().selected(HISTORY_TAB).unwrap());
    for place in [PINS, HISTORY, TASK] {
        assert!(
            app.screen()
                .matches(&format!("{place}-badge >> text:Notebook"))
                .unwrap(),
            "{place}"
        );
    }

    let pin = format!("{TASK}-action-pin");
    let share = format!("{TASK}-action-share");
    assert!(!app.screen().enabled(&share).unwrap());
    assert_eq!(
        app.screen().accessibility_state(&pin).unwrap().checked,
        Some(nsh_core::Checked::False)
    );
    app.press(&pin).unwrap();
    app.wait_for("Pinned Fix until tests pass").unwrap();
    app.wait_for("api-gateway pins: 1").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(
        app.screen().accessibility_state(&pin).unwrap().checked,
        Some(nsh_core::Checked::True)
    );
    assert!(app.screen().enabled(&share).unwrap());
    // The peer requested a refresh of the sidebar only. The open tab keeps its snapshot.
    assert!(app.shows("Pins at last refresh: 0"));
    // Share replies with a replacement document instead of asking for a redraw.
    app.press(&share).unwrap();
    app.wait_for(&format!("{TASK} >> text:Shared Fix until tests pass"))
        .unwrap();
    assert!(!app.screen().matches(&share).unwrap());

    app.press("id:wf-step-card-4").unwrap();
    app.wait_for("Notes for Review gate").unwrap();
    assert!(app.shows("Pins at last refresh: 1"));
    assert!(!app.screen().matches(TASK).unwrap());
    app.press("role:treeitem[marketing-site]").unwrap();
    app.press("id:sidebar-work-queue-2").unwrap();
    app.wait_for("marketing-site pins: 0").unwrap();
    assert!(!app.screen().matches(HISTORY_TAB).unwrap());
    app.press(&format!("{PINS}-toggle")).unwrap();
    app.wait_for_gone("marketing-site pins: 0", WAIT).unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state(&format!("{PINS}-toggle"))
            .unwrap()
            .expanded,
        Some(false)
    );
}

#[test]
fn failed_and_invalid_external_renders_can_be_retried_in_their_card() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = open_notes_run(temp.path());
    let error = format!("{HISTORY}-error");
    let retry = format!("{HISTORY}-retry");
    app.press(&format!("{HISTORY}-action-import")).unwrap();
    app.wait_for(&format!("{error} >> text:/Notes service offline/"))
        .unwrap();
    assert!(!app.screen().matches("text:/Raw RPC message/").unwrap());
    app.press(&retry).unwrap();
    app.wait_for(&format!("{error} >> text:/action id/"))
        .unwrap();
    assert!(!app.shows("Invalid import"));

    // The window and other views of the same peer remain usable between retries.
    app.press("id:module-status-acme-notes-sync").unwrap();
    app.wait_for("sync from status_bar on workflow_run")
        .unwrap();
    assert!(app.shows("Pin Fix until tests pass"));
    assert!(app.shows("api-gateway pins: 0"));
    assert!(app.shows("Run usage"));
    app.press(&retry).unwrap();
    app.wait_for("Imported notes").unwrap();
    assert!(!app.screen().matches(&error).unwrap());
    app.press("id:wf-tab-diff").unwrap();
    app.wait_for("id:wf-run-diff-toggle-all").unwrap();
}

fn notes_definitions(source: &Path, version: &str, period: &str) {
    use factory_module_api::definitions::DefinitionBundle;

    let definitions = DefinitionBundle::new()
        .with_agent(
            "scribe",
            "---\nname: Note taker\nprovider: claude\n---\nRecord decisions.\n",
        )
        .with_skill("minutes", "End with a list of action items.\n")
        .with_composite(
            "summarize",
            r#"id: summarize
initial: Write
states:
  Write:
    invoke:
      id: write
      src: bruk.agent
      input:
        agent: acme.notes/scribe
        skills: [acme.notes/minutes]
        prompt: Write the minutes.
      onDone: {target: done}
  done: {type: final}
"#,
        )
        .with_workflow(
            period,
            format!(
                r#"id: {period}
meta: {{bruk: {{name: Notes for the {period}}}}}
initial: Summarize
states:
  Summarize:
    invoke: {{id: summarize, src: composite/acme.notes/summarize, onDone: {{target: done}}}}
  done: {{type: final}}
"#
            ),
        );

    let mut package = notes_package();
    package["entrypoint"] = json!("notes");
    package["manifest"]["version"] = json!(version);
    package["manifest"]["capabilities"] = json!([]);
    package["manifest"]["contributions"] = json!({"definitions": definitions.manifest()});
    fs::create_dir_all(source).unwrap();
    fs::write(source.join("module.json"), package.to_string()).unwrap();
    fs::write(
        source.join("definitions.json"),
        json!(definitions).to_string(),
    )
    .unwrap();
    Peer::Notes.install(source).unwrap();
}

const SUMMARIZE: &str = "id:wfe-add-composite/acme.notes/summarize";

fn check_notes_catalogs(app: &mut App, period: Option<&str>) {
    for (id, name) in [(1, "alpha"), (2, "beta")] {
        let workflows = format!("id:sidebar-workflows-{id}");
        if !app.screen().matches(&workflows).unwrap() {
            app.press(&format!("role:treeitem[{name}]")).unwrap();
        }
        app.press(&workflows).unwrap();
        let count = if period.is_some() { 4 } else { 3 };
        app.wait_for_within(&format!("{name} · {count} workflows · 0 running"), WAIT)
            .unwrap();
        assert!(app.shows("Built-in"));
        if let Some(period) = period {
            let row = format!("id:wfo-row-{period}");
            app.wait_for(&format!("{row}-origin >> text:Module · Notes"))
                .unwrap();
            app.press(&row).unwrap();
            app.press("id:wfo-inspector-edit").unwrap();
            app.wait_for(SUMMARIZE).unwrap();
            // Validation visits the composite and checks its qualified agent and skill.
            app.press("id:wfe-header-validate").unwrap();
            app.wait_for("text:/^0 errors/").unwrap();
            app.press("id:wfe-header-back").unwrap();
        } else {
            assert!(!app.shows("Module · Notes"));
        }
        app.press(&format!("id:sidebar-chats-{id}")).unwrap();
        app.press("id:chat-new-agent").unwrap();
        app.wait_for("role:option[No agent]").unwrap();
        let agent = "role:option[Note taker (Module · Notes)]";
        assert_eq!(app.screen().matches(agent).unwrap(), period.is_some());
        app.press("role:option[No agent]").unwrap();
    }
}

#[test]
fn external_definitions_follow_replacement_disable_and_removal_in_every_project() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    for name in ["alpha", "beta"] {
        let project = home.join(name);
        fs::create_dir(&project).unwrap();
        db.register_project(name, project, "main", "").unwrap();
    }
    let source = home.join("download");
    notes_definitions(&source, "1.2.0", "day");
    let mut app = modules(home);
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    assert!(app.shows("Agents: scribe · Composites: summarize · Workflows: day · Skills: minutes"));
    app.press(APPROVE).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    check_notes_catalogs(&mut app, Some("day"));

    notes_definitions(&source, "1.3.0", "week");
    app.press_key("mod+,").unwrap();
    app.wait_for(REPLACE).unwrap();
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(REPLACE).unwrap();
    app.wait_for_within("1.3.0", WAIT).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    check_notes_catalogs(&mut app, Some("week"));

    // An open editor must stop offering the composite as soon as the package is off.
    app.press("id:sidebar-workflows-2").unwrap();
    app.press("id:wfo-row-fix-issue").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for(SUMMARIZE).unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for(SWITCH).unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().matches(SUMMARIZE).unwrap());
    app.press("id:wfe-header-back").unwrap();
    check_notes_catalogs(&mut app, None);

    app.press_key("mod+,").unwrap();
    app.wait_for(SWITCH).unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    check_notes_catalogs(&mut app, Some("week"));

    app.press_key("mod+,").unwrap();
    app.wait_for(UNINSTALL).unwrap();
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone(ROW, WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    check_notes_catalogs(&mut app, None);
}

fn install_tracker(home: &Path, verify: bool) -> App {
    let mut app = modules(home);
    let installed = home.join("modules/external/acme.notes");
    fs::create_dir_all(&installed).unwrap();
    let mut package = notes_package();
    package["entrypoint"] = json!("notes");
    if verify {
        package["features"] = json!(["operation.verify"]);
    }
    package["manifest"]["contributions"] = json!({"issue_sources":["notes"]});
    fs::write(installed.join("module.json"), package.to_string()).unwrap();
    Peer::Notes.install(&installed).unwrap();
    app.press(RESCAN).unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app
}

#[test]
fn a_saved_tracker_connection_survives_disable_and_failed_start() {
    use factory_config::{ProjectSettings, ProjectSources};
    use factory_types::{IssueSourceKind, ProjectIntake, WorkKind};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let repo = home.join("alpha");
    fs::create_dir(&repo).unwrap();
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    let project = db.register_project("alpha", &repo, "main", "").unwrap();
    let mut settings = ProjectSettings::empty("alpha", repo.to_str().unwrap(), "main");
    settings.sources = ProjectSources::default();
    settings.set_issue_source(IssueSourceKind::Module("notes".into()));
    let source_id = settings.sources.first().unwrap().id.clone();
    let mut intake = ProjectIntake::new("Notes", source_id.clone(), WorkKind::Issue);
    intake.workflow_name = Some("fix-issue".into());
    settings.auto_start_matching_work = false;
    let intake_id = intake.id;
    settings.intakes.add(intake).unwrap();
    db.save_project_settings(project.id, &settings).unwrap();

    let installed = home.join("modules/external/acme.notes");
    let mut app = install_tracker(home, false);
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for_within("id:wq-header-sync", WAIT).unwrap();
    app.press("id:wq-header-sync").unwrap();
    app.wait_for_within("id:wq-card-notes-issue-7", WAIT)
        .unwrap();
    assert!(app.shows("Write a note"));
    assert!(app.shows("1 open issue doesn't match the intake rules"));
    assert!(!app.screen().matches("id:wq-card-notes-issue-8").unwrap());
    for failed in [false, true] {
        app.press_key("mod+,").unwrap();
        app.wait_for_within(SWITCH, WAIT).unwrap();
        if failed {
            fs::write(installed.join("notes"), "#!/bin/sh\nexit 1\n").unwrap();
        }
        app.press(SWITCH).unwrap();
        let state = if failed {
            "id:prefs-module-acme-notes-error"
        } else {
            "id:prefs-module-acme-notes-off"
        };
        app.wait_for_within(state, WAIT).unwrap();
        app.press_window_close("preferences").unwrap();
        app.press("id:wq-header-sync").unwrap();
        app.wait_until_idle().unwrap();
        app.press_key("mod+shift+,").unwrap();
        app.wait_for_within("id:ps-source-status-notes", WAIT)
            .unwrap();
        app.wait_for_within("id:ps-source-unavailable-notes", WAIT)
            .unwrap();
        app.wait_for_within(&format!("id:ps-intake-unavailable-{intake_id}"), WAIT)
            .unwrap();
        let saved = db.load_project_settings(project.id).unwrap().unwrap();
        let connection = &saved.sources.get(&source_id).unwrap().settings;
        assert!(!connection.connected);
        let reason = connection.last_error.as_deref().unwrap();
        assert!(
            reason.contains(if failed { "failed" } else { "turned off" }),
            "{reason}"
        );
        let queue = db.load_project_work_queue(project.id).unwrap().unwrap();
        let key = factory_types::WorkKey::new(source_id.clone(), WorkKind::Issue, 7);
        assert!(!queue.automatic_start_allowed(queue.work_item(&key).unwrap()));
        assert!(db.list_all_workflow_runs().unwrap().is_empty());
        app.press("id:sidebar-work-queue-1").unwrap();
    }
}

fn posting_module(home: &Path) -> App {
    posting_module_with_verifier(home, false)
}

fn posting_module_with_verifier(home: &Path, verify: bool) -> App {
    use factory_module_api::{
        StepTypeId,
        steps::{StepPort, StepTypeDescriptor},
    };
    let repo = init_origin_repo(&home.join("alpha"));
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(
        workflows.join("notify.yaml"),
        r#"id: notify
meta: {bruk: {name: Notify}}
initial: Post
states:
  Post:
    invoke:
      id: post
      src: module/acme.notes/post
      input: {channel: releases}
      onDone: {target: done}
      onError: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    db.register_project("alpha", &repo, "trunk", "").unwrap();
    let mut app = modules(home);
    let installed = home.join("modules/external/acme.notes");
    fs::create_dir_all(&installed).unwrap();
    let mut package = notes_package();
    package["entrypoint"] = json!("notes");
    package["manifest"]["contributions"] = json!({"step_types":["post"]});
    if verify {
        package["features"] = json!(["operation.verify"]);
    }
    fs::write(installed.join("module.json"), package.to_string()).unwrap();
    let descriptor = StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
        .with_input(StepPort::text("channel", "Channel").with_required(true))
        .with_output(StepPort::text("reference", "Reference"))
        .with_writes(false);
    let step = json!({"descriptor":descriptor,"schema":descriptor.default_schema()});
    fs::write(installed.join("step.json"), step.to_string()).unwrap();
    Peer::Notes.install(&installed).unwrap();
    app.press(RESCAN).unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-notify", WAIT).unwrap();
    app.press("id:wfo-row-notify").unwrap();
    app
}

fn post(app: &mut App) {
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();
}

#[test]
fn external_step_in_the_editor_and_runner_uses_the_same_ports() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut app = posting_module(home);
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for_within("id:wfe-add-module/acme.notes/post", WAIT)
        .unwrap();
    app.press("id:wfe-state-Post").unwrap();
    app.wait_for("id:wfe-module-step-post-channel").unwrap();
    assert!(app.shows("Module · Notes"));
    assert!(app.shows("steps.post.reference · text"));
    app.press("id:wfe-header-validate").unwrap();
    app.wait_for("text:/^0 errors/").unwrap();
    app.press("id:wfe-header-back").unwrap();
    post(&mut app);
    let run = wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    let journal = db.workflow_journal(1, &run).unwrap().unwrap();
    let visit = &journal.checkpoint().state().snapshot.history()[0];
    let factory_workflow_runtime::execution::VisitResult::Completed(output) = &visit.result else {
        panic!("step did not supply outputs: {visit:?}");
    };
    assert_eq!(output["reference"], "r-1");
    let posts = fs::read_to_string(home.join("modules/posts")).unwrap();
    serde_json::from_str::<factory_module_api::verification::OperationId>(&posts).unwrap();
    assert_eq!(
        fs::read_to_string(home.join("modules/attempts")).unwrap(),
        "1\n"
    );
}

#[test]
fn lost_reply_keeps_the_original_dispatch_even_with_an_error_transition() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut app = posting_module(home);
    fs::write(home.join("modules/lose-reply"), "").unwrap();
    post(&mut app);
    app.wait_for_within("Recover Run", WAIT).unwrap();
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    let saved = db.list_all_workflow_runs().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].status,
        factory_core::RunExecutionState::Interrupted
    );
    let journal = db.workflow_journal(1, &saved[0].id).unwrap().unwrap();
    let posts = fs::read_to_string(home.join("modules/posts")).unwrap();
    let operation: factory_module_api::verification::OperationId =
        serde_json::from_str(&posts).unwrap();
    assert_eq!(journal.issued().len(), 1);
    assert!(journal.issued()[0].uncertain());
    assert_eq!(journal.issued()[0].operation_id(), operation);
}

fn scribe(source: &Path, version: &str, name: &str) {
    use factory_module_api::{
        AgentProviderId,
        agent::{AgentDescriptor, AgentStatus, AuthStatus, InstallStatus},
        settings::SelectChoice,
    };
    let mut package = notes_package();
    package["entrypoint"] = json!("notes");
    package["manifest"]["version"] = json!(version);
    package["manifest"]["contributions"] = json!({"agent_providers":["scribe"]});
    fs::create_dir_all(source).unwrap();
    fs::write(source.join("module.json"), package.to_string()).unwrap();
    let descriptor = AgentDescriptor::new(AgentProviderId::from_static("scribe"), name, "Sc");
    let status = AgentStatus::new(InstallStatus::installed("4.2.0"), AuthStatus::signed_in())
        .with_model(SelectChoice::new("light", format!("{name} Light")));
    let provider = json!({"descriptor":descriptor,"status":status});
    fs::write(source.join("agent.json"), provider.to_string()).unwrap();
    Peer::Notes.install(source).unwrap();
}

#[test]
fn a_local_provider_follows_the_live_package_in_settings_projects_and_chats() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    let db = factory_core::ProjectDatabase::open(home.join("factory.db")).unwrap();
    db.register_project("alpha", init_origin_repo(&home.join("alpha")), "trunk", "")
        .unwrap();
    let mut app = modules(home);
    scribe(&source, "1.2.0", "Scribe");
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press("id:prefs-tab-providers").unwrap();
    app.wait_for("role:button[Add Account]").unwrap();
    app.press("role:button[Add Account]").unwrap();
    app.wait_for_within("role:menuitem[Add Scribe]", WAIT)
        .unwrap();
    app.press("role:menuitem[Add Scribe]").unwrap();
    app.wait_for_within("id:prefs-scribe-module-install", WAIT)
        .unwrap();
    app.wait_for_within("text:/4\\.2\\.0/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    let check = |app: &mut App, name: &str| {
        app.press_key("mod+shift+,").unwrap();
        app.wait_for("id:ps-tab-providers").unwrap();
        app.press("id:ps-tab-providers").unwrap();
        app.wait_for_within(&format!("role:radio[{name}]"), WAIT)
            .unwrap();
        app.press("id:sidebar-chats-1").unwrap();
        app.wait_for_within("id:chat-new-provider-scribe", WAIT)
            .unwrap();
        app.press("id:chat-new-provider-scribe").unwrap();
        app.wait_until_idle().unwrap();
        app.press("id:chat-new-model").unwrap();
        let option = format!("role:option[{name} Light]");
        app.wait_for_within(&option, WAIT).unwrap();
        app.press(&option).unwrap();
    };
    check(&mut app, "Scribe");
    scribe(&source, "1.3.0", "Journal");
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within(ROW, WAIT).unwrap();
    app.press(ROW).unwrap();
    app.wait_for_within(REPLACE, WAIT).unwrap();
    app.on_open_dialog(vec![source.join("module.json")])
        .unwrap();
    app.press(REPLACE).unwrap();
    app.wait_for_within("1.3.0", WAIT).unwrap();
    app.wait_for_within("text:/^Running ·/", WAIT).unwrap();
    app.press("id:prefs-tab-providers").unwrap();
    app.wait_for_within("role:tab[Journal]", WAIT).unwrap();
    app.wait_for_within("text:/4\\.2\\.0/", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    check(&mut app, "Journal");
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within(SWITCH, WAIT).unwrap();
    app.press(SWITCH).unwrap();
    app.wait_for_within("id:prefs-module-acme-notes-off", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_for_gone("id:chat-new-provider-scribe", WAIT)
        .unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for_within(UNINSTALL, WAIT).unwrap();
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone(ROW, WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().matches("id:chat-new-provider-scribe").unwrap());
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-tab-providers").unwrap();
    app.wait_for("Available accounts").unwrap();
    assert!(!app.screen().matches("role:radio[Journal]").unwrap());
    assert!(
        db.load_preferences()
            .unwrap()
            .unwrap()
            .agent_account("scribe")
            .is_some()
    );
}

fn install_vault(home: &Path) -> App {
    let out = home.join("packages");
    let package = package_example("vault", &out).unwrap();
    let mut app = modules(home);
    app.on_open_dialog(vec![package.zip]).unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within("id:prefs-module-acme-vault-approve", WAIT)
        .unwrap();
    app.press("id:prefs-module-acme-vault-approve").unwrap();
    app
}

fn vault_calls(path: &Path, op: &str) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.split_whitespace().next() == Some(op))
        .count()
}

#[test]
fn packaged_vault_offers_only_reviewed_destinations_and_keeps_links_local() {
    use factory_core::{ProjectDatabase, secrets::SecretOrigin};

    const LOGIN: &str = "id:prefs-module-acme-vault-setting-action-token";
    const VALUE: &str = "id:prefs-secrets-app-value-input";
    const WORK: &str = "id:secret-prefer-acme.vault-work";

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let path = home.join("factory.db");
    let repo = home.join("billing");
    fs::create_dir(&repo).unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("Billing", &repo, "main", "").unwrap();
    let mut app = install_vault(home);
    let field = format!("{LOGIN}-input");
    app.wait_for_within(&field, WAIT).unwrap();
    let calls = home.join("modules/acme.vault/data/calls");
    let count = |op| vault_calls(&calls, op);
    assert_eq!(count("token") + count("browser"), 0);
    app.type_text(&field, "synthetic-password").unwrap();
    assert!(!app.screen().shows("synthetic-password"));
    app.press(LOGIN).unwrap();
    app.wait_for_within(&field, WAIT).unwrap();
    assert_eq!(app.screen().input_text(&field).unwrap(), Some(""));
    assert_eq!(count("token"), 1);
    app.press("id:prefs-module-acme-vault-setting-action-browser")
        .unwrap();
    app.wait_for_within(&field, WAIT).unwrap();
    assert_eq!(count("browser"), 1);

    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for_within(WORK, WAIT).unwrap();
    assert!(
        !app.screen()
            .matches("id:secret-prefer-acme.vault-shared")
            .unwrap()
    );
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());
    layout.assert_within_sides(WORK, "id:prefs-surface");
    app.press("id:prefs-secrets-add-app-btn").unwrap();
    app.type_text(VALUE, "synthetic-draft").unwrap();
    // Changing preferences cannot redirect an open form.
    app.press(WORK).unwrap();
    assert!(app.shows("Store new in Keychain. Keychain receives the value."));
    app.press(&format!("{VALUE}-store-acme.vault-work"))
        .unwrap();
    assert_eq!(app.screen().input_text(VALUE).unwrap(), Some(""));
    app.type_text(VALUE, "synthetic-hidden").unwrap();
    app.press(&format!("{VALUE}-link")).unwrap();
    assert_eq!(
        app.screen().input_text(&format!("{VALUE}-query")).unwrap(),
        Some("")
    );
    let query = format!("{VALUE}-query");
    app.type_text(&query, "nonexistent").unwrap();
    app.press(&format!("{VALUE}-find")).unwrap();
    app.wait_for_within("No matching items.", WAIT).unwrap();
    app.press(&format!("{VALUE}-create")).unwrap();
    assert_eq!(app.screen().input_text(VALUE).unwrap(), Some(""));
    app.type_text("id:prefs-secrets-app-name-input", "SERVICE_KEY")
        .unwrap();
    app.type_text(VALUE, "synthetic-value").unwrap();
    app.press("id:prefs-secrets-app-save").unwrap();
    app.wait_for_within("Saved app secret 'SERVICE_KEY' in Work.", WAIT)
        .unwrap();
    let managed = db.list_secrets().unwrap().pop().unwrap();
    assert_eq!(managed.binding.origin, SecretOrigin::Managed);
    assert_eq!(count("create"), 1);

    let find = |app: &mut App, id: &str, reference: &str| {
        app.type_text(&format!("id:{id}-query"), reference).unwrap();
        app.press(&format!("id:{id}-find")).unwrap();
        let choice = format!("id:{id}-item-0");
        app.wait_for_within(&choice, WAIT).unwrap();
        app.press(&choice).unwrap();
    };
    app.press("id:prefs-secrets-add-credential-btn").unwrap();
    app.type_text("id:prefs-secrets-credential-name-input", "Work token")
        .unwrap();
    app.press("id:prefs-secrets-credential-value-input-link")
        .unwrap();
    let parent = managed.binding.item_id.as_ref().unwrap();
    find(
        &mut app,
        "prefs-secrets-credential-value-input",
        &format!("{parent}/pin"),
    );
    app.press("id:prefs-secrets-credential-save").unwrap();
    app.wait_for_within("id:prefs-credential-update-Work token", WAIT)
        .unwrap();
    assert_eq!(count("read"), 0);
    assert_eq!(count("create"), 1);
    app.press("id:prefs-secret-update-SERVICE_KEY").unwrap();
    assert!(app.shows("Replacing this value may also affect Work token (GitHub token). You cannot delete the vault item while these bindings exist. Removing it from Bruk leaves the other links intact."));
    assert!(
        !app.screen()
            .matches(&format!("id:secret-delete-vault-{}", managed.id))
            .unwrap()
    );
    app.type_text("id:prefs-secret-update-input", "new")
        .unwrap();
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for_within("Updated 'SERVICE_KEY'.", WAIT).unwrap();
    assert_eq!(count("replace"), 1);
    app.press("id:prefs-secret-delete-SERVICE_KEY").unwrap();
    app.wait_for_within("Removed secret 'SERVICE_KEY'.", WAIT)
        .unwrap();
    let linked = db.list_secrets().unwrap().pop().unwrap();
    assert_eq!(linked.binding.origin, SecretOrigin::Linked);
    assert_eq!(linked.binding.item_id, managed.binding.item_id);
    assert_eq!(count("delete"), 0);
    app.press("id:prefs-credential-update-Work token").unwrap();
    find(&mut app, "prefs-credential-update-input", "deploy/key");
    app.press("id:prefs-credential-update-save").unwrap();
    app.wait_for_within("Updated 'Work token'.", WAIT).unwrap();
    assert_eq!(
        db.get_secret(&linked.id)
            .unwrap()
            .unwrap()
            .binding
            .reference,
        "deploy/token"
    );
    app.press("id:prefs-credential-delete-Work token").unwrap();
    app.wait_for_within("Unlinked secret 'Work token'.", WAIT)
        .unwrap();
    assert_eq!(count("delete"), 0);

    app.press_window_close("preferences").unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("Billing · Issues & intake").unwrap();
    app.press("id:ps-tab-environment").unwrap();
    app.press("id:ps-env-add-btn").unwrap();
    app.type_text("id:ps-env-key-input", "PROJECT_KEY").unwrap();
    app.press("id:ps-env-secret-checkbox").unwrap();
    app.type_text("id:ps-env-value-input", "synthetic-hidden")
        .unwrap();
    app.press("id:ps-env-secret-checkbox").unwrap();
    assert_eq!(
        app.screen().input_text("id:ps-env-value-input").unwrap(),
        Some("")
    );
    app.press("id:ps-env-secret-checkbox").unwrap();
    app.press("id:ps-env-value-input-store-acme.vault-shared")
        .unwrap();
    assert!(!app.screen().matches("id:ps-env-value-input").unwrap());
    find(&mut app, "ps-env-value-input", "deploy/token");
    app.press("id:ps-env-save").unwrap();
    app.wait_for_within("id:ps-secret-row-PROJECT_KEY", WAIT)
        .unwrap();
    app.press("id:ps-tab-general").unwrap();
    app.press("id:ps-use-token-btn").unwrap();
    app.press("id:ps-token-input-link").unwrap();
    find(&mut app, "ps-token-input", "deploy/token");
    app.press("id:ps-token-save").unwrap();
    app.wait_for_within(
        "Personal access token · Billing GitHub token (Work · Deploy · Token)",
        WAIT,
    )
    .unwrap();
    let settings = db.load_project_settings(project.id).unwrap().unwrap();
    let pat = db
        .get_secret(&settings.github_pat_id.unwrap())
        .unwrap()
        .unwrap();
    assert!(pat.is_github_token());
    assert_eq!(pat.binding.origin, SecretOrigin::Linked);
    let records = db.list_secrets().unwrap();
    assert!(records.iter().any(|r| r.project_id() == Some(project.id)
        && r.binding.store == "shared"
        && r.binding.origin == SecretOrigin::Linked));
    assert_eq!(count("create"), 1);
    assert_eq!(count("delete"), 0);
    assert_eq!(count("read"), 0);
    assert_eq!(count("replace"), 1);
    for file in [path.clone(), path.with_extension("db-wal"), calls.clone()] {
        if let Ok(bytes) = fs::read(file) {
            assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-"));
        }
    }
    assert_eq!(fs::read_dir(repo).unwrap().count(), 0);
}

#[test]
fn packaged_vault_rechecks_a_lost_reply_without_replaying_and_confirms_remote_deletion() {
    use factory_core::{ProjectDatabase, secrets::SecretOrigin};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let db = ProjectDatabase::open(home.join("factory.db")).unwrap();
    let mut app = install_vault(home);
    let data = home.join("modules/acme.vault/data");
    let count = |op| vault_calls(&data.join("calls"), op);
    app.press("id:prefs-tab-secrets").unwrap();
    let work = "id:secret-prefer-acme.vault-work";
    app.wait_for_within(work, WAIT).unwrap();
    app.press(work).unwrap();
    assert_eq!(
        count("token") + count("browser") + count("find") + count("read"),
        0
    );
    fs::write(data.join("locked"), "").unwrap();
    app.press("id:secret-stores-refresh").unwrap();
    app.wait_for_within(
        "Preferred store unavailable (acme.vault/work). Choose a store before saving.",
        WAIT,
    )
    .unwrap();
    app.press("id:prefs-secrets-add-app-btn").unwrap();
    assert!(
        !app.screen()
            .matches("id:prefs-secrets-app-value-input")
            .unwrap()
    );
    fs::remove_file(data.join("locked")).unwrap();
    app.press("id:secret-stores-refresh").unwrap();
    app.wait_for_within("id:prefs-secrets-app-value-input", WAIT)
        .unwrap();
    app.type_text("id:prefs-secrets-app-name-input", "RELEASE_KEY")
        .unwrap();
    app.type_text("id:prefs-secrets-app-value-input", "synthetic-value")
        .unwrap();
    fs::write(data.join("drop-next"), "").unwrap();
    fs::write(data.join("pending"), "").unwrap();
    app.press("id:prefs-secrets-app-save").unwrap();
    // The peer commits the create, exits without replying, then reconnects automatically.
    let pending = "Create in Work is pending. Check again later.";
    app.wait_until(
        "the provider reports a pending write",
        Duration::from_secs(25),
        |screen| {
            count("status") >= 1
                && screen.shows(pending)
                && screen.shows("Review the outstanding secret operation in Inbox › Setup.")
        },
    )
    .unwrap();
    let row = db.list_secrets().unwrap().pop().unwrap();
    assert!(row.pending.is_some());
    assert!(!app.screen().matches("id:prefs-secrets-app-save").unwrap());
    assert_eq!(count("create"), 1);
    assert!(count("status") >= 1);
    assert!(
        !app.screen()
            .matches("id:prefs-secret-update-RELEASE_KEY")
            .unwrap()
    );
    app.press_window_close("preferences").unwrap();
    app.press("id:sidebar-inbox-btn").unwrap();
    let item = format!("label:Select RELEASE_KEY: Secret store · {pending}");
    app.wait_for_within(&item, WAIT).unwrap();
    app.press(&item).unwrap();
    app.press("id:inbox-secret-fix").unwrap();
    app.wait_for_within(pending, WAIT).unwrap();
    assert_eq!(count("create"), 1);
    fs::remove_file(data.join("pending")).unwrap();
    app.press(&format!("id:secret-recheck-{}", row.id)).unwrap();
    app.wait_for_within("id:prefs-secret-update-RELEASE_KEY", WAIT)
        .unwrap();
    let row = db.get_secret(&row.id).unwrap().unwrap();
    assert!(row.pending.is_none());
    assert!(!app.shows("Review the outstanding secret operation in Inbox › Setup."));
    assert_eq!(row.binding.origin, SecretOrigin::Managed);
    assert_eq!(count("create"), 1);
    app.press("id:prefs-secret-update-RELEASE_KEY").unwrap();
    let delete = format!("id:secret-delete-vault-{}", row.id);
    let alert = app.open_alert(&delete);
    assert_eq!(
        alert.title,
        Some(format!("Delete {} from Work?", row.binding.item_label))
    );
    app.choose_alert("Cancel");
    assert_eq!(count("delete"), 0);
    app.open_alert(&delete);
    app.choose_alert("Delete Vault Item");
    app.wait_for_within("Deleted secret 'RELEASE_KEY'.", WAIT)
        .unwrap();
    assert!(db.list_secrets().unwrap().is_empty());
    assert_eq!(count("delete"), 1);
    assert_eq!(count("create"), 1);
    app.press_window_close("preferences").unwrap();
    app.wait_for_gone(&item, WAIT).unwrap();
    assert_eq!(
        count("token") + count("browser") + count("find") + count("read"),
        0
    );
}
