#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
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
use serde_json::{Value, json};
use tempfile::tempdir;

const LIMIT: Duration = Duration::from_secs(5);

// Record progress in the temporary package, independently of the RPC connection.
// The peer can stall or disagree with the static declaration at specific stages.
const PEER: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
root = Path(__file__).parent
with (root / "pids").open("a") as f:
    print(os.getpid(), file=f)

def receive(method):
    req = json.loads(input())
    assert req["method"] == method
    (root / method).touch()
    return req

def respond(req, result):
    print(json.dumps(dict(jsonrpc="2.0", id=req["id"], result=result)), flush=True)

hello = json.loads((root / "module.json").read_text())
del hello["entrypoint"]
manifest = hello["manifest"]
request = receive("module.hello")
# before hello reply
respond(request, hello)
request = receive("module.init")
params = request["params"]
assert params["protocol"] == {"major": 1, "minor": 0}
assert params["features"] == ["operation.verify"]
assert params["api_version"] == manifest["api_version"]
assert params["host"]["app_version"]
respond(request, {"settings_pane": True})
if (root / "hang").exists():
    receive("settings.settings_schema")
    time.sleep(30)
request = receive("module.shutdown")
# before shutdown reply
respond(request, None)
"#;

fn install(host: &ModuleHost, hello: &str, shutdown: &str) -> Package {
    let source = tempdir().unwrap();
    let executable = source.path().join("peer");
    let script = PEER
        .replace("# before hello reply", hello)
        .replace("# before shutdown reply", shutdown);
    fs::write(&executable, script).unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    let declaration = json!({
        "entrypoint": "peer",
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

#[allow(
    clippy::disallowed_methods,
    reason = "the OS exposes neither a channel for peer marker files nor a signal for completed reaping"
)]
fn wait_for(event: &str, observed: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !observed() {
        assert!(Instant::now() < deadline, "timed out waiting for {event}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_reaped(package: &Package) {
    let pids = fs::read_to_string(package.directory.join("pids")).unwrap();
    let pid = pids.trim().parse::<u32>().expect("exactly one launch");
    // The supervisor reserves the PID until the process group's kill grace expires.
    wait_for(&format!("process {pid} to be reaped"), || {
        !Command::new("/bin/kill")
            .arg("-0")
            .arg(pid.to_string())
            .output()
            .unwrap()
            .status
            .success()
    });
}

#[test]
fn launch_rechecks_approval_enabled_state_and_static_metadata_before_spawning() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, "", "");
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
    for (change, reason) in [
        (
            r#"
print(json.dumps(dict(jsonrpc="2.0", id=request["id"],
                     error=dict(code=-32603, message="secret-value"))), flush=True)
time.sleep(30)
"#,
            "module.hello",
        ),
        ("hello['protocol']['major'] = 2", "protocol"),
        ("manifest['api_version']['major'] = 2", "API"),
        ("hello['required_features'] = ['future']", "feature"),
        ("manifest['id'] = 'test.other'", "declaration"),
        ("manifest['version'] = '2.0'", "declaration"),
        (
            "manifest['capabilities'] = [{'kind':'storage'}]",
            "declaration",
        ),
        ("manifest['contributions'] = {}", "declaration"),
        ("hello['features'].remove('future')", "declaration"),
    ] {
        let root = tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(root.path()),
            vec![],
        ));
        let package = install(&host, change, "");
        approve(&host, &package);
        let err = launch(&host, &package).err().unwrap();
        assert!(err.contains(reason), "{change}: {err}");
        assert!(!err.contains("secret-value"));
        assert!(!package.directory.join("module.init").exists());
        assert_reaped(&package);
    }
}

#[test]
fn the_example_serves_calls_while_another_startup_is_silent() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let silent = install(&host, "time.sleep(30)", "");
    let example = host
        .install_package(
            Path::new("../../protocol/1.0/examples/acme.notes"),
            &CancelToken::new(),
        )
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
    let package = install(
        &host,
        r#"
assert not {"GH_TOKEN", "OP_SERVICE_ACCOUNT_TOKEN", "SESSION_SECRET", "BRUK_NATIVE_TEST_CHILD"} & os.environ.keys()
print(json.dumps(dict(jsonrpc="2.0", id=1, method="host.settings.load",
                     params={"scope":{"scope":"global"}})), flush=True)
reply = json.loads(input())
assert reply["id"] == 1 and reply["error"]["code"] == -32005
"#,
        "",
    );
    approve(&host, &package);
    let pending = host.start_native(package.id().clone());
    let module = launch(&host, &package).unwrap();
    let same = pending.recv_timeout(LIMIT).unwrap().unwrap();
    assert!(Arc::ptr_eq(&same, &module));
    host.stop_native(package.id());
    assert!(module.peer().is_closed());
    assert!(package.directory.join("module.shutdown").exists());
    assert_reaped(&package);
    host.revoke_package(package.id()).unwrap();
    assert!(launch(&host, &package).is_err());
    assert_reaped(&package);
}

#[test]
fn shutdown_reaps_a_peer_that_ignores_the_request() {
    let root = tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    let package = install(&host, "", "time.sleep(30)");
    approve(&host, &package);
    let module = launch(&host, &package).unwrap();
    let started = Instant::now();
    host.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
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
    let package = install(&host, "", "");
    fs::write(package.directory.join("hang"), []).unwrap();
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
