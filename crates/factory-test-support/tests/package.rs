//! Exercise the real CLI without starting a second Cargo build under the test
//! runner. The fixture describes a target directory and artifact layout Cargo
//! may choose independently of both workspaces' defaults.
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use factory_test_support::package_example;
use factory_types::ChildCommand;
use serde_json::json;
use zip::{CompressionMethod, ZipArchive};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-module")
}

fn executable(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o751)).unwrap();
}

fn command(root: &Path, example: &str) -> ChildCommand {
    let cargo = root.join("fake cargo");
    executable(
        &cargo,
        br#"#!/bin/bash
set -eu
[[ "$PWD" -ef "$EXAMPLE_WORKSPACE" && -f Cargo.lock ]]
[[ "$*" == "build --locked --offline --example $EXAMPLE --message-format=json-render-diagnostics" ]]
cat "$CARGO_TARGET_DIR/events"
"#,
    );
    ChildCommand::new(env!("CARGO_BIN_EXE_module-package"))
        .current_dir(root)
        .env("CARGO", cargo)
        .env("EXAMPLE_WORKSPACE", workspace())
        .env("EXAMPLE", example)
        .env("CARGO_TARGET_DIR", root.join("custom target"))
        .timeout(Duration::from_secs(10))
}

#[test]
fn the_folder_and_zip_match_the_sources_and_cargo_artifact_for_each_example() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    let binary = target.join("artifact with spaces");
    let parent = root.join("new folder");
    for example in ["greeting", "relay", "archive", "themes", "vault"] {
        executable(&binary, format!("#!/bin/sh\necho {example}\n").as_bytes());
        let messages = [
            json!({"reason":"compiler-artifact","target":{"name":"other","kind":["example"]},"executable":"/unused"}),
            json!({"reason":"compiler-artifact","target":{"name":example,"kind":["lib"]},"executable":"/unused"}),
            json!({"reason":"compiler-artifact","target":{"name":example,"kind":["example"]},"executable":binary}),
            json!({"reason":"build-finished","success":true}),
        ];
        let events = messages
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(target.join("events"), events).unwrap();
        let cmd = command(root, example);
        let result = match example {
            "greeting" => cmd.arg(&parent),
            "themes" => cmd.arg(&parent).args(["--example", example]),
            _ => cmd.args(["--example", example]).arg(&parent),
        }
        .run()
        .unwrap();
        assert!(result.success(), "{example}: {}", result.stderr_text());
        let folder = parent.join(format!("acme.{example}"));
        let zip = parent.join(format!("acme.{example}.zip"));
        assert_eq!(
            result.stdout_text(),
            format!("{}\n{}\n", folder.display(), zip.display())
        );
        let mut archive = ZipArchive::new(File::open(&zip).unwrap()).unwrap();
        let mut files = vec!["module.json".to_owned(), format!("bin/{example}")];
        if example == "greeting" {
            files.push("resources/greeting.txt".to_owned());
        }
        assert_eq!(archive.len(), files.len());
        for relative in files {
            let source = if relative.starts_with("bin/") {
                binary.clone()
            } else {
                workspace().join(example).join(&relative)
            };
            let original = fs::read(&source).unwrap();
            let mode = source.metadata().unwrap().permissions().mode() & 0o777;
            let copy = folder.join(&relative);
            assert_eq!(fs::read(&copy).unwrap(), original, "{copy:?}");
            assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, mode);
            let mut member = archive.by_name(&relative).unwrap();
            assert_eq!(member.compression(), CompressionMethod::Deflated);
            assert_eq!(member.unix_mode().unwrap() & 0o777, mode);
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, original, "{relative}");
        }
    }
}

#[test]
fn neither_output_can_replace_an_existing_path_or_dangling_link() {
    for target in ["acme.greeting", "acme.greeting.zip"] {
        for kind in ["file", "directory", "dangling"] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join(target);
            match kind {
                "file" => fs::write(&path, "keep").unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => symlink("missing", &path).unwrap(),
            }
            let error = package_example("greeting", tmp.path()).err().unwrap();
            assert_eq!(
                error.to_string(),
                format!("Refusing to overwrite {}", path.display())
            );
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
            match kind {
                "file" => assert_eq!(fs::read_to_string(path).unwrap(), "keep"),
                "directory" => assert_eq!(fs::read_dir(path).unwrap().count(), 0),
                _ => assert_eq!(path.read_link().unwrap(), Path::new("missing")),
            }
        }
    }
}

#[test]
fn unknown_examples_and_bad_artifact_messages_leave_no_partial_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    for (name, events, diagnostic) in [
        ("../bad", "", "unknown standalone example"),
        (
            "relay",
            "{}",
            "Cargo did not report the relay example executable",
        ),
        ("vault", "invalid", "invalid Cargo message"),
    ] {
        fs::write(target.join("events"), events).unwrap();
        let result = command(root, name)
            .args(["--example", name, "out"])
            .run()
            .unwrap();
        assert!(!result.success());
        assert!(
            result.stderr_text().contains(diagnostic),
            "{name}: {}",
            result.stderr_text()
        );
        assert!(!root.join("out").exists());
    }
}

fn prepare(root: &Path, script: &str) -> ChildCommand {
    let cargo = root.join("fixture cargo");
    executable(
        &cargo,
        format!(
            r#"#!/bin/bash
set -eu
[[ "$PWD" -ef "$EXAMPLE_WORKSPACE" && -f Cargo.lock ]]
[[ "$*" == "build --frozen --bins --examples --message-format=json-render-diagnostics" ]]
{script}
"#
        )
        .as_bytes(),
    );
    ChildCommand::new(env!("CARGO_BIN_EXE_prepare-native-modules"))
        .current_dir(root)
        .env("CARGO", cargo)
        .env("EXAMPLE_WORKSPACE", workspace())
        .env("CARGO_TARGET_DIR", root.join("custom target"))
        .env("BRUK_TEST_MODULES", root.join("prepared"))
        .timeout(Duration::from_secs(10))
}

#[test]
fn only_a_complete_successful_build_can_publish_the_shared_modules() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    let mut artifacts = String::new();
    for name in ["notes", "probe", "greeting", "relay", "vault", "archive"] {
        let path = target.join(format!("{name} binary"));
        executable(&path, name.as_bytes());
        let kind = if name == "notes" { "bin" } else { "example" };
        let event = json!({"reason":"compiler-artifact","target":{"name":name,"kind":[kind]},"executable":path});
        artifacts.push_str(&format!("{event}\n"));
    }
    let command = prepare(root, r#"cat "$CARGO_TARGET_DIR/events"; exit "$STATUS""#);
    let done = r#"{"reason":"build-finished","success":true}"#;
    let complete = format!("{artifacts}{done}");
    let missing = complete
        .lines()
        .filter(|line| !line.contains("\"name\":\"archive\""))
        .collect::<Vec<_>>()
        .join("\n");
    for (events, status, diagnostic) in [
        (&complete, "1", "could not build"),
        (&artifacts, "0", "incomplete Cargo build"),
        (&missing, "0", "Cargo did not report the archive"),
    ] {
        fs::write(target.join("events"), events).unwrap();
        let result = command.clone().env("STATUS", status).run().unwrap();
        assert!(!result.success());
        assert!(
            result.stderr_text().contains(diagnostic),
            "{}",
            result.stderr_text()
        );
        assert!(!root.join("prepared").exists());
    }
    fs::write(target.join("events"), complete).unwrap();
    let result = command.env("STATUS", "0").run().unwrap();
    assert!(result.success(), "{}", result.stderr_text());
    for name in ["notes", "probe"] {
        assert_eq!(
            fs::read_to_string(root.join("prepared").join(name)).unwrap(),
            name
        );
    }
    for name in ["greeting", "relay", "vault", "archive"] {
        let path = root.join(format!("prepared/acme.{name}/bin/{name}"));
        assert_eq!(fs::read_to_string(path).unwrap(), name);
        assert!(root.join(format!("prepared/acme.{name}.zip")).is_file());
    }
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "only the OS knows when it has reaped orphaned children"
)]
fn interrupted_and_failed_builds_stop_the_whole_group_before_returning() {
    use std::time::Instant;

    for (ending, interrupt) in [("wait", true), ("exit 42", false)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let pid_file = root.join("build.pids");
        // Even on early exit, a helper may have inherited both output pipes.
        let script = format!(
            r#"trap '' TERM
/bin/sleep 30 &
echo "$$ $!" > "$PID_FILE"
{ending}"#
        );
        let mut child = prepare(root, &script)
            .env("PID_FILE", &pid_file)
            .spawn_piped()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        if interrupt {
            while !fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n')) {
                assert!(Instant::now() < deadline, "build never started");
                assert!(
                    child
                        .wait_timeout(Duration::from_millis(20))
                        .unwrap()
                        .is_none()
                );
            }
            child.terminate();
        }
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(1));
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        let reason = if interrupt {
            "cancelled"
        } else {
            "could not build"
        };
        assert!(stderr.contains(reason), "{ending}: {stderr}");
        assert!(!root.join("prepared").exists());
        let pids = fs::read_to_string(&pid_file).unwrap();
        assert_eq!(pids.split_whitespace().count(), 2);
        for text in pids.split_whitespace() {
            let pid = text.parse().unwrap();
            // SAFETY: signal zero tests only for the existence of our fixture process.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < deadline, "{ending} left PID {pid} running");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
    }
}

#[test]
fn interrupt_during_copy_removes_the_folder_and_unpublished_archive() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    // The sparse file leaves time to interrupt after a real chunk is copied.
    let artifact = target.join("relay");
    executable(&artifact, &[]);
    File::options()
        .write(true)
        .open(&artifact)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    let event = json!({"reason":"compiler-artifact","target":{"name":"relay","kind":["example"]},"executable":artifact});
    fs::write(target.join("events"), event.to_string()).unwrap();
    let output = root.join("out");
    let mut child = command(root, "relay")
        .args(["--example", "relay"])
        .arg(&output)
        .spawn_piped()
        .unwrap();
    let copy = output.join("acme.relay/bin/relay");
    while !fs::metadata(&copy).is_ok_and(|meta| meta.len() > 0) {
        assert!(
            child
                .wait_timeout(Duration::from_millis(5))
                .unwrap()
                .is_none(),
            "module-package exited before interrupt"
        );
    }
    child.terminate();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains("cancelled"), "{stderr}");
    assert_eq!(fs::read_dir(output).unwrap().count(), 0);
}
