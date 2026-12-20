use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use factory_types::{ChildCommand, ChildOutput};

fn check(dir: &Path, operation: &str, script: &str, timeout: &str) -> ChildOutput {
    let path = dir.join("Bruk Test");
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    ChildCommand::new(env!("CARGO_BIN_EXE_factory-bundle"))
        .arg(operation)
        .arg(path)
        .arg(timeout)
        .timeout(Duration::from_secs(10))
        .run()
        .unwrap()
}

#[test]
fn requires_status_one_and_a_diagnostic_for_the_requested_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let correct = r#"echo "bruk-mcp-relay: couldn't reach Bruk at $2: gone" >&2"#;
    for (script, succeeds) in [
        (format!("{correct}; exit 1"), true),
        (format!("{correct}; exit 0"), false),
        ("echo 'wrong option' >&2; exit 1".into(), false),
        (
            format!("{}; exit 1", correct.replace("$2", "$2.bak")),
            false,
        ),
        (
            format!("{}; exit 1", correct.replace("$2", "/wrong.sock")),
            false,
        ),
    ] {
        let output = check(tmp.path(), "relay", &script, "2");
        assert_eq!(output.success(), succeeds, "{}", output.stderr_text());
    }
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
}

fn check_group_cleanup(operation: &str, cancel: bool) {
    let tmp = tempfile::tempdir().unwrap();
    // The fixture announces both PIDs only after the helper has started.
    // Cancel the verifier itself then, or let its fractional deadline expire.
    let script = format!(
        r#"
trap '' TERM
sleep 30 &
echo "$$ $!" > "$0.pids"
{}
wait
"#,
        if cancel { "kill -TERM \"$PPID\"" } else { "" }
    );
    let output = check(
        tmp.path(),
        operation,
        &script,
        if cancel { "20" } else { "0.5" },
    );
    assert!(!output.success());
    let expected = if cancel {
        "cancelled"
    } else {
        "still running after 0.5s"
    };
    assert!(
        output.stderr_text().contains(expected),
        "{}",
        output.stderr_text()
    );
    let pids = fs::read_to_string(tmp.path().join("Bruk Test.pids")).unwrap();
    let pids = pids
        .split_whitespace()
        .map(|value| value.parse().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(pids.len(), 2);
    for pid in pids {
        assert_gone(pid);
    }
}

#[test]
fn cancellation_stops_the_whole_group() {
    check_group_cleanup("relay", true);
    check_group_cleanup("licenses", true);
}

#[test]
fn fractional_timeout_stops_the_whole_group() {
    check_group_cleanup("relay", false);
    check_group_cleanup("licenses", false);
}
