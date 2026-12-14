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
    native::{NativeModule, PackageStatus, RestartStatus},
    offline_builtin_modules,
    packages::Package,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const NOTES: &str = "acme.notes";
const EXAMPLE: &str = "../../protocol/1.0/examples/acme.notes";
const LIMIT: Duration = Duration::from_secs(5);
const FIRST_RETRY: RestartStatus = RestartStatus::Scheduled {
    attempt: 1,
    delay_secs: 1,
};

// The second version adds a definition. Its settings request can be held open
// to test the busy check independently of process startup and shutdown.
const PEER: &str = r#"#!/usr/bin/env python3
import json, sys, time
from pathlib import Path

root = Path(__file__).parent
with (root / "started").open("a") as starts:
    print("start", file=starts)
hello = json.loads((root / "module.json").read_text())
del hello["entrypoint"]
for line in sys.stdin:
    req = json.loads(line)
    method = req["method"]
    if method == "module.hello":
        if (root / "mismatch").exists():
            hello["manifest"]["version"] = "unreviewed"
        result = hello
    elif method == "module.init":
        result = json.loads((root / "handlers.json").read_text())
    elif method == "settings.settings_schema":
        (root / "reading").touch()
        while (root / "hold").exists():
            time.sleep(0.01)
        result = {"sections": [{"id": "updated", "title": "Updated notes"}]}
    elif method == "settings.invoke_setting_action":
        # The write succeeded, but the caller never received its reply.
        with (root / "effects").open("a") as effects:
            print(req["params"]["action_id"], file=effects)
        sys.exit(23)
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
    assert_eq!(status(&host, NOTES).restart, None);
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
    let offline = status(&host, NOTES);
    assert!(offline.error.is_some());
    assert_eq!(offline.restart, Some(FIRST_RETRY));
    assert_eq!(host.native_revision(NOTES), None);
    assert!(!host.module_info(NOTES).unwrap().enabled);
    assert!(host.module_settings_schema(NOTES).is_err());
    assert!(host.definitions().is_empty());
    host.set_package_enabled(notes.id(), false).unwrap();
    assert_eq!(status(&host, NOTES).restart, None);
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

#[cfg(feature = "testing")]
mod recovery {
    use super::*;
    use factory_modules::{FakeClock, SettingsBackend};

    fn clocked_host(root: &TempDir, clock: &FakeClock) -> Arc<ModuleHost> {
        Arc::new(ModuleHost::start(
            ModuleHostConfig::new(root.path()).with_clock(clock.clone()),
            vec![],
        ))
    }

    fn approved(host: &ModuleHost, id: &str) -> Package {
        let package = install(host, fixture(id, false).path());
        approve(host, &package);
        package
    }

    fn starts(package: &Package) -> usize {
        fs::read_to_string(package.directory.join("started"))
            .unwrap()
            .lines()
            .count()
    }

    fn wait_for(
        host: &ModuleHost,
        changes: &mpsc::Receiver<()>,
        id: &str,
        ready: impl Fn(&PackageStatus) -> bool,
    ) -> PackageStatus {
        let deadline = Instant::now() + LIMIT;
        loop {
            changes
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("{e} waiting for {id}: {:?}", status(host, id)));
            let row = status(host, id);
            if ready(&row) {
                return row;
            }
        }
    }

    fn crash(host: &ModuleHost, changes: &mpsc::Receiver<()>, id: &str) -> PackageStatus {
        assert!(matches!(
            host.invoke_module_setting_action(id, "append", &Default::default()),
            Err(HostError::Module(_))
        ));
        let row = wait_for(host, changes, id, |s| !s.running);
        assert!(row.error.is_some());
        assert_eq!(host.native_revision(id), None);
        row
    }

    #[test]
    fn a_crash_restarts_only_the_process_and_never_replays_the_action() {
        let root = tempdir().unwrap();
        let clock = FakeClock::new();
        let host = clocked_host(&root, &clock);
        let notes = approved(&host, NOTES);
        let good = approved(&host, "acme.good");
        let changes = rescan(&host, 2);
        let old = session(&host);
        let revision = host.native_revision(NOTES).unwrap();
        let healthy = host.native_revision("acme.good").unwrap();
        let pending = crash(&host, &changes, NOTES);
        assert_eq!(pending.restart, Some(FIRST_RETRY));
        assert!(old.peer().is_closed());
        assert_eq!(host.definitions().len(), 1);
        assert_eq!(&host.definitions()[0].0.id, good.id());
        assert!(host.module_settings_schema("acme.good").is_ok());

        // Rescanning while waiting must neither bypass nor reset the original deadline.
        clock.advance(Duration::from_millis(999));
        rescan(&host, 0);
        assert_eq!(status(&host, NOTES).restart, pending.restart);
        assert!(
            host.start_native(notes.id().clone())
                .recv_timeout(LIMIT)
                .unwrap()
                .is_err()
        );
        assert_eq!(starts(&notes), 1);
        clock.advance(Duration::from_millis(1));
        let recovered = wait_for(&host, &changes, NOTES, |s| s.running);
        assert_eq!(recovered.restart, None);
        assert_eq!(recovered.error, None);
        assert_ne!(recovered.revision, revision);
        assert!(!Arc::ptr_eq(&old, &session(&host)));
        assert!(host.module_settings_schema(NOTES).is_ok());
        assert_eq!(host.definitions().len(), 2);
        assert_eq!(host.native_revision("acme.good"), Some(healthy));
        assert_eq!(starts(&good), 1);
        assert_eq!(starts(&notes), 2);
        assert_eq!(
            fs::read_to_string(notes.directory.join("effects")).unwrap(),
            "append\n"
        );
        host.uninstall_package(notes.id()).unwrap();
    }

    #[test]
    fn failing_handshakes_exhaust_only_this_modules_budget_until_manual_restart() {
        let root = tempdir().unwrap();
        let clock = FakeClock::new();
        let host = clocked_host(&root, &clock);
        let notes = approved(&host, NOTES);
        approved(&host, "acme.other");
        let changes = rescan(&host, 2);
        let mut failure = crash(&host, &changes, NOTES);
        let mismatch = notes.directory.join("mismatch");
        fs::write(&mismatch, []).unwrap();
        for (attempt, delay_secs) in [(1, 1), (2, 2), (3, 4)] {
            let scheduled = Some(RestartStatus::Scheduled {
                attempt,
                delay_secs,
            });
            assert_eq!(failure.restart, scheduled);
            clock.advance(Duration::from_secs(delay_secs) - Duration::from_millis(1));
            assert_eq!(starts(&notes), usize::from(attempt));
            assert_eq!(status(&host, NOTES).restart, scheduled);
            clock.advance(Duration::from_millis(1));
            failure = wait_for(&host, &changes, NOTES, |s| {
                s.restart != scheduled && s.restart != Some(RestartStatus::Starting)
            });
            assert!(!failure.running);
            assert!(failure.error.is_some());
            assert_eq!(host.definitions().len(), 1);
        }
        assert_eq!(failure.restart, Some(RestartStatus::Stopped));
        assert!(failure.error.unwrap().contains("Restart Module"));
        fs::remove_file(mismatch).unwrap();
        rescan(&host, 0);
        assert_eq!(status(&host, NOTES).restart, Some(RestartStatus::Stopped));

        // An unrelated module still has its own full allowance.
        let other = crash(&host, &changes, "acme.other");
        assert_eq!(other.restart, Some(FIRST_RETRY));
        clock.advance(Duration::from_secs(1));
        wait_for(&host, &changes, "acme.other", |s| s.running);
        assert_eq!(starts(&notes), 4);

        host.restart_native(notes.id()).unwrap();
        let manual = rescan(&host, 1);
        assert!(status(&host, NOTES).running);
        assert_eq!(starts(&notes), 5);
        let failed_again = crash(&host, &manual, NOTES);
        assert_eq!(failed_again.restart, Some(RestartStatus::Stopped));
    }

    #[test]
    fn a_retry_rechecks_both_the_package_and_the_stored_approval() {
        for change in ["approval", "package"] {
            let root = tempdir().unwrap();
            let clock = FakeClock::new();
            let settings = Arc::new(MemorySettings::new());
            let host = Arc::new(ModuleHost::start(
                ModuleHostConfig::new(root.path())
                    .with_clock(clock.clone())
                    .with_settings(settings.clone()),
                vec![],
            ));
            let notes = approved(&host, NOTES);
            let changes = rescan(&host, 1);
            crash(&host, &changes, NOTES);
            // Change one input outside the host, without triggering a rescan.
            if change == "approval" {
                settings.save_external_state(notes.id(), None).unwrap();
            } else {
                let path = notes.directory.join("module.json");
                let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                file["manifest"]["version"] = json!("3.0.0");
                fs::write(path, file.to_string()).unwrap();
                assert!(host.review_package(notes.id()).unwrap().can_launch());
            }
            clock.advance(Duration::from_secs(1));
            let blocked = wait_for(&host, &changes, NOTES, |s| s.restart.is_none());
            assert!(!blocked.running, "{change}");
            assert_eq!(starts(&notes), 1);
            assert!(host.definitions().is_empty());
        }
    }

    #[test]
    fn manual_restart_supersedes_the_timer_and_deliberate_stop_stays_stopped() {
        let root = tempdir().unwrap();
        let clock = FakeClock::new();
        let host = clocked_host(&root, &clock);
        let notes = approved(&host, NOTES);
        let changes = rescan(&host, 1);
        let pending = crash(&host, &changes, NOTES);
        assert_eq!(pending.restart, Some(FIRST_RETRY));

        host.restart_native(notes.id()).unwrap();
        assert_eq!(status(&host, NOTES).restart, Some(RestartStatus::Starting));
        assert!(host.restart_native(notes.id()).is_err());
        assert_eq!(
            changes.recv_timeout(LIMIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        let manual = rescan(&host, 1);
        let active = session(&host);
        host.stop_native(notes.id());
        assert!(active.peer().is_closed());
        assert!(notes.directory.join("stopped").exists());
        assert_eq!(
            manual.recv_timeout(LIMIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );

        clock.advance(Duration::from_secs(300));
        let row = status(&host, NOTES);
        assert!(!row.running);
        assert_eq!(row.restart, None);
        assert_eq!(row.error, None);
        assert!(host.definitions().is_empty());
        assert_eq!(starts(&notes), 2);
    }

    #[test]
    fn retiring_the_installation_cancels_the_queued_retry() {
        for action in ["disable", "replace", "uninstall", "reset", "shutdown"] {
            let root = tempdir().unwrap();
            let clock = FakeClock::new();
            let host = clocked_host(&root, &clock);
            let notes = approved(&host, NOTES);
            let changes = rescan(&host, 1);
            let pending = crash(&host, &changes, NOTES);
            assert_eq!(pending.restart, Some(FIRST_RETRY));
            let id = notes.id();
            match action {
                "disable" => host.set_package_enabled(id, false).unwrap(),
                "replace" => {
                    host.replace_package(id, fixture(NOTES, false).path(), &CancelToken::new())
                        .unwrap();
                }
                "uninstall" => host.uninstall_package(id).unwrap(),
                "reset" => host.cancel_native_restarts(),
                "shutdown" => ModuleHostSlot::running(host.clone()).shutdown(),
                _ => unreachable!(),
            }
            // The retry must release its observer without any clock advance.
            assert_eq!(
                changes.recv_timeout(LIMIT),
                Err(mpsc::RecvTimeoutError::Disconnected),
                "{action}"
            );
            clock.advance(Duration::from_secs(300));
            assert!(
                host.native_packages()
                    .iter()
                    .all(|p| !p.running && p.restart.is_none())
            );
            assert!(host.definitions().is_empty());
            match action {
                "replace" => {
                    assert!(!notes.directory.join("started").exists());
                    rescan(&host, 1);
                    assert!(status(&host, NOTES).running);
                    assert_eq!(starts(&notes), 1);
                }
                "uninstall" => assert!(!notes.directory.exists()),
                _ => assert_eq!(starts(&notes), 1),
            }
        }
    }
}

#[test]
fn standalone_relay_and_direct_otlp_have_independent_grants_and_lifetimes() {
    use factory_module_api::{
        agent::{UsageReport, UsageScope},
        secret::SecretString,
    };
    use factory_modules::telemetry::{DIRECT_METRICS, DIRECT_TRACES, Operation, Outcome};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        process::Command,
    };
    const ID: &str = "acme.relay";
    let package = tempdir().unwrap();
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-module");
    assert!(
        Command::new("python3")
            .arg(example.join("package.py"))
            .args(["--example", "relay"])
            .arg(package.path())
            .env("CARGO_NET_OFFLINE", "true")
            .status()
            .unwrap()
            .success()
    );
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    let source = package.path().join("acme.relay.zip");
    let relay = install(&host, &source);
    let id = relay.id();
    rescan(&host, 0);
    assert!(host.exporter_offer(ID).is_err());
    approve(&host, &relay);
    let changes = rescan(&host, 1);
    assert!(status(&host, ID).running, "{:?}", status(&host, ID).error);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    host.save_module_settings(
        ID,
        &[("port".into(), json!(port.to_string()))]
            .into_iter()
            .collect(),
    )
    .unwrap();
    assert!(host.telemetry.route_ids().is_empty());
    let (tx, rx) = mpsc::channel();
    let receiver = thread::spawn(move || {
        // Relay, three routes together, direct following disconnect, relay after restart.
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(LIMIT)).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut head).unwrap() > 0);
            }
            let head = head.to_ascii_lowercase();
            let size = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut data = vec![0; size];
            reader.read_exact(&mut data).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
            let body = serde_json::from_slice::<Value>(&data).unwrap();
            assert!(!body.to_string().contains("CANARY"));
            assert_eq!(
                head.contains("authorization: bearer canary"),
                head.starts_with("post /v1/traces ")
            );
            tx.send(body).unwrap();
        }
    });
    let recv = || rx.recv_timeout(LIMIT).unwrap();
    let configure = |direct: bool, metrics: bool, chats: bool| {
        let mut page = host.telemetry_page().unwrap();
        for (key, value) in [
            ("enabled", true),
            ("module.acme.relay.traces", true),
            ("module.acme.relay.metrics", true),
            ("module.acme.relay.chats", chats),
            ("traces.traces", direct),
            ("metrics.metrics", metrics),
        ] {
            page.values.insert(key.into(), json!(value));
        }
        for signal in ["traces", "metrics"] {
            page.values.insert(
                format!("{signal}.endpoint"),
                json!(format!("http://127.0.0.1:{port}/v1/{signal}")),
            );
        }
        host.save_telemetry(
            &page,
            [
                SecretString::new(if direct { "Bearer CANARY" } else { "" }),
                SecretString::new(""),
            ],
        )
        .unwrap();
    };
    configure(false, false, true);
    let recording = host.telemetry.record("compare");
    let chat = host.telemetry.start(Operation::Chat);
    let chat_ctx = chat.context().context;
    let mut turn = chat.child(Operation::Turn);
    let mut usage = UsageReport::new(UsageScope::Turn);
    usage.input_tokens = 100;
    usage.output_tokens = 20;
    turn.fields().usage = Some(usage);
    turn.fields().content.prompt = Some("CANARY".into());
    turn.finish(Outcome::Success);
    chat.finish(Outcome::Success);
    let payload = recv();
    let rows = payload["rows"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|r| r["parent"] == chat_ctx.span_id && r["trace"] == chat_ctx.trace_id)
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r["measure"] == "bruk.usage.tokens" && r["unit"] == "{token}")
            .map(|r| r["amount"].as_f64().unwrap())
            .sum::<f64>(),
        120.
    );
    assert_eq!(recording.spans().len(), 2);
    configure(true, true, false);
    let hidden = host.telemetry.start(Operation::Chat);
    let private = hidden.context().context.trace_id;
    hidden.finish(Outcome::Success);
    let run = host.telemetry.start(Operation::Run);
    let root_id = run.context().context.trace_id;
    run.finish(Outcome::Success);
    let received = [recv(), recv(), recv()];
    let direct = received
        .iter()
        .find(|p| p.get("resourceSpans").is_some())
        .unwrap();
    assert!(direct.to_string().contains(&root_id));
    assert!(direct.to_string().contains(&private));
    assert!(
        received
            .iter()
            .all(|p| !p["rows"].to_string().contains(&private))
    );
    assert!(
        received
            .iter()
            .any(|p| p["rows"].to_string().contains(&root_id))
    );
    assert!(received.iter().any(|p| {
        p["resourceMetrics"]
            .to_string()
            .contains("bruk.operation.completed")
    }));
    configure(true, false, false);
    assert!(host.telemetry.health(DIRECT_METRICS).is_none());
    let stale = host
        .start_native(id.clone())
        .recv_timeout(LIMIT)
        .unwrap()
        .unwrap();
    stale.peer().close();
    changes.recv_timeout(LIMIT).unwrap();
    assert!(host.telemetry.health(ID).is_none());
    host.set_package_enabled(id, false).unwrap();
    host.telemetry
        .start(Operation::Chat)
        .finish(Outcome::Success);
    assert!(recv().get("resourceSpans").is_some());
    host.set_package_enabled(id, true).unwrap();
    rescan(&host, 1);
    assert!(stale.peer().is_closed());
    configure(false, false, true);
    assert!(host.telemetry.health(DIRECT_TRACES).is_none());
    host.telemetry
        .start(Operation::Chat)
        .finish(Outcome::Success);
    assert!(recv().get("rows").is_some());
    receiver.join().unwrap();
    host.uninstall_package(id).unwrap();
    assert!(host.telemetry.health(ID).is_none());
    let again = install(&host, &source);
    approve(&host, &again);
    rescan(&host, 1);
    assert!(host.telemetry.health(ID).is_none());
    host.shutdown();
}

#[test]
fn invalid_ack_and_silent_export_never_claim_success_or_block_shutdown() {
    use factory_modules::telemetry::{Grant, Operation, Outcome};
    let dir = tempdir().unwrap();
    let root = tempdir().unwrap();
    let host = empty_host(&root);
    const ID: &str = "acme.relay";
    let mut file: Value = serde_json::from_str(include_str!(
        "../../../examples/native-module/relay/module.json"
    ))
    .unwrap();
    file["entrypoint"] = json!("peer");
    fs::write(dir.path().join("module.json"), file.to_string()).unwrap();
    let script = dir.path().join("peer");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json,sys
from pathlib import Path
root=Path(__file__).parent
hello=json.loads((root/"module.json").read_text())
del hello["entrypoint"]
for line in sys.stdin:
    req=json.loads(line)
    method=req["method"]
    if method=="module.hello":
        result=hello
    elif method=="module.init":
        result=hello["manifest"]["contributions"]
    elif method=="telemetry.destination":
        result={"endpoint":"http://127.0.0.1:1/records","project":"fixture"}
    elif method=="telemetry.export":
        if (root/"seen").exists():
            (root/"silent").touch()
            continue
        (root/"seen").touch()
        result={"status":"delivered","unexpected":"invalid"}
    elif method=="$/cancelRequest":
        continue
    else:
        result=None
    print(json.dumps(dict(jsonrpc="2.0",id=req["id"],result=result)),flush=True)
    if method=="module.shutdown":
        break
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let relay = install(&host, dir.path());
    approve(&host, &relay);
    rescan(&host, 1);
    assert!(status(&host, ID).running, "{:?}", status(&host, ID).error);
    let offer = host.exporter_offer(ID).unwrap().unwrap();
    host.approve_exporter(
        &offer,
        Grant {
            traces: true,
            ..Grant::default()
        },
    )
    .unwrap();
    let wait = |ready: &dyn Fn() -> bool| {
        let end = Instant::now() + LIMIT;
        while !ready() {
            assert!(Instant::now() < end);
            // Poll the black-box executable's marker or its worker status.
            thread::park_timeout(Duration::from_millis(10));
        }
    };
    host.telemetry
        .start(Operation::Run)
        .finish(Outcome::Success);
    wait(&|| host.telemetry.health(ID).is_some_and(|s| s.dropped == 1));
    assert!(host.telemetry.health(ID).unwrap().last_success_ns.is_none());
    host.telemetry
        .start(Operation::Chat)
        .finish(Outcome::Success);
    wait(&|| relay.directory.join("silent").exists());
    let start = Instant::now();
    host.shutdown();
    assert!(start.elapsed() < Duration::from_secs(3));
}
