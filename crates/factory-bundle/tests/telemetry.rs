#![cfg(target_os = "macos")]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use factory_bundle::{self_host, telemetry};
use factory_test_support::{Receiver, Response};

fn snapshot() -> (tempfile::TempDir, self_host::Snapshot) {
    let root = PathBuf::from(std::env::var_os("BRUK_DEV_CHECKOUT").expect("BRUK_DEV_CHECKOUT"));
    assert!(root.join(".nsh/out/self-host.json").is_file());
    assert!(root.join(".nsh/out/Bruk Dev.app").is_dir());
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let snapshot = self_host::snapshot(&root, &temp.path().join("Private Dev.app"), false).unwrap();
    (temp, snapshot)
}

#[test]
#[ignore = "requires BRUK_DEV_CHECKOUT with a signed Dev bundle and its receipt"]
fn packaged_routes() {
    let (_temp, snapshot) = snapshot();
    let results = telemetry::exercise(&snapshot, Duration::from_secs(90)).unwrap();
    println!("{results}");
}

#[test]
#[ignore = "requires BRUK_DEV_CHECKOUT with a signed Dev bundle and its receipt"]
fn packaged_viewer() {
    let (_temp, snapshot) = snapshot();
    let report = telemetry::viewer::exercise(&snapshot, Duration::from_secs(95)).unwrap();
    println!("{}", report.summary);
}

#[test]
#[ignore = "requires BRUK_DEV_CHECKOUT with a signed Dev bundle and its receipt"]
fn cancelling_while_the_collector_holds_a_request_does_not_wait_for_its_reply() {
    let (_temp, snapshot) = snapshot();
    let started = Arc::new(OnceLock::new());
    let signal = started.clone();
    let receiver = Receiver::listen(0, 8 * 1024 * 1024, move |_, _| {
        signal.get_or_init(Instant::now);
        let mut response = Response::new(200, "{}");
        response.delay = Duration::from_secs(60);
        Ok(response)
    })
    .unwrap();
    let collector = receiver.address.port();
    let result = snapshot.launch_cancellable(
        self_host::Mode::Telemetry {
            case: "slow",
            collector,
            peer: collector,
        },
        Duration::from_secs(90),
        &|| started.get().is_some(),
    );
    receiver.cancel();
    assert!(!receiver.into_requests().unwrap().is_empty());
    assert_eq!(result.err(), Some(self_host::LaunchError::Cancelled));
    assert!(started.get().unwrap().elapsed() < Duration::from_secs(10));
}
