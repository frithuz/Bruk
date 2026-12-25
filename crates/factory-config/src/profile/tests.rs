use super::*;

use std::{
    process::{Command, Stdio},
    sync::Barrier,
    thread,
};
use tempfile::tempdir;

fn environment(root: &Path) -> HomeEnvironment {
    HomeEnvironment {
        env_override: None,
        default_root: root.join("Bruk"),
        locator_path: root.join("Library/Application Support/Bruk/location"),
        cache_dir: root.join("Library/Caches/dev.frithuz.bruk"),
    }
}

#[test]
fn release_keeps_unmarked_databases_in_place_and_respects_an_explicit_setting() {
    let temp = tempdir().unwrap();
    let mut env = environment(temp.path());
    let custom = temp.path().join("My data");
    for root in [&env.default_root, &custom] {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join(HOME_DATABASE_FILE), "old schema").unwrap();
        assert!(Launch::can_adopt(&env, root.to_str().unwrap()));
        let launch = Launch::isolated_release(env.clone()).unwrap();
        assert_eq!(launch.channel(), Channel::Release);
        assert_eq!(launch.profile().unwrap().home().root(), root);
        assert_eq!(
            fs::read(root.join(HOME_DATABASE_FILE)).unwrap(),
            b"old schema"
        );
        assert_eq!(fs::read(root.join(MARKER_FILE)).unwrap(), b"release\n");
        env.remember_root(&custom).unwrap();
    }
    env.env_override = Some(env.default_root.clone());
    let override_ = Launch::isolated_release(env.clone()).unwrap();
    assert_eq!(override_.profile().unwrap().home().root(), env.default_root);
    assert_eq!(env.remembered_root(), Some(custom));
    assert_eq!(
        override_.after_reset().profile().unwrap().home().root(),
        env.default_root
    );
    env.env_override = None;
    assert!(
        Launch::isolated_release(env)
            .unwrap()
            .after_reset()
            .profile()
            .is_none()
    );
}

#[test]
fn setup_checks_ownership_before_layout_or_locator_changes() {
    let temp = tempdir().unwrap();
    let mut env = environment(temp.path());
    let base = temp.path().join("Library/Application Support/Bruk Dev");
    let named = Launch::isolated_dev(&base, Some("UI review")).unwrap();
    let root = named.profile().unwrap().home().root().to_owned();
    fs::write(root.join(HOME_DATABASE_FILE), "unavailable to Release").unwrap();
    assert!(!Launch::can_adopt(&env, root.to_str().unwrap()));
    drop(named);
    env.remember_root(&temp.path().join("Previous")).unwrap();
    let before = fs::read(&env.locator_path).unwrap();
    for target in [root.clone(), root.join("nested"), base.join("Profiles/new")] {
        assert!(Launch::set_up(&env, target.to_str().unwrap(), true).is_err());
        env.env_override = Some(target);
        assert!(Launch::isolated_release(env.clone()).is_err());
    }
    assert!(!root.join("projects").exists());
    assert!(!root.join("nested").exists());
    assert_eq!(fs::read(&env.locator_path).unwrap(), before);

    // Even moved outside the reserved tree, the marker protects the profile.
    let moved = temp.path().join("Moved");
    fs::rename(&root, &moved).unwrap();
    assert!(env.set_up(moved.to_str().unwrap()).is_err());
    assert_eq!(fs::read(&env.locator_path).unwrap(), before);

    let release = temp.path().join("Current");
    env.env_override = Some(release.clone());
    let _owner = Launch::isolated_release(env.clone()).unwrap();
    let error = env
        .set_up(release.to_str().unwrap())
        .unwrap_err()
        .to_string();
    assert!(error.contains("Another Bruk window") && error.contains("Current"));
    assert!(!release.join("projects").exists());
    assert_eq!(fs::read(&env.locator_path).unwrap(), before);
}

#[test]
fn named_profiles_persist_and_fresh_sessions_never_reopen_them() {
    let temp = tempdir().unwrap();
    let base = temp.path().join("Bruk Dev");
    let launch = Launch::isolated_dev(&base, Some("Review 42")).unwrap();
    let named = launch.profile().unwrap();
    assert_eq!(named.channel(), Channel::Dev);
    assert!(!named.is_fresh());
    assert_eq!(named.home().root(), base.join("Profiles/Review 42"));
    assert!(launch.release_environment().is_none());
    fs::write(named.home().database_path(), b"saved").unwrap();

    let first = Launch::isolated_dev(&base, None).unwrap();
    let second = Launch::isolated_dev(&base, None).unwrap();
    let fresh = first.profile().unwrap();
    let id = fresh.name().unwrap().to_owned();
    assert_ne!(fresh.home(), second.profile().unwrap().home());
    assert!(fresh.is_fresh() && !fresh.home().is_initialized());
    assert!(fresh.home().root().starts_with(base.join(SESSIONS)));
    #[cfg(unix)]
    assert_eq!(
        fresh.home().root().metadata().unwrap().mode() & 0o777,
        0o700
    );
    assert!(Profile::existing_session(&base, &id).is_err());
    drop(first);
    let reopened = Profile::existing_session(&base, &id).unwrap();
    assert_eq!(reopened.name(), Some(id.as_str()));
    assert!(Profile::existing_session(&base, "../Profiles/Review 42").is_err());
    assert!(Launch::isolated_dev(&base, Some("Review 42")).is_err());
    drop(launch);
    let launch = Launch::isolated_dev(&base, Some("Review 42")).unwrap();
    assert_eq!(
        fs::read(launch.profile().unwrap().home().database_path()).unwrap(),
        b"saved"
    );
}

#[test]
fn rejects_invalid_names_nested_and_unmarked_folders() {
    let temp = tempdir().unwrap();
    let base = temp.path().join("Bruk Dev");
    for name in [
        "",
        "  ",
        " spaced",
        "name ",
        "Name.",
        "..",
        ".",
        "a/b",
        "/absolute",
        "A:B",
        "a\\b",
        "--release",
        "a\nb",
    ] {
        assert!(Launch::isolated_dev(&base, Some(name)).is_err(), "{name:?}");
    }
    assert!(!base.exists());
    let unmarked = base.join("Profiles/Legacy");
    fs::create_dir_all(&unmarked).unwrap();
    fs::write(unmarked.join(HOME_DATABASE_FILE), b"release").unwrap();
    assert!(Launch::isolated_dev(&base, Some("Legacy")).is_err());
    assert!(!unmarked.join(MARKER_FILE).exists());
    assert!(!unmarked.join(LOCK_FILE).exists());
    assert!(Launch::isolated_dev(&unmarked.join("Nested"), None).is_err());
    assert!(!unmarked.join("Nested").exists());
    assert!(Launch::system(Channel::Release, Some("Explicit")).is_err());
}

#[cfg(unix)]
#[test]
fn links_cannot_alias_a_home_lock_database_sidecar_or_managed_folder() {
    use std::os::unix::fs::symlink;
    let temp = tempdir().unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let mut env = environment(temp.path());
    env.env_override = Some(outside.clone());
    let _owner = Launch::isolated_release(env.clone()).unwrap();
    let alias = temp.path().join("alias");
    symlink(&outside, &alias).unwrap();
    env.env_override = Some(alias);
    assert!(
        Launch::isolated_release(env)
            .unwrap_err()
            .to_string()
            .contains("Another Bruk window")
    );

    let base = temp.path().join("Dev");
    let named = base.join("Profiles/Example");
    let open = || Launch::isolated_dev(&base, Some("Example"));
    drop(open().unwrap());
    fs::write(outside.join(HOME_DATABASE_FILE), b"old schema").unwrap();
    for name in [
        "bruk.db",
        "bruk.db-journal",
        "bruk.db-wal",
        "bruk.db-shm",
        LOCK_FILE,
        MARKER_FILE,
    ] {
        let path = named.join(name);
        let original = fs::read(&path).ok();
        if original.is_some() {
            fs::remove_file(&path).unwrap();
        }
        symlink(outside.join(HOME_DATABASE_FILE), &path).unwrap();
        assert!(open().is_err(), "{name}");
        fs::remove_file(&path).unwrap();
        fs::hard_link(outside.join(HOME_DATABASE_FILE), &path).unwrap();
        assert!(open().is_err(), "{name}");
        fs::remove_file(&path).unwrap();
        if let Some(data) = original {
            fs::write(path, data).unwrap();
        }
    }
    for dir in ["projects", "runs", "chats", "modules", ".pasted", ".nsh"] {
        symlink(&outside, named.join(dir)).unwrap();
        assert!(open().is_err(), "{dir}");
        fs::remove_file(named.join(dir)).unwrap();
    }
    for link in [named, base.join(PROFILES), base.clone()] {
        fs::remove_dir_all(&link).unwrap();
        symlink(&outside, &link).unwrap();
        assert!(open().is_err());
        fs::remove_file(link).unwrap();
    }
    assert_eq!(
        fs::read(outside.join(HOME_DATABASE_FILE)).unwrap(),
        b"old schema"
    );
}

/// An open handle shows what a lookup finds as the file is deleted, without racing it.
#[cfg(unix)]
#[test]
fn a_file_deleted_as_it_is_looked_up_is_gone_not_linked() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("bruk.db-shm");
    let file = File::create(&path).unwrap();
    assert!(!is_deleted(&file.metadata().unwrap()));
    fs::hard_link(&path, temp.path().join("other")).unwrap();
    assert!(!is_deleted(&file.metadata().unwrap()));
    fs::remove_file(temp.path().join("other")).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(is_deleted(&file.metadata().unwrap()));
}

#[test]
fn exactly_one_simultaneous_start_wins_and_the_lease_survives_reset() {
    let temp = tempdir().unwrap();
    let base = temp.path().join("Dev");
    let start = Barrier::new(4);
    let owners = thread::scope(|scope| {
        let attempts: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    Launch::isolated_dev(&base, Some("competing"))
                })
            })
            .collect();
        attempts
            .into_iter()
            .filter_map(|a| a.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(owners.len(), 1);
    let owner = owners.into_iter().next().unwrap();
    let home = owner.profile().unwrap().home();
    fs::write(home.database_path(), b"data").unwrap();
    home.delete_database().unwrap();
    let reset = owner.after_reset();
    reset.profile().unwrap().validate().unwrap();
    assert!(Launch::isolated_dev(&base, Some("competing")).is_err());
    drop(reset);
    Launch::isolated_dev(&base, Some("competing")).unwrap();
}

#[test]
fn subprocess_owner() {
    let Some(base) = std::env::var_os("BRUK_TEST_OWNER_BASE") else {
        return;
    };
    let launch = Launch::isolated_dev(Path::new(&base), Some("crash")).unwrap();
    println!("OWNER READY");
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    drop(launch);
}

#[test]
fn clean_exit_and_forced_termination_both_release_the_lock() {
    use std::io::{BufRead, BufReader};
    let temp = tempdir().unwrap();
    for force in [false, true] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "profile::tests::subprocess_owner", "--nocapture"])
            .env("BRUK_TEST_OWNER_BASE", temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("OWNER READY") {
            line.clear();
            assert_ne!(output.read_line(&mut line).unwrap(), 0);
        }
        assert!(Launch::isolated_dev(temp.path(), Some("crash")).is_err());
        if force {
            child.kill().unwrap();
        } else {
            drop(child.stdin.take());
        }
        assert_ne!(child.wait().unwrap().success(), force);
        Launch::isolated_dev(temp.path(), Some("crash")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn an_outliving_worker_does_not_inherit_the_desktop_lease() {
    let temp = tempdir().unwrap();
    let launch = Launch::isolated_dev(temp.path(), Some("worker")).unwrap();
    let mut worker = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    drop(launch);
    let reopened = Launch::isolated_dev(temp.path(), Some("worker"));
    assert!(worker.try_wait().unwrap().is_none());
    drop(worker.stdin.take());
    worker.wait().unwrap();
    reopened.unwrap();
}

#[cfg(unix)]
#[test]
fn release_retains_a_stable_marker_and_rejects_linked_locators() {
    use std::os::unix::fs::symlink;
    let temp = tempdir().unwrap();
    let mut env = environment(temp.path());
    let target = temp.path().join("untouched");
    fs::create_dir_all(env.locator_path.parent().unwrap()).unwrap();
    fs::write(&target, b"keep").unwrap();
    symlink(&target, &env.locator_path).unwrap();
    assert!(Launch::isolated_release(env.clone()).is_err());
    assert!(env.remember_root(&temp.path().join("another")).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"keep");

    // A deliberate override does not consult the other folder's locator.
    env.env_override = Some(temp.path().join("explicit"));
    let launch = Launch::isolated_release(env).unwrap();
    let profile = launch.profile().unwrap();
    fs::remove_file(profile.home().root().join(MARKER_FILE)).unwrap();
    assert!(profile.validate().is_err());
}
