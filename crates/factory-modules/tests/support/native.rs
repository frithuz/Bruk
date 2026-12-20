use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use factory_modules::packages::Package;
use factory_test_peer::Peer;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

// A minimal settings-only installation before a later version adds definitions.
// The public example supplies its declaration only.
pub fn notes() -> TempDir {
    let source = tempdir().unwrap();
    let mut file: Value = serde_json::from_str(include_str!(
        "../../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    file["entrypoint"] = json!(Peer::Approval.name());
    fs::write(source.path().join("module.json"), file.to_string()).unwrap();
    Peer::Approval.install(source.path()).unwrap();
    source
}

#[allow(
    clippy::disallowed_methods,
    reason = "the OS exposes neither a channel for peer marker files nor a signal for completed reaping"
)]
pub fn wait_for(event: &str, observed: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !observed() {
        assert!(Instant::now() < deadline, "timed out waiting for {event}");
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn assert_reaped(package: &Package) {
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
