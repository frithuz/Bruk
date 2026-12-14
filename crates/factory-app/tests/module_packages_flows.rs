//! Settings › Modules with a local executable and an isolated Bruk folder (BRUK-536).
#![cfg(unix)]

mod common;

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

use common::*;
use factory_module_api::{Capability, ModuleId};
use factory_modules::{SettingsBackend, SqliteSettings, packages::ExternalState};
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
    let mut app = start_with_db(home.join("factory.db"));
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::ModuleHostStarted)
    });
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for(INSTALL).unwrap();
    app
}

// The protocol example reads its own manifest. Count launches outside the installation
// so a replacement or uninstall can't erase the evidence of an unexpected start.
fn notes(dir: &Path, version: &str, hosts: &[&str]) {
    let mut package: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    package["entrypoint"] = json!("start");
    package["manifest"]["version"] = json!(version);
    package["manifest"]["capabilities"] = json!([
        Capability::Settings,
        Capability::network(hosts.iter().copied())
    ]);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("module.json"), package.to_string()).unwrap();
    fs::copy(
        "../../protocol/1.0/examples/acme.notes/bin/notes",
        dir.join("bin/notes"),
    )
    .unwrap();
    let start = dir.join("start");
    fs::write(
        &start,
        "#!/bin/sh\necho start >> ../../launches\nexec ./bin/notes\n",
    )
    .unwrap();
    fs::set_permissions(start, fs::Permissions::from_mode(0o755)).unwrap();
}

fn state(home: &Path) -> Option<ExternalState> {
    SqliteSettings::open(home.join("factory.db"))
        .unwrap()
        .external_state(&ModuleId::from_static("acme.notes"))
        .unwrap()
}

#[test]
fn reviewing_a_local_package_and_declining_it_never_starts_the_executable() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    notes(&source, "1.2.0", &["notes.example.org"]);
    let mut app = modules(home);

    app.on_pick_paths(vec![]).unwrap();
    app.press(INSTALL).unwrap();
    app.wait_until_idle().unwrap();
    assert!(matches!(
        app.screen().file_requests().last(),
        Some(nsh_core::file_dialog::FileRequest::OpenDialog(_))
    ));
    assert!(!app.screen().matches(ROW).unwrap());
    assert!(!app.screen().matches(ERROR).unwrap());

    app.on_pick_paths(vec![source]).unwrap();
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

#[test]
fn failed_update_preserves_the_live_pane_and_broader_access_preserves_the_off_choice() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("download");
    notes(&source, "1.2.0", &["notes.example.org"]);
    let mut app = modules(home);
    app.on_pick_paths(vec![source.clone()]).unwrap();
    app.press(INSTALL).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    app.press(APPROVE).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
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
    assert!(
        Command::new("python3")
            .args(["-I", "-m", "zipfile", "-c"])
            .arg(&archive)
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    app.on_pick_paths(vec![archive]).unwrap();
    app.press(REPLACE).unwrap();
    app.wait_for_within(APPROVE, WAIT).unwrap();
    assert!(app.shows("2.0.0"));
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

    app.press(SWITCH).unwrap();
    app.wait_for_within(NOTE, WAIT).unwrap();
    assert_eq!(
        app.screen().input_text(NOTE).unwrap(),
        Some("Keep this note")
    );
    assert_eq!(fs::read_to_string(&launches).unwrap(), "start\nstart\n");
    app.press(UNINSTALL).unwrap();
    app.press("id:prefs-module-acme-notes-confirm-uninstall")
        .unwrap();
    app.wait_for_gone(ROW, WAIT).unwrap();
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
