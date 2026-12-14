#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleId, ModuleManifest, definitions::DefinitionBundle,
};
use factory_modules::{
    HostError, MemorySettings, ModuleHost, ModuleHostConfig, ModuleHostSlot,
    native::{NativeModule, PackageStatus},
    offline_builtin_modules,
    packages::Package,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const NOTES: &str = "acme.notes";
const EXAMPLE: &str = "../../protocol/1.0/examples/acme.notes";
const LIMIT: Duration = Duration::from_secs(5);

// The second version adds a definition. Its settings request can be held open
// to test the busy check independently of process startup and shutdown.
const PEER: &str = r#"#!/usr/bin/env python3
import json, sys, time
from pathlib import Path

root = Path(__file__).parent
(root / "started").touch()
hello = json.loads((root / "module.json").read_text())
del hello["entrypoint"]
for line in sys.stdin:
    req = json.loads(line)
    method = req["method"]
    if method == "module.hello":
        result = hello
    elif method == "module.init":
        result = json.loads((root / "handlers.json").read_text())
    elif method == "settings.settings_schema":
        (root / "reading").touch()
        while (root / "hold").exists():
            time.sleep(0.01)
        result = {"sections": [{"id": "updated", "title": "Updated notes"}]}
    elif method == "module.shutdown":
        if root.exists():
            (root / "stopped").touch()
        result = None
    else:
        sys.exit(1)
    print(json.dumps(dict(jsonrpc="2.0", id=req["id"], result=result)), flush=True)
    if method == "module.shutdown":
        break
"#;

fn fixture(id: &str, extra_handler: bool) -> TempDir {
    let source = tempdir().unwrap();
    let dir = source.path();
    let bundle = DefinitionBundle::new().with_skill("notes", "Take notes.");
    let mut file: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    file["entrypoint"] = json!("peer");
    file["manifest"]["id"] = json!(id);
    file["manifest"]["version"] = json!("2.0.0");
    file["manifest"]["contributions"]["definitions"] = json!(bundle.manifest());
    let handlers = json!({"settings_pane": true, "definitions": bundle, "commands": extra_handler});
    fs::write(dir.join("module.json"), file.to_string()).unwrap();
    fs::write(dir.join("handlers.json"), handlers.to_string()).unwrap();
    let executable = dir.join("peer");
    fs::write(&executable, PEER).unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    source
}

fn empty_host(root: &TempDir) -> Arc<ModuleHost> {
    Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ))
}

fn install(host: &ModuleHost, source: &Path) -> Package {
    host.install_package(source, &CancelToken::new()).unwrap()
}

fn approve(host: &ModuleHost, package: &Package) {
    host.approve_package(&host.review_package(package.id()).unwrap())
        .unwrap();
}

fn rescan(host: &Arc<ModuleHost>, launches: usize) -> mpsc::Receiver<()> {
    let (changed, events) = mpsc::channel();
    host.rescan_native(move || {
        let _ = changed.send(());
    });
    events.try_recv().expect("static discovery published");
    for _ in 0..launches {
        events
            .recv_timeout(LIMIT)
            .expect("activation result published");
    }
    events
}

fn status(host: &ModuleHost, id: &str) -> PackageStatus {
    host.native_packages()
        .into_iter()
        .find(|item| item.package.id().as_str() == id)
        .expect("discovered package")
}

// Acquire a handle to the already running session so a stale reference can
// be checked after the host retires the corresponding registration.
fn session(host: &Arc<ModuleHost>) -> Arc<NativeModule> {
    let notes = status(host, NOTES);
    assert!(notes.running, "{:?}", notes.error);
    assert!(host.module_info(NOTES).unwrap().enabled);
    host.start_native(notes.package.id().clone())
        .recv_timeout(LIMIT)
        .unwrap()
        .unwrap()
}

#[test]
fn off_and_failed_packages_expose_only_static_metadata_alongside_working_modules() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        offline_builtin_modules(),
    ));
    let builtins = host.module_infos();
    let sources = host.issue_sources();
    let definitions = host.definitions();
    assert!(!sources.is_empty());
    let notes = install(&host, Path::new(EXAMPLE));
    let bad = install(&host, fixture("acme.broken", true).path());
    fs::create_dir(root.path().join("external/acme.invalid")).unwrap();
    rescan(&host, 0);
    assert_eq!(host.package_failures().len(), 1);
    assert_eq!(host.module_infos().len(), builtins.len() + 2);
    assert!(host.is_native(NOTES));
    assert!(!host.is_native("bruk.github"));
    let info = host.module_info(NOTES).unwrap();
    assert_eq!(&info.manifest, notes.manifest());
    assert!(info.has_settings_pane());
    assert!(!info.enabled);
    assert_eq!(status(&host, NOTES).additional, [Capability::Settings]);
    assert!(host.set_module_enabled(NOTES, true).is_err());
    assert!(!bad.directory.join("started").exists());
    assert!(matches!(
        host.module_settings_schema(NOTES),
        Err(HostError::ModuleOff { .. })
    ));

    approve(&host, &notes);
    approve(&host, &bad);
    rescan(&host, 2);
    let failed = status(&host, "acme.broken");
    assert!(!failed.running);
    assert!(failed.error.unwrap().contains("module.init"));
    assert!(!host.module_info("acme.broken").unwrap().enabled);
    assert!(host.module_settings_schema("acme.broken").is_err());
    assert_eq!(host.definitions(), definitions);
    assert!(bad.directory.join("stopped").exists());
    assert!(host.module_infos().starts_with(&builtins));
    assert_eq!(host.issue_sources(), sources);
    assert!(
        host.module_settings_schema(NOTES)
            .unwrap()
            .field("note")
            .is_some()
    );
    let peer = session(&host);
    host.shutdown();
    assert!(peer.peer().is_closed());
}

#[test]
fn disable_reenable_update_and_remove_retire_the_old_session_and_its_contributions() {
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let notes = install(&host, Path::new(EXAMPLE));
    let id = notes.id();
    approve(&host, &notes);
    rescan(&host, 1);
    let first = session(&host);
    rescan(&host, 0);
    assert!(Arc::ptr_eq(&first, &session(&host)));
    let values = [("note".into(), json!("Keep me"))].into_iter().collect();
    host.save_module_settings(NOTES, &values).unwrap();
    host.set_package_enabled(id, false).unwrap();
    rescan(&host, 0);
    assert!(first.peer().is_closed());
    assert!(!host.module_info(NOTES).unwrap().enabled);
    assert!(!status(&host, NOTES).state.unwrap().enabled);
    assert!(host.module_settings_schema(NOTES).is_err());
    assert_eq!(host.module_settings(NOTES).unwrap(), values);

    host.set_package_enabled(id, true).unwrap();
    rescan(&host, 1);
    let second = session(&host);
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(
        host.module_settings_schema(NOTES).unwrap().sections[0].id,
        "notes"
    );
    host.replace_package(id, fixture(NOTES, false).path(), &CancelToken::new())
        .unwrap();
    assert!(second.peer().is_closed());
    rescan(&host, 1);
    let updated = session(&host);
    assert_eq!(host.module_info(NOTES).unwrap().manifest.version, "2.0.0");
    assert_eq!(
        host.module_settings_schema(NOTES).unwrap().sections[0].id,
        "updated"
    );
    assert_eq!(host.module_settings(NOTES).unwrap(), values);
    assert_eq!(host.definitions()[0].1.skills[0].id, "notes");

    host.uninstall_package(id).unwrap();
    assert!(updated.peer().is_closed());
    rescan(&host, 0);
    assert!(host.native_packages().is_empty());
    assert!(host.module_info(NOTES).is_none());
    assert!(host.definitions().is_empty());
    assert!(!host.is_native(NOTES));
}

#[test]
fn rescanning_a_manual_update_with_broader_access_withdraws_the_old_contributions() {
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let notes = install(&host, fixture(NOTES, false).path());
    approve(&host, &notes);
    rescan(&host, 1);
    let running = session(&host);
    assert_eq!(host.definitions().len(), 1);

    let path = notes.directory.join("module.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    file["manifest"]["capabilities"] = json!([Capability::Settings, Capability::Storage]);
    fs::write(path, file.to_string()).unwrap();
    rescan(&host, 0);
    assert!(running.peer().is_closed());
    assert!(!host.module_info(NOTES).unwrap().enabled);
    assert!(host.definitions().is_empty());
    assert_eq!(status(&host, NOTES).additional, [Capability::Storage]);

    approve(&host, &notes);
    rescan(&host, 1);
    let replacement = session(&host);
    fs::rename(&notes.directory, root.path().join("removed")).unwrap();
    rescan(&host, 0);
    assert!(replacement.peer().is_closed());
    assert!(host.module_info(NOTES).is_none());
    assert!(host.definitions().is_empty());
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "wait for the child process to mark receipt of the request"
)]
fn a_pending_settings_request_keeps_the_module_busy_without_blocking_registry_reads() {
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let notes = install(&host, fixture(NOTES, false).path());
    approve(&host, &notes);
    rescan(&host, 1);
    let hold = notes.directory.join("hold");
    fs::write(&hold, []).unwrap();
    let worker = host.clone();
    let request = thread::spawn(move || worker.module_settings_schema(NOTES));
    let deadline = Instant::now() + LIMIT;
    while !notes.directory.join("reading").exists() {
        assert!(
            Instant::now() < deadline,
            "settings request did not reach peer"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let id = notes.id();
    assert!(host.module_info(NOTES).unwrap().enabled);
    assert!(host.set_package_enabled(id, false).is_err());
    assert!(
        host.replace_package(id, Path::new(EXAMPLE), &CancelToken::new())
            .is_err()
    );
    assert!(host.uninstall_package(id).is_err());
    assert!(host.review_package(id).unwrap().can_launch());
    fs::remove_file(hold).unwrap();
    request.join().unwrap().unwrap();
    host.uninstall_package(id).unwrap();
}

#[test]
fn a_disconnection_notifies_observers_after_withdrawing_the_handlers() {
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let notes = install(&host, fixture(NOTES, false).path());
    approve(&host, &notes);
    let changes = rescan(&host, 1);
    let running = session(&host);
    assert_eq!(host.definitions().len(), 1);
    running.peer().close();
    changes.recv_timeout(LIMIT).expect("disconnect published");
    assert!(status(&host, NOTES).error.is_some());
    assert!(!host.module_info(NOTES).unwrap().enabled);
    assert!(host.module_settings_schema(NOTES).is_err());
    assert!(host.definitions().is_empty());
}

#[test]
fn replacing_the_host_and_quitting_stop_their_respective_sessions() {
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let host = empty_host(&first);
    let notes = install(&host, Path::new(EXAMPLE));
    approve(&host, &notes);
    rescan(&host, 1);
    let old = session(&host);
    let slot = ModuleHostSlot::running(host.clone());
    let start = slot.begin_start();
    let next = empty_host(&second);
    let other = install(&next, Path::new(EXAMPLE));
    rescan(&next, 0);
    assert!(!status(&next, NOTES).running);
    slot.started(start, next.clone());
    assert!(old.peer().is_closed());
    assert!(host.module_settings_schema(NOTES).is_err());
    approve(&next, &other);
    rescan(&next, 1);
    let current = session(&next);
    slot.shutdown();
    assert!(current.peer().is_closed());
    assert!(slot.current().is_none());
}

#[test]
fn an_approved_installation_never_starts_implicitly_or_displaces_a_test_module() {
    struct InProcess;
    impl Module for InProcess {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static(NOTES), "Fixture", "1")
        }
    }

    let root = tempdir().unwrap();
    let settings = Arc::new(MemorySettings::new());
    let config = || {
        ModuleHostConfig::new(root.path())
            .with_settings(settings.clone())
            .isolated()
    };
    let installer = ModuleHost::start(config(), vec![]);
    let notes = install(&installer, fixture(NOTES, false).path());
    approve(&installer, &notes);
    installer.shutdown();

    let offline = ModuleHost::start(config(), offline_builtin_modules());
    assert!(offline.review_package(notes.id()).unwrap().can_launch());
    assert_eq!(
        offline.discover_packages().packages,
        std::slice::from_ref(&notes)
    );
    assert!(offline.module_info(NOTES).is_none());
    assert!(offline.native_packages().is_empty());
    offline.shutdown();
    assert!(!notes.directory.join("started").exists());

    let host = Arc::new(ModuleHost::start(config(), vec![Arc::new(InProcess)]));
    rescan(&host, 0);
    assert!(status(&host, NOTES).error.is_some());
    assert!(!host.is_native(NOTES));
    assert_eq!(host.modules(), [InProcess.manifest()]);
    assert_eq!(host.module_infos().len(), 1);
    assert!(host.module_info(NOTES).unwrap().enabled);
    host.set_module_enabled(NOTES, false).unwrap();
    assert!(!host.module_info(NOTES).unwrap().enabled);
    host.shutdown();
    assert!(!notes.directory.join("started").exists());
}

#[test]
fn bad_definition_bundles_do_not_publish_partial_registrations() {
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let ok = install(&host, fixture("acme.good", false).path());
    approve(&host, &ok);
    let notes = json!({"id": "notes", "source": "Take notes."});
    let other = json!({"id":"other","source":"private source"});
    let invalid = [
        json!({"skills":[]}),
        json!({"skills":[notes,other]}),
        json!({"skills":[notes,{"id":"notes","source":"private source"}]}),
        json!({"skills":[notes],"skils":[other]}),
        json!({"skills":[["notes","private source"]]}),
        json!({"skills":[{"id":"notes","source":{"text":"private source"}}]}),
    ];
    for (i, definitions) in invalid.iter().enumerate() {
        let source = fixture(&format!("acme.bad{i}"), false);
        let handlers = json!({"settings_pane":true, "definitions":definitions});
        fs::write(source.path().join("handlers.json"), handlers.to_string()).unwrap();
        approve(&host, &install(&host, source.path()));
    }
    rescan(&host, invalid.len() + 1);
    for i in 0..invalid.len() {
        let id = format!("acme.bad{i}");
        let package = status(&host, &id);
        assert!(!package.running);
        assert!(!package.error.unwrap().contains("private source"));
        assert!(host.module_settings_schema(&id).is_err());
    }
    assert!(host.module_settings_schema("acme.good").is_ok());
    assert_eq!(host.definitions().len(), 1);
    assert_eq!(host.definitions()[0].0.id.as_str(), "acme.good");
}
