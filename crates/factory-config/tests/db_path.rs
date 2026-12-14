//! The utility must work while the desktop owns a database and never open or create one.
#![cfg(unix)]

use factory_config::profile::Launch;
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn lookup(home: &Path, override_: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bruk-db-path"));
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("Library/Application Support"))
        .args(args);
    if let Some(root) = override_ {
        cmd.env("BRUK_HOME", root);
    }
    let output = cmd.output().unwrap();
    if output.status.success() {
        Ok(String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned())
    } else {
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        Err(String::from_utf8(output.stderr).unwrap())
    }
}

#[test]
fn only_one_explicit_target_never_creates_or_migrates_a_folder() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("Test User");
    for args in [
        &[][..],
        &["--release"],
        &["--dev-profile"],
        &["--dev-session", "unknown"],
        &["--dev-profile", "../Bruk"],
        &["--dev-profile", "Absent"],
        &["--dev-profile", "Review", "--release"],
        &["--release", "--dev-session", "abcd"],
    ] {
        assert!(lookup(&home, None, args).is_err(), "{args:?}");
    }
    assert!(!home.exists());
    let local = home.join("Bruk");
    let custom = home.join("Custom Location");
    let locator = home.join("Library/Application Support/Bruk/location");
    fs::create_dir_all(locator.parent().unwrap()).unwrap();
    for root in [&local, &custom] {
        fs::create_dir_all(root).unwrap();
        let path = root.join("bruk.db");
        fs::write(&path, b"unchanged").unwrap();
        assert_eq!(
            lookup(&home, None, &["--release"]).unwrap(),
            path.to_str().unwrap()
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        assert_eq!(fs::read(path).unwrap(), b"unchanged");
        fs::write(&locator, custom.as_os_str().as_encoded_bytes()).unwrap();
    }
    assert_eq!(
        lookup(&home, Some(&local), &["--release"]).unwrap(),
        local.join("bruk.db").to_str().unwrap()
    );
    fs::write(&locator, b"/somewhere\n/somewhere-else").unwrap();
    assert!(lookup(&home, None, &["--release"]).is_err());
}

#[test]
fn looks_up_active_dev_folders_and_ignores_parent_overrides() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let base = home.join("Library/Application Support/Bruk Dev");
    let release = home.join("Bruk");
    fs::create_dir_all(&release).unwrap();
    fs::write(release.join("bruk.db"), b"release").unwrap();
    for name in [Some("UI review"), None] {
        let launch = Launch::isolated_dev(&base, name).unwrap();
        let profile = launch.profile().unwrap();
        let flag = if name.is_some() {
            "--dev-profile"
        } else {
            "--dev-session"
        };
        let args = [flag, profile.name().unwrap()];
        let path = profile.home().database_path();
        assert!(lookup(home, Some(&release), &args).is_err());
        assert!(!path.exists());
        fs::write(path, b"dev").unwrap();
        assert_eq!(
            lookup(home, Some(&release), &args).unwrap(),
            path.to_str().unwrap()
        );
        assert!(lookup(home, Some(profile.home().root()), &["--release"]).is_err());
        fs::hard_link(
            release.join("bruk.db"),
            profile.home().root().join("bruk.db-wal"),
        )
        .unwrap();
        assert!(lookup(home, None, &args).is_err());
    }
}
