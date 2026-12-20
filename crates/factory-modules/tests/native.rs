#![cfg(unix)]

#[path = "support/native.rs"]
mod support;

use std::{
    fs,
    process::Command,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::CancelToken;
use factory_module_protocol::RpcError;
use factory_modules::{
    HostError, ModuleHost, ModuleHostConfig,
    native::{NativeModule, RestartStatus},
    packages::Package,
};
use factory_test_peer::Peer;
use serde_json::{Value, json};
use support::{assert_reaped, wait_for};
use tempfile::tempdir;

const LIMIT: Duration = Duration::from_secs(5);

fn install(host: &ModuleHost, mode: Peer) -> Package {
    let source = tempdir().unwrap();
    mode.install(source.path()).unwrap();
    let declaration = json!({
        "entrypoint": mode.name(),
        "protocol": {"major": 1, "minor": 3},
        "features": ["future", "operation.verify"],
        "required_features": ["operation.verify"],
        "manifest": {
            "id": "test.peer", "name": "Peer", "version": "1.0",
            "api_version": {"major": 0, "minor": 5},
            "contributions": {"settings_pane": true},
            "capabilities": [{"kind": "settings"}]
        }
    });
    fs::write(source.path().join("module.json"), declaration.to_string()).unwrap();
    host.install_package(source.path(), &CancelToken::new())
        .unwrap()
}

fn approve(host: &ModuleHost, package: &Package) {
    host.approve_package(&host.review_package(package.id()).unwrap())
        .unwrap();
}

fn launch(host: &Arc<ModuleHost>, package: &Package) -> Result<Arc<NativeModule>, String> {
    host.start_native(package.id().clone())
        .recv_timeout(LIMIT)
        .unwrap()
}

#[test]
fn launch_rechecks_approval_enabled_state_and_static_metadata_before_spawning() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, Peer::Handshake);
    assert!(launch(&host, &package).err().unwrap().contains("approve"));
    approve(&host, &package);
    host.set_package_enabled(package.id(), false).unwrap();
    assert!(launch(&host, &package).err().unwrap().contains("Turn on"));
    host.set_package_enabled(package.id(), true).unwrap();

    let path = package.directory.join("module.json");
    let original = fs::read(&path).unwrap();
    for (field, value, reason) in [
        (
            "/manifest/capabilities",
            json!([{"kind":"storage"}]),
            "approve",
        ),
        ("/protocol/major", json!(2), "protocol"),
        ("/manifest/api_version/major", json!(2), "API"),
        ("/required_features", json!(["future"]), "feature"),
    ] {
        let mut changed: Value = serde_json::from_slice(&original).unwrap();
        *changed.pointer_mut(field).unwrap() = value;
        fs::write(&path, changed.to_string()).unwrap();
        let err = launch(&host, &package).err().unwrap();
        assert!(err.contains(reason), "{field}: {err}");
    }
    assert!(!package.directory.join("pids").exists());
}

#[test]
fn incompatible_or_unreviewed_live_declarations_are_reaped_before_init() {
    for (change, value, reason) in [
        ("/protocol/major", json!(2), "protocol"),
        ("/manifest/api_version/major", json!(2), "API"),
        ("/required_features", json!(["future"]), "feature"),
        ("/manifest/id", json!("test.other"), "declaration"),
        ("/manifest/version", json!("2.0"), "declaration"),
        (
            "/manifest/capabilities",
            json!([{"kind":"storage"}]),
            "declaration",
        ),
        ("/manifest/contributions", json!({}), "declaration"),
        ("/features", json!(["operation.verify"]), "declaration"),
    ] {
        let root = tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(root.path()),
            vec![],
        ));
        let package = install(&host, Peer::Handshake);
        let mut live: Value =
            serde_json::from_slice(&fs::read(package.directory.join("module.json")).unwrap())
                .unwrap();
        live.as_object_mut().unwrap().remove("entrypoint");
        *live.pointer_mut(change).unwrap() = value;
        fs::write(package.directory.join("live.json"), live.to_string()).unwrap();
        approve(&host, &package);
        let err = launch(&host, &package).err().unwrap();
        assert!(err.contains(reason), "{change}: {err}");
        assert!(!err.contains("secret-value"));
        assert!(!package.directory.join("module.init").exists());
        assert_reaped(&package);
    }
}

#[test]
fn error_and_malformed_hello_replies_are_sanitized_and_reaped() {
    for (mode, reason) in [
        (Peer::ErrorHello, "Native module request failed"),
        (Peer::MalformedHello, "Invalid native module protocol frame"),
    ] {
        let root = tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(root.path()),
            vec![],
        ));
        let package = install(&host, mode);
        approve(&host, &package);
        let err = launch(&host, &package).err().unwrap();
        assert!(
            err.contains("module.hello") && err.contains(reason),
            "{mode:?}: {err}"
        );
        assert!(!err.contains("secret-value"));
        assert!(!package.directory.join("module.init").exists());
        assert_reaped(&package);
    }
}

#[test]
fn notes_serves_calls_while_another_startup_is_silent() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let silent = install(&host, Peer::SilentHello);
    let example = host
        .install_package(support::notes().path(), &CancelToken::new())
        .unwrap();
    approve(&host, &silent);
    approve(&host, &example);
    let started = Instant::now();
    let pending = host.start_native(silent.id().clone());
    wait_for("silent peer to receive hello", || {
        silent.directory.join("module.hello").exists()
    });
    let notes = launch(&host, &example).unwrap();
    assert_eq!(notes.registration()["settings_pane"], true);
    let schema = notes
        .peer()
        .call(
            "settings.settings_schema",
            json!({}),
            &CancelToken::new(),
            LIMIT,
        )
        .unwrap();
    assert_eq!(schema["sections"][0]["id"], "notes");
    assert!(matches!(
        pending.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    let err = pending.recv_timeout(LIMIT).unwrap().err().unwrap();
    assert!(started.elapsed() < LIMIT);
    assert!(
        err.contains("module.hello") && err.contains("timed out"),
        "{err}"
    );
    assert_reaped(&silent);
    host.shutdown();
    assert!(notes.peer().is_closed());
}

#[test]
fn simultaneous_starts_share_one_peer_with_no_credentials_or_early_access() {
    // Give the host fake secrets without changing the environment of parallel tests.
    if std::env::var_os("BRUK_NATIVE_TEST_CHILD").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "simultaneous_starts_share_one_peer_with_no_credentials_or_early_access",
            ])
            .env("BRUK_NATIVE_TEST_CHILD", "1")
            .env("GH_TOKEN", "fake-github-token")
            .env("OP_SERVICE_ACCOUNT_TOKEN", "fake-service-token")
            .env("SESSION_SECRET", "fake-session-secret")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, Peer::EarlySettings);
    approve(&host, &package);
    let pending = host.start_native(package.id().clone());
    let module = launch(&host, &package).unwrap();
    let same = pending.recv_timeout(LIMIT).unwrap().unwrap();
    assert!(Arc::ptr_eq(&same, &module));
    assert_eq!(
        fs::read_to_string(package.directory.join("callbacks")).unwrap(),
        "host.settings.load -32005\n"
    );
    host.stop_native(package.id());
    assert!(module.peer().is_closed());
    assert!(package.directory.join("module.shutdown").exists());
    assert_reaped(&package);
    host.revoke_package(package.id()).unwrap();
    assert!(launch(&host, &package).is_err());
    assert_reaped(&package);
}

#[test]
fn cancellation_reaches_the_pending_call_without_timing_out_the_peer() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, Peer::CancelCall);
    approve(&host, &package);
    let module = launch(&host, &package).unwrap();
    let cancel = CancelToken::new();
    let call = module.clone();
    let stop = cancel.clone();
    let pending = thread::spawn(move || {
        call.peer()
            .call("settings.settings_schema", json!({}), &stop, LIMIT)
    });
    wait_for("settings request", || {
        package.directory.join("settings.settings_schema").exists()
    });
    cancel.cancel();
    assert_eq!(pending.join().unwrap(), Err(RpcError::cancelled()));
    wait_for("matching cancellation", || {
        fs::read_to_string(package.directory.join("callbacks"))
            .is_ok_and(|s| s == "$/cancelRequest\n")
    });
    assert!(!module.peer().is_closed());
    assert!(!module.peer().timed_out());
    host.shutdown();
    assert!(package.directory.join("module.shutdown").exists());
    assert_reaped(&package);
}

#[test]
fn shutdown_reaps_a_peer_that_ignores_the_request() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, Peer::SilentShutdown);
    approve(&host, &package);
    let module = launch(&host, &package).unwrap();
    let started = Instant::now();
    host.shutdown();
    // An immediate process exit would also pass an upper bound alone.
    assert!((Duration::from_millis(500)..Duration::from_secs(2)).contains(&started.elapsed()));
    assert!(module.peer().is_closed());
    assert!(package.directory.join("module.shutdown").exists());
    assert_reaped(&package);
}

#[test]
fn a_hung_peer_fails_other_pending_calls_and_is_reaped_before_recovery() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, Peer::HungCall);
    approve(&host, &package);
    let (changed, changes) = mpsc::channel();
    host.rescan_native(move || {
        let _ = changed.send(());
    });
    changes.recv_timeout(LIMIT).expect("discovery");
    changes.recv_timeout(LIMIT).expect("activation");
    let module = launch(&host, &package).unwrap();

    // Keep a real host call pending while a second request misses its deadline.
    let worker = host.clone();
    let (send, pending) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(worker.module_settings_schema("test.peer"));
    });
    wait_for("peer to block on the first call", || {
        package.directory.join("settings.settings_schema").exists()
    });
    let result = module.peer().call(
        "settings.settings_schema",
        json!({}),
        &CancelToken::new(),
        Duration::from_millis(100),
    );
    assert_eq!(result, Err(RpcError::timeout()));
    assert!(matches!(
        pending.recv_timeout(LIMIT).unwrap(),
        Err(HostError::Module(_))
    ));
    changes.recv_timeout(LIMIT).expect("timeout published");
    assert!(module.peer().is_closed());
    assert!(module.peer().timed_out());
    let row = &host.native_packages()[0];
    assert!(!row.running);
    assert!(row.error.as_deref().unwrap().contains("stopped responding"));
    assert_eq!(
        row.restart,
        Some(RestartStatus::Scheduled {
            attempt: 1,
            delay_secs: 1
        })
    );
    assert_reaped(&package);
    host.set_package_enabled(package.id(), false).unwrap();
}
