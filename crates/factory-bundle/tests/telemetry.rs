#![cfg(target_os = "macos")]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

use factory_bundle::{self_host, telemetry};

#[test]
#[ignore = "requires BRUK_DEV_CHECKOUT with a signed Dev bundle and its receipt"]
fn packaged_routes() {
    let root = PathBuf::from(std::env::var_os("BRUK_DEV_CHECKOUT").expect("BRUK_DEV_CHECKOUT"));
    assert!(root.join(".nsh/out/self-host.json").is_file());
    assert!(root.join(".nsh/out/Bruk Dev.app").is_dir());
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let snapshot = self_host::snapshot(&root, &temp.path().join("Private Dev.app"), false).unwrap();
    let results = telemetry::exercise(&snapshot, Duration::from_secs(90)).unwrap();
    println!("{results}");
}
