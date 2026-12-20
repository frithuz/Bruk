use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use factory_types::{ChildCommand, ChildOutput};

fn invoke(dir: &Path, operation: &str, timeout: &str) -> ChildOutput {
    ChildCommand::new(env!("CARGO_BIN_EXE_factory-bundle"))
        .arg(operation)
        .arg(dir.join("Bruk Test"))
        .arg(timeout)
        .env("BRUK_HOME", dir.join("real home"))
        .env("BRUK_RELEASE_SBOM", dir.join("published"))
        .env("RELEASE_VERSION", "1.2.3")
        .timeout(Duration::from_secs(12))
        .run()
        .unwrap()
}

fn check(dir: &Path, operation: &str, script: &str, timeout: &str) -> ChildOutput {
    let path = dir.join("Bruk Test");
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    invoke(dir, operation, timeout)
}

#[test]
fn requests_the_missing_socket_in_a_disposable_home() {
    let tmp = tempfile::tempdir().unwrap();
    let script = r#"
[ "$#" = 2 ] && [ "$1" = --bruk-mcp-relay ] || exit 3
[ -n "$BRUK_MCP_TOKEN" ] || exit 2
[ "$2" = "$HOME/missing.sock" ] && [ ! -e "$2" ] || exit 4
[ "$BRUK_HOME" = "$HOME/Data" ] && [ "$PWD" = "$HOME" ] || exit 5
printf "%s" "$HOME" > "$0.home"
echo "bruk-mcp-relay: couldn't reach Bruk at $2: No such file or directory (os error 2)" >&2
exit 1
"#;
    let output = check(tmp.path(), "relay", script, "2");
    assert!(output.success(), "{output:?}");
    assert!(
        output
            .stdout_text()
            .contains("answers --bruk-mcp-relay as the relay")
    );
    let home = PathBuf::from(fs::read_to_string(tmp.path().join("Bruk Test.home")).unwrap());
    assert!(home.is_absolute());
    assert_ne!(home.join("Data"), tmp.path().join("real home"));
    assert!(!home.exists());
}

#[test]
fn requires_status_one_and_a_diagnostic_for_the_requested_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let correct = r#"echo "bruk-mcp-relay: couldn't reach Bruk at $2: gone" >&2"#;
    for (script, reason) in [
        ("exit 0".into(), "exited with 0"),
        (format!("{correct}; exit 0"), "exited with 0"),
        (
            r#"echo "unknown option $1" >&2; exit 1"#.into(),
            "unknown option --bruk-mcp-relay",
        ),
        (
            format!("{}; exit 1", correct.replace("$2", "$2.bak")),
            "exited with 1",
        ),
        (
            format!("{}; exit 1", correct.replace("$2", "/wrong.sock")),
            "exited with 1",
        ),
    ] {
        let output = check(tmp.path(), "relay", &script, "2");
        assert_eq!(output.status.code(), Some(1), "{script}: {output:?}");
        let diagnostic = output.stderr_text();
        assert!(
            diagnostic.contains(reason) && diagnostic.contains("it isn't the relay"),
            "{script}: {diagnostic}"
        );
    }
}

#[test]
fn rejects_a_missing_binary_and_an_invalid_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = invoke(tmp.path(), "relay", "2");
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stderr_text().contains("no executable at"));
    let invalid = check(tmp.path(), "relay", "exit 1", "soon");
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        invalid
            .stderr_text()
            .contains("'soon' isn't a number of seconds to wait")
    );
}

#[allow(
    clippy::disallowed_methods,
    reason = "only the OS knows when orphaned helpers have been reaped"
)]
fn assert_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 only checks whether this PID is still present.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "left process {pid} running");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

fn check_group_cleanup(command: &str, cancel: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let unrelated = ChildCommand::new("/bin/sleep")
        .arg("30")
        .timeout(Duration::from_secs(30))
        .grace(Duration::ZERO)
        .spawn_piped()
        .unwrap();
    let operation = if command == "relay" {
        "relay"
    } else {
        "licenses"
    };
    let setup = if command == "sbom" {
        fs::write(
            tmp.path().join("Bruk Test.notices"),
            include_str!("fixtures/notices.txt"),
        )
        .unwrap();
        r#"if [ "$1" = license ]; then exec cat "$0.notices"; fi"#
    } else {
        ""
    };
    // Publish both PIDs together only after the helper starts. Signal the verifier
    // itself then, or let its deadline expire. Neither process cooperates with TERM.
    let script = format!(
        r#"
{setup}
trap '' TERM
sleep 30 &
echo "$$ $!" > "$0.part" && mv "$0.part" "$0.pids"
{}
wait
"#,
        if cancel { "kill -TERM \"$PPID\"" } else { "" }
    );
    let pids = tmp.path().join("Bruk Test.pids");
    // On a busy machine the shortest wait may expire before the fixture starts.
    let waits: &[&str] = match (cancel, command) {
        (true, _) => &["20"],
        (false, "license") => &["1", "2", "8"],
        (false, _) => &["0.5", "2", "8"],
    };
    for wait in waits {
        let started = Instant::now();
        let output = check(tmp.path(), operation, &script, wait);
        assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
        let expected = if cancel {
            "cancelled".to_owned()
        } else {
            format!("still running after {wait}s")
        };
        assert!(
            output.stderr_text().contains(&expected),
            "{command}: {output:?}"
        );
        assert!(started.elapsed().as_secs_f64() < wait.parse::<f64>().unwrap() + 10.0);
        assert!(!tmp.path().join("published").exists());
        if pids.exists() {
            break;
        }
    }
    let pids = fs::read_to_string(pids).unwrap();
    let pids = pids
        .split_whitespace()
        .map(|value| value.parse().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(pids.len(), 2);
    assert_ne!(pids[0], pids[1]);
    for pid in pids {
        assert_gone(pid);
    }
    assert!(
        unrelated
            .wait_timeout(Duration::from_millis(50))
            .unwrap()
            .is_none()
    );
    unrelated.terminate();
    unrelated
        .wait_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
}

#[test]
fn cancellation_stops_the_whole_group() {
    for command in ["relay", "license", "sbom"] {
        check_group_cleanup(command, true);
    }
}

#[test]
fn fractional_timeout_stops_the_whole_group() {
    for command in ["relay", "license", "sbom"] {
        check_group_cleanup(command, false);
    }
}
