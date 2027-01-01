//! Exercise the real packager and receipt CLI in a private checkout. The staged
//! app is deliberately executable so any accidental launch leaves evidence.
#![cfg(target_os = "macos")]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use factory_bundle::self_host;
use factory_types::{ChildCommand, ChildOutput};
use serde_json::{Value, json};
use tempfile::TempDir;

const TEMPLATE: &str = "Bruk Dev.app";
const BUNDLE: &str = ".nsh/out/Bruk Dev.app";
const RECEIPT: &str = ".nsh/out/self-host.json";
const COPY: &str = "Private app.app";
const IMAGE: &str = "Contents/MacOS/Dev Fixture";
const PEER: &str = "Contents/Helpers/bruk-dev-fixture";
const RESOURCE: &str = "Contents/Resources/data";

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = dir.path().canonicalize().unwrap().join("Dev checkout");
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for path in [
            "scripts",
            "tools",
            "crates/launcher/src",
            "crates/factory-fixture/src",
            ".cargo",
            "assets",
            "man",
            "protocol",
            "examples/native-module/examples",
            "examples/workflow-events",
        ] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        for file in [
            "build-channel",
            "channels.json",
            "nsh.json",
            "scripts/channel.sh",
        ] {
            fs::copy(repo.join(file), root.join(file)).unwrap();
        }
        for file in [
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            ".cargo/frithuz.toml",
            "package.json",
            "pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            "crates/launcher/src/main.rs",
            "crates/factory-fixture/src/main.rs",
            "examples/native-module/examples/relay.rs",
            "examples/workflow-events/document.yaml",
        ] {
            fs::write(root.join(file), "original").unwrap();
        }
        symlink(repo.join("node_modules"), root.join("node_modules")).unwrap();
        let config: Value =
            serde_json::from_slice(&fs::read(root.join("nsh.json")).unwrap()).unwrap();
        let app = root.join(TEMPLATE);
        fs::create_dir_all(app.join("Contents/Resources/nsh")).unwrap();
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(app.join("Contents/Helpers")).unwrap();
        fs::write(app.join(PEER), "original").unwrap();
        fs::set_permissions(app.join(PEER), fs::Permissions::from_mode(0o755)).unwrap();
        let plist = app.join("Contents/Info.plist");
        let info = json!({
            "CFBundleName":config["name"], "CFBundleDisplayName":config["name"],
            "CFBundleIdentifier":config["id"], "CFBundleExecutable":"Dev Fixture",
            "CFBundleIconFile":"AppIcon", "CFBundleShortVersionString":config["version"],
            "CFBundleVersion":config["build"].to_string(),
        });
        fs::write(&plist, info.to_string()).unwrap();
        assert!(
            ChildCommand::new("/usr/bin/plutil")
                .args(["-convert", "binary1"])
                .arg(plist)
                .timeout(Duration::from_secs(5))
                .run()
                .unwrap()
                .success()
        );
        fs::write(
            app.join("Contents/Resources/nsh/app.json"),
            config.to_string(),
        )
        .unwrap();
        fs::write(app.join("Contents/Resources/AppIcon.icns"), "icon").unwrap();
        fs::write(app.join(RESOURCE), "original").unwrap();
        program(&app.join(IMAGE), "# BRUK-CHANNEL:dev!\ntouch started");
        program(
            &root.join("scripts/build-dev-bundle.sh"),
            r#"
echo "$BRUK_DEV_SIGN_IDENTITY" >> builds
cp -R 'Bruk Dev.app' "$1/"
"#,
        );
        program(
            &root.join("tools/codesign"),
            r#"
case $1 in
    --verify)
        if [[ -f stall-verifier ]]; then
            trap '' TERM
            sleep 30 &
            echo "$$ $!" > verifier.tmp
            mv verifier.tmp verifier.pids
            wait
        fi
        test ! -f bad-signature ;;
    --display)
        if [ -f bad-identifier ]; then echo 'Identifier=foreign' >&2
        elif [[ $3 == */Helpers/bruk-dev-fixture && -f bad-helper-id ]]; then echo 'Identifier=foreign' >&2
        elif [[ $3 == */Helpers/bruk-dev-fixture ]]; then echo 'Identifier=dev.frithuz.bruk.dev.fixture' >&2
        else echo 'Identifier=dev.frithuz.bruk.dev' >&2; fi
        if [ -f alter-copy ] && [[ "$3" == *"Private app.app" ]]; then
            echo changed > "$3/Contents/Resources/data"
        fi ;;
    *) exit 1 ;;
esac
"#,
        );
        Self { _dir: dir, root }
    }

    fn command(&self, exe: &str) -> ChildCommand {
        ChildCommand::new(exe)
            .current_dir(&self.root)
            .env(
                "PATH",
                format!("{}/tools:/usr/bin:/bin", self.root.display()),
            )
            .env("BRUK_DEV_SIGN_IDENTITY", "Local Developer")
            .timeout(Duration::from_secs(20))
    }

    fn run(&self, args: &[&str]) -> ChildOutput {
        let result = self
            .command(env!("CARGO_BIN_EXE_factory-bundle"))
            .args(args.iter().copied())
            .run()
            .unwrap();
        assert!(
            !self.root.join("started").exists(),
            "launched during {args:?}"
        );
        result
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.success(), "{args:?}: {output:?}");
        output.stdout_text().trim_end().to_owned()
    }

    fn fails(&self, args: &[&str], message: &str) {
        let output = self.run(args);
        assert!(
            !output.success() && output.stderr_text().contains(message),
            "{args:?}: expected {message}, got {output:?}"
        );
    }
}

fn program(file: &Path, body: &str) {
    fs::write(file, format!("#!/bin/bash\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn receipt_binds_checkout_inputs_and_entire_bundle_before_execution() {
    let f = Fixture::new();
    let root = &f.root;
    let receipt = root.join(RECEIPT);
    let app = root.join(BUNDLE);
    fs::create_dir_all(app.parent().unwrap()).unwrap();
    fs::rename(root.join(TEMPLATE), &app).unwrap();
    let snapshot = ["snapshot", COPY];
    f.fails(&snapshot, "missing build receipt");
    let inputs = f.ok(&["inputs"]);
    f.fails(&["receipt", "different"], "sources changed");
    assert!(!receipt.exists());
    f.ok(&["receipt", &inputs]);
    let saved: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(saved["checkout"], root.to_str().unwrap());
    assert_eq!(saved["sources"], inputs);
    for key in ["checkout", "sources", "bundle"] {
        let mut changed = saved.clone();
        changed[key] = json!("foreign");
        fs::write(&receipt, changed.to_string()).unwrap();
        f.fails(&snapshot, "stale or foreign");
    }
    fs::write(&receipt, saved.to_string()).unwrap();
    for path in [
        root.join(".cargo/frithuz.toml"),
        root.join("crates/launcher/src/main.rs"),
        root.join("crates/factory-fixture/src/main.rs"),
        root.join("examples/native-module/examples/relay.rs"),
        root.join("examples/workflow-events/document.yaml"),
        app.join(RESOURCE),
        app.join(PEER),
    ] {
        fs::write(&path, "changed").unwrap();
        f.fails(&snapshot, "stale or foreign");
        fs::write(&path, "original").unwrap();
    }
    let image = app.join(IMAGE);
    let original = fs::read(&image).unwrap();
    program(&image, "# BRUK-CHANNEL:dev!\ntouch started\nexit 1");
    f.fails(&snapshot, "stale or foreign");
    assert!(!root.join(COPY).exists());
    fs::write(&image, &original).unwrap();
    let hash = f.ok(&snapshot);
    assert_eq!(
        root.join(COPY).metadata().unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(saved["bundle"], hash);
    fs::write(&image, "replacement").unwrap();
    let checked = f.ok(&["check-copy", COPY, &hash]);
    assert_eq!(fs::read(checked).unwrap(), original);
}

#[test]
fn refusing_a_recursive_snapshot_preserves_the_signed_bundle_and_receipt() {
    let f = Fixture::new();
    f.ok(&["package-dev"]);
    let receipt = fs::read(f.root.join(RECEIPT)).unwrap();
    let expected: Value = serde_json::from_slice(&receipt).unwrap();
    symlink(f.root.join(BUNDLE).join("Contents"), f.root.join("alias")).unwrap();
    let mut destinations = vec![
        format!("{BUNDLE}/Private.app"),
        "alias/Resources/Private.app".into(),
    ];
    let case_alias = BUNDLE.to_lowercase();
    if f.root.join(&case_alias).exists() {
        destinations.push(format!("{case_alias}/contents/Private.app"));
    }
    for path in destinations {
        f.fails(&["snapshot", &path], "destination is inside the Dev bundle");
        assert!(!f.root.join(path).exists());
        assert_eq!(fs::read(f.root.join(RECEIPT)).unwrap(), receipt);
    }
    assert_eq!(f.ok(&["snapshot", COPY]), expected["bundle"]);
}

#[test]
fn changed_private_copies_never_reach_exec_even_with_a_valid_dev_signature() {
    let f = Fixture::new();
    let hash = f.ok(&["snapshot", COPY]);
    let private = f.root.join(COPY);
    for path in [IMAGE, PEER, RESOURCE] {
        program(
            &private.join(path),
            "# BRUK-CHANNEL:dev!\ntouch started\nexit 42",
        );
        let output = f
            .command("/bin/bash")
            .args([
                "-c",
                r#"image="$("$1" check-copy "$2" "$3")" && exec "$image""#,
                "launch",
                env!("CARGO_BIN_EXE_factory-bundle"),
                COPY,
                &hash,
            ])
            .run()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr_text().contains("changed while preparing"));
        assert!(!f.root.join("started").exists());
        fs::copy(f.root.join(BUNDLE).join(path), private.join(path)).unwrap();
    }
}

#[test]
fn signatures_and_links_are_checked_on_each_copy() {
    let f = Fixture::new();
    let hash = f.ok(&["snapshot", COPY]);
    let check = ["check-copy", COPY, &hash];
    for (file, message) in [
        ("bad-signature", "invalid code signature"),
        ("bad-identifier", "unexpected signing identifier"),
        ("bad-helper-id", "unexpected signing identifier"),
    ] {
        fs::write(f.root.join(file), "").unwrap();
        f.fails(&["snapshot", "next.app"], message);
        f.fails(&check, message);
        fs::remove_file(f.root.join(file)).unwrap();
    }
    fs::write(f.root.join("alter-copy"), "").unwrap();
    fs::remove_dir_all(f.root.join(COPY)).unwrap();
    f.fails(&["snapshot", COPY], "changed while preparing");
    for path in [
        f.root.join(RECEIPT),
        f.root.join(BUNDLE).join(RESOURCE),
        f.root.join(".nsh/out/.self-host-build.lock"),
        f.root.join("scripts/build-dev-bundle.sh"),
    ] {
        let original = path.with_extension("saved");
        fs::rename(&path, &original).unwrap();
        symlink(&original, &path).unwrap();
        let result = f.run(&["snapshot", "next.app"]);
        assert!(!result.success(), "accepted linked {}", path.display());
        fs::remove_file(&path).unwrap();
        fs::rename(&original, &path).unwrap();
    }
    assert!(!f.root.join("next.app").exists());
}

#[test]
fn concurrent_first_use_builds_once_and_explicit_rebuilds_are_ad_hoc() {
    let f = Fixture::new();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| f.ok(&["snapshot", COPY]));
        let second = f.ok(&["snapshot", "Other.app"]);
        assert_eq!(first.join().unwrap(), second);
    });
    let builds = f.root.join("builds");
    assert_eq!(fs::read_to_string(&builds).unwrap(), "-\n");
    f.ok(&["snapshot", "Rebuilt.app", "--build"]);
    f.ok(&["package-dev", "--arch=arm64", "--verbose"]);
    assert_eq!(
        fs::read_to_string(builds).unwrap(),
        "-\n-\nLocal Developer\n"
    );
    for args in [&["--out", "elsewhere"][..], &["--name=Bruk"], &["../other"]] {
        assert!(self_host::package(&f.root, args).is_err(), "{args:?}");
    }
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "wait for the detached fixture service to acknowledge shutdown"
)]
fn a_persistent_tool_service_cannot_hold_the_build_lock() {
    let f = Fixture::new();
    let worker = f.root.join("scripts/build-dev-bundle.sh");
    // Simulate actool starting ibtoold outside the packaging process group.
    // The service should keep running, with no descriptor for our lock.
    program(
        &worker,
        r#"
set -m
(
  trap '' HUP
  touch ready
  for ((i=0; i<400; i++)); do
    if [[ -f stop ]]; then touch stopped; exit 0; fi
    sleep 0.025
  done
) </dev/null >/dev/null 2>&1 &
echo $! > service
while [[ ! -f ready ]]; do sleep 0.01; done
cp -R 'Bruk Dev.app' "$1/"
"#,
    );
    f.ok(&["package-dev"]);
    let lock = fs::File::open(f.root.join(".nsh/out/.self-host-build.lock")).unwrap();
    let result = lock.try_lock();
    fs::write(f.root.join("stop"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !f.root.join("stopped").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "terminated an unrelated service"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    result.expect("a persistent compiler service inherited the build lock");
}

#[test]
fn build_failure_or_cancellation_releases_the_lock_without_authorizing_launch() {
    let f = Fixture::new();
    for (action, message) in [
        ("kill -KILL $$", "Dev build failed"),
        ("kill -TERM $PPID; sleep 30", "cancelled"),
    ] {
        program(&f.root.join("scripts/build-dev-bundle.sh"), action);
        f.fails(&["package-dev"], message);
        assert!(!f.root.join(RECEIPT).exists());
        fs::File::open(f.root.join(".nsh/out/.self-host-build.lock"))
            .unwrap()
            .try_lock()
            .unwrap();
    }
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "wait for the OS to reap the verifier helper"
)]
fn launch_callback_cancels_a_stalled_signature_check() {
    // Only set PATH in a fresh test process. The first inspection succeeds,
    // then codesign stalls when the public launch API rechecks the copy.
    let test = "launch_callback_cancels_a_stalled_signature_check";
    if std::env::var_os("BRUK_TEST_SIGNER").is_none() {
        let f = Fixture::new();
        f.ok(&["package-dev"]);
        let output = f
            .command(std::env::current_exe().unwrap().to_str().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("BRUK_TEST_SIGNER", &f.root)
            .timeout(Duration::from_secs(10))
            .run()
            .unwrap();
        assert!(output.success(), "{output:?}");
        assert!(!f.root.join("started").exists());
        let pids = fs::read_to_string(f.root.join("verifier.pids")).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        for pid in pids.split_whitespace() {
            let pid = pid.parse().unwrap();
            // SAFETY: signal zero checks process existence without signalling it.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "left verifier running"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
        return;
    }
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        root,
        PathBuf::from(std::env::var_os("BRUK_TEST_SIGNER").unwrap())
    );
    assert!(root.join("tools/codesign").is_file() && root.join(RECEIPT).is_file());
    let snapshot = self_host::snapshot(&root, &root.join(COPY), false).unwrap();
    fs::write("stall-verifier", "").unwrap();
    let result = snapshot.launch_cancellable(
        self_host::Mode::Run {
            modules: false,
            trace_links: false,
        },
        Duration::from_secs(60),
        &|| Path::new("verifier.pids").exists(),
    );
    assert_eq!(result.err(), Some(self_host::LaunchError::Cancelled));
}

#[test]
fn cancellation_interrupts_a_private_image_scan() {
    use std::{io::Read, time::Instant};
    let f = Fixture::new();
    let hash = f.ok(&["snapshot", COPY]);
    let image = f.root.join(COPY).join(IMAGE);
    // A valid marker precedes a long sparse tail. Cancellation must interrupt
    // the scan itself, before it reaches signing checks or receipt hashing.
    fs::OpenOptions::new()
        .write(true)
        .open(&image)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let mut child = f
        .command(env!("CARGO_BIN_EXE_factory-bundle"))
        .args(["check-copy", COPY, &hash])
        .spawn_piped()
        .unwrap();
    let pid = child.pid();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let files = f
            .command("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid.to_string(), "-Fn", "--"])
            .arg(&image)
            .timeout(Duration::from_secs(3))
            .run()
            .unwrap();
        if files.success() {
            break;
        }
        assert!(
            Instant::now() < deadline && child.try_wait().unwrap().is_none(),
            "never observed the scan: {files:?}"
        );
    }
    // SAFETY: this unreaped subprocess is still owned by the test.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    let status = child
        .wait_timeout(Duration::from_secs(2))
        .unwrap()
        .expect("scan ignored TERM");
    assert_eq!(status.code(), Some(1));
    let mut error = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("cancelled"), "{error}");
    assert!(!f.root.join("started").exists());
}

#[test]
#[ignore = "requires BRUK_DEV_CHECKOUT with a packaged and receipted Dev app"]
fn launches_a_receipted_dev_bundle() {
    use factory_bundle::self_host::Mode;
    let root = PathBuf::from(std::env::var_os("BRUK_DEV_CHECKOUT").expect("BRUK_DEV_CHECKOUT"));
    assert!(
        root.join(RECEIPT).is_file() && root.join(BUNDLE).is_dir(),
        "package the disposable checkout first"
    );
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let snapshot = self_host::snapshot(&root, &temp.path().join(COPY), false).unwrap();
    let mode = match std::env::var("BRUK_DEV_CASE").unwrap_or_default().as_str() {
        "" => Mode::Run {
            modules: false,
            trace_links: false,
        },
        "modules" => Mode::Run {
            modules: true,
            trace_links: false,
        },
        "trace-links" => Mode::Run {
            modules: false,
            trace_links: true,
        },
        "modules-links" => Mode::Run {
            modules: true,
            trace_links: true,
        },
        "artifacts" => Mode::Artifacts,
        "feature" => Mode::Feature,
        _ => panic!("expected modules, trace-links, modules-links, artifacts or feature"),
    };
    let run = snapshot.launch(mode, Duration::from_secs(90)).unwrap();
    assert!(run.profile.join("bruk.db").is_file());
    let profile = run.profile.clone();
    drop(run);
    assert!(!profile.exists());
}

// Use a real child and the public command, including the first-use build,
// signature checks and handshake. The fixture records the exact dynamic
// values outside its private home so the test can compare the final report.
const DESKTOP: &str = r#"
# BRUK-CHANNEL:dev!
[[ $1 == --self-host && $# -le 3 ]]
profile="$HOME/Library/Application Support/Bruk Dev/Sessions/11111111-2222-4333-8444-555555555555"
modules='"fixture.offline","bruk.keychain"'
if [[ ${3-} == --trace-links ]]; then
    modules='"fixture.offline","bruk.langfuse","bruk.keychain"'
fi
mkdir -p "$profile"
touch "$profile/bruk.db"
event() {
    printf '{"event":"%s","channel":"dev","profile":"%s","db":"%s/bruk.db","pid":%s,"token":"%s","secrets":"memory","modules":[%s]}\n' \
        "$1" "$profile" "$profile" "$$" "$token" "$modules"
}
token=$2
event ready
IFS= read -r ack
if [[ "$ack" == "$token modules" ]]; then
    mkdir "$profile/modules"
    echo "start $$" > "$profile/modules/parity.log"
    echo "helper $$ 6" > "$profile/modules/lifecycle.log"
else
    [[ "$ack" == "$token" ]]
fi
printf '%s\n' "$profile" "$$" "${3-}" "${ack#"$token"}" > "$HOME/../seen"
event complete
"#;

#[test]
fn command_reports_exact_fields_for_each_desktop_mode_and_cleans_its_home() {
    let f = Fixture::new();
    program(&f.root.join(TEMPLATE).join(IMAGE), DESKTOP);
    let attempts: &[(&[&str], &str, &str, Value)] = &[
        (&[], "", "", json!({})),
        (
            &["--feature", "--timeout=7.5"],
            "--feature",
            "",
            json!({"feature":"passed"}),
        ),
        (
            &["--artifacts"],
            "--artifacts",
            "",
            json!({"artifacts":"passed"}),
        ),
        (
            &["--modules"],
            "",
            " modules",
            json!({"module_checks":"passed"}),
        ),
        (
            &["--trace-links"],
            "--trace-links",
            "",
            json!({"trace_links":"passed"}),
        ),
        (
            &["--timeout", "9.5", "--trace-links", "--build", "--modules"],
            "--trace-links",
            " modules",
            json!({"trace_links":"passed","module_checks":"passed"}),
        ),
    ];
    for (args, flag, options, extra) in attempts {
        let output = f
            .command(env!("CARGO_BIN_EXE_factory-bundle"))
            .env("TMPDIR", &f.root)
            .arg("self-host")
            .args(args.iter().copied())
            .run()
            .unwrap();
        assert!(output.success(), "{args:?}: {output:?}");
        let seen = fs::read_to_string(f.root.join("seen")).unwrap();
        fs::remove_file(f.root.join("seen")).unwrap();
        let mut fields = seen.lines();
        let profile = Path::new(fields.next().unwrap());
        assert!(profile.starts_with(&f.root) && !profile.exists());
        let pid = fields.next().unwrap().parse::<u32>().unwrap();
        assert!(pid > 1);
        assert_eq!(fields.next(), Some(*flag));
        assert_eq!(fields.next(), Some(*options));
        let mut expected =
            json!({"profile":profile,"pid":pid,"channel":"dev","result":"succeeded"});
        expected
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(output.stdout_text().lines().count(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
    assert_eq!(fs::read_to_string(f.root.join("builds")).unwrap(), "-\n-\n");
}

#[test]
fn command_rejects_conflicts_and_bad_timeouts_before_building() {
    let f = Fixture::new();
    let refuse = |args: &[&str], expected: &str| {
        let output = f.run(&[&["self-host", "--build"], args].concat());
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            output.stderr_text().contains(expected),
            "{args:?}: {output:?}"
        );
        assert!(!output.stderr_text().contains("PRIVATE"));
    };
    for timeout in [
        "0", "-1", "NaN", "+inf", "-inf", "infinity", "1e888", "1e-100", "1e30", "", "PRIVATE",
    ] {
        refuse(&["--timeout", timeout], "positive number");
        refuse(&[&format!("--timeout={timeout}")], "positive number");
    }
    refuse(&["--timeout"], "requires a value");
    refuse(&["--PRIVATE"], "unsupported");
    let cases = [
        "--feature",
        "--artifacts",
        "--telemetry",
        "--modules",
        "--trace-links",
    ];
    for (i, mode) in cases[..3].iter().enumerate() {
        for other in &cases[i + 1..] {
            refuse(&[other, mode], "requires its own");
        }
    }
    assert!(!f.root.join("builds").exists());
    assert!(!f.root.join(".nsh").exists());
}

#[test]
fn command_never_prints_a_success_report_on_stale_failed_or_timed_out_launch() {
    let f = Fixture::new();
    let refuse = |args: &[&str], reason: &str| {
        let output = f.run(&[&["self-host"], args].concat());
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        let diagnostic = output.stderr_text();
        assert!(diagnostic.contains(reason), "{diagnostic}");
        assert!(!diagnostic.contains("PRIVATE") && !diagnostic.contains("Dev checkout"));
    };
    let launcher = f.root.join(TEMPLATE).join(IMAGE);
    program(&launcher, "# BRUK-CHANNEL:dev!\necho PRIVATE >&2\nexit 11");
    refuse(&[], "ready");
    fs::write(f.root.join("scripts/new-input"), "changed").unwrap();
    refuse(&["--telemetry"], "stale");
    program(&launcher, "# BRUK-CHANNEL:dev!\necho PRIVATE >&2\nsleep 30");
    refuse(&["--build", "--timeout=.1"], "timed out");
    assert_eq!(fs::read_to_string(f.root.join("builds")).unwrap(), "-\n-\n");
}

#[test]
fn failed_self_host_builds_drain_private_output_without_forwarding_it() {
    let f = Fixture::new();
    program(
        &f.root.join("scripts/build-dev-bundle.sh"),
        r#"
echo "PRIVATE_STDOUT $PWD"
echo "PRIVATE_STDERR $PWD" >&2
# Exceed the pipe capacity on both streams, including during first use.
if [[ $BRUK_DEV_SIGN_IDENTITY == - ]]; then
    printf '%262144s' 'PRIVATE_END'
    printf '%262144s' 'PRIVATE_END' >&2
fi
echo attempted >> builds
exit 19
"#,
    );
    for args in [&["self-host"][..], &["self-host", "--build"]] {
        let output = f.run(args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let error = output.stderr_text();
        assert!(error.contains("Dev bundle preparation failed") && error.contains("pnpm package"));
        assert!(!error.contains("PRIVATE") && !error.contains("Dev checkout"));
        assert!(!f.root.join(RECEIPT).exists());
    }
    assert_eq!(
        fs::read_to_string(f.root.join("builds")).unwrap(),
        "attempted\nattempted\n"
    );
    let explicit = f.run(&["package-dev"]);
    assert_eq!(explicit.status.code(), Some(1));
    assert!(explicit.stderr_text().contains("PRIVATE_STDOUT"));
    assert!(explicit.stderr_text().contains("PRIVATE_STDERR"));
}
