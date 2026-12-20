//! Exercise the installed peer directly, with no interpreter, shell or host PATH.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    time::{Duration, Instant},
};

use factory_types::ChildCommand;
use serde_json::{Value, json};

const LIMIT: Duration = Duration::from_secs(5);

fn installed(root: &Path, version: &str) -> Option<ChildCommand> {
    let dir = root.join("modules/external/fixture.lifecycle");
    fs::create_dir_all(&dir).unwrap();
    let binary = dir.join("check");
    fs::copy(env!("CARGO_BIN_EXE_bruk-dev-fixture"), &binary).unwrap();
    let manifest = json!({
        "entrypoint":"check", "protocol":{"major":1,"minor":0},
        "manifest":{"id":"fixture.lifecycle", "version":version}
    });
    fs::write(dir.join("module.json"), manifest.to_string()).unwrap();
    let command = ChildCommand::new(binary)
        .current_dir(&dir)
        .new_session()
        .env_clear()
        .env("PATH", "")
        .timeout(LIMIT)
        .grace(Duration::from_millis(100));
    if include_str!("../../../build-channel").trim() == "release" {
        assert_eq!(command.run().unwrap().status.code(), Some(1));
        assert!(!root.join("modules/lifecycle.log").exists());
        return None;
    }
    Some(command)
}

fn requests(methods: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (id, method) in methods.iter().enumerate() {
        let frame = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":{}});
        serde_json::to_writer(&mut bytes, &frame).unwrap();
        bytes.push(b'\n');
    }
    bytes
}

#[test]
fn incompatible_peer_and_unrecognised_version() {
    let root = tempfile::tempdir().unwrap();
    let Some(command) = installed(root.path(), "4") else {
        return;
    };
    let reply = command
        .stdin_bytes(requests(&["module.hello", "module.shutdown"]))
        .run()
        .unwrap();
    assert!(reply.success(), "{reply:?}");
    let first: Value = serde_json::from_str(reply.stdout_text().lines().next().unwrap()).unwrap();
    assert_eq!(first["result"]["protocol"]["major"], 99);
    let other = root.path().join("other");
    let invalid = installed(&other, "7").unwrap();
    assert_eq!(invalid.run().unwrap().status.code(), Some(1));
    assert!(!other.join("modules/lifecycle.log").exists());
}

#[test]
fn lost_reply_and_restart_outage_record_a_single_action() {
    let root = tempfile::tempdir().unwrap();
    let Some(command) = installed(root.path(), "5") else {
        return;
    };
    let outage = root.path().join("modules/outage");
    fs::write(&outage, b"").unwrap();
    let action = command
        .clone()
        .stdin_bytes(requests(&["settings.invoke_setting_action"]))
        .run()
        .unwrap();
    assert_eq!(action.status.code(), Some(17));
    assert!(action.stdout.is_empty());
    let restart = command.stdin_bytes(requests(&[
        "module.init",
        "settings.settings_schema",
        "module.shutdown",
    ]));
    for _ in 0..3 {
        let failure = restart.run().unwrap();
        assert_eq!(failure.status.code(), Some(17));
        assert!(failure.stdout.is_empty());
    }
    fs::remove_file(outage).unwrap();
    let restored = restart.run().unwrap();
    assert!(restored.success(), "{restored:?}");
    assert!(restored.stdout_text().contains("\"id\":\"v5\""));
    let trace = fs::read_to_string(root.path().join("modules/lifecycle.log")).unwrap();
    assert_eq!(trace.matches("start ").count(), 5);
    assert_eq!(trace.matches("effect ").count(), 1);
}

#[test]
fn hung_peer_and_descendant_require_group_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let Some(command) = installed(root.path(), "6") else {
        return;
    };
    let mut child = command.spawn_piped().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&requests(&["module.hello", "module.shutdown"]))
        .unwrap();
    let mut replies = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    replies.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["manifest"]["version"],
        "6"
    );
    let trace = fs::read_to_string(root.path().join("modules/lifecycle.log")).unwrap();
    let helper: i32 = trace
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        trace,
        format!("start {} 6\nhelper {helper} 6\n", child.pid())
    );
    // SAFETY: inspect the helper's process group without sending it a signal.
    assert_eq!(unsafe { libc::getpgid(helper) }, child.pid() as i32);
    assert_eq!(
        child.wait_timeout(Duration::from_millis(100)).unwrap(),
        None
    );
    child.terminate();
    assert_eq!(
        child.wait_timeout(LIMIT).unwrap().unwrap().signal(),
        Some(libc::SIGKILL)
    );
    drop(child);
    let deadline = Instant::now() + LIMIT;
    // SAFETY: signal zero asks whether the OS has reaped this PID.
    while unsafe { libc::kill(helper, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "helper {helper} survived shutdown"
        );
        #[allow(
            clippy::disallowed_methods,
            reason = "a reparented process has no wait handle"
        )]
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}
