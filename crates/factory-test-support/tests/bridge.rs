use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use factory_module_protocol::{MAX_FRAME, Offer};
use factory_test_support::{Direction, SdkBridge};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);

fn peer(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("SDK example");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn connect(bridge: &SdkBridge) -> TcpStream {
    assert!(bridge.address.ip().is_loopback());
    let stream = TcpStream::connect_timeout(&bridge.address, WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    stream
}

fn receive(stream: &mut impl BufRead) -> Value {
    let mut line = String::new();
    stream.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn independent_peers_preserve_frames_on_three_connections() {
    let home = tempfile::tempdir().unwrap();
    let script = peer(
        home.path(),
        r#"
[ "$PWD" = "$HOME" ] && [ -z "${BRUK_HOME:-}" ]
echo "{\"pid\":$$}"
exec /bin/cat
"#,
    );
    let bridge = SdkBridge::start(&script, home.path(), 3, WAIT).unwrap();
    let mut clients = Vec::new();
    let mut pids = Vec::new();
    for _ in 0..3 {
        let mut client = BufReader::new(connect(&bridge));
        let pid = receive(&mut client)["pid"].as_u64().unwrap();
        assert_ne!(pid, u64::from(std::process::id()));
        assert!(!pids.contains(&pid));
        pids.push(pid);
        clients.push(client);
    }
    let original =
        b"{ \"id\":1, \"method\":\"module.init\" }\r\n{\"id\":2,\"result\":{\"bytes\":\"AQI=\"}}\n";
    for mut client in clients {
        client.get_mut().write_all(original).unwrap();
        client.get_mut().shutdown(Shutdown::Write).unwrap();
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        assert_eq!(received, original);
    }
    let frames = bridge.finish().unwrap();
    assert_eq!(frames.len(), 15);
    for id in 0..3 {
        let incoming: Vec<_> = frames
            .iter()
            .filter(|f| f.connection == id && f.direction == Direction::ToSdk)
            .flat_map(|f| f.bytes.iter().copied())
            .collect();
        assert_eq!(incoming, original);
    }
}

#[test]
fn malformed_or_oversized_frames_stop_the_peer() {
    for message in [b"bad json\n".to_vec(), vec![b'x'; MAX_FRAME + 1]] {
        let home = tempfile::tempdir().unwrap();
        let script = peer(home.path(), "exec /bin/cat");
        let bridge = SdkBridge::start(&script, home.path(), 1, WAIT).unwrap();
        let mut stream = connect(&bridge);
        stream.write_all(&message).unwrap();
        let err = bridge.finish().err().unwrap();
        assert!(
            err.to_string().contains("forwarding a frame to the SDK"),
            "{err:#}"
        );
    }
}

#[test]
fn missing_connections_and_startup_failure_are_reported() {
    let home = tempfile::tempdir().unwrap();
    let script = peer(home.path(), "exit 19");
    let bridge = SdkBridge::start(&script, home.path(), 1, WAIT).unwrap();
    assert!(
        bridge
            .finish()
            .err()
            .unwrap()
            .to_string()
            .contains("0 connections")
    );
    let bridge = SdkBridge::start(&script, home.path(), 1, WAIT).unwrap();
    let _client = connect(&bridge);
    let err = bridge.finish().err().unwrap();
    assert!(err.to_string().contains("19"), "{err:#}");
}

#[allow(
    clippy::disallowed_methods,
    reason = "wait for the OS to reap orphaned helpers"
)]
fn assert_gone(pid: i32) {
    let deadline = Instant::now() + WAIT;
    // SAFETY: signal 0 only checks the existence of a fixture process.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "process {pid} still running");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn second_peer_failure_survives_cancelling_the_first() {
    let home = tempfile::tempdir().unwrap();
    let script = peer(
        home.path(),
        r#"
read -r command
if [ "$command" = '{"fail":true}' ]; then exit 19; fi
echo "{\"pid\":$$}"
exec /bin/sleep 30
"#,
    );
    for (message, reason) in [
        (
            "{\"fail\":true}\n",
            "SDK connection 1 failed with exit status: 19",
        ),
        (
            "invalid\n",
            "SDK connection 1 failed forwarding a frame to the SDK",
        ),
    ] {
        let bridge = SdkBridge::start(&script, home.path(), 2, WAIT).unwrap();
        let mut first = BufReader::new(connect(&bridge));
        first.get_mut().write_all(b"{}\n").unwrap();
        let pid = receive(&mut first)["pid"].as_i64().unwrap();
        let mut second = connect(&bridge);
        second.write_all(message.as_bytes()).unwrap();
        let error = bridge.finish().err().unwrap();
        assert_gone(pid.try_into().unwrap());
        assert!(error.to_string().contains(reason), "{error:#}");
    }
}

#[test]
fn cancellation_deadline_drop_and_normal_exit_all_reap_the_group() {
    let home = tempfile::tempdir().unwrap();
    for mode in ["cancel", "timeout", "drop", "exit"] {
        let ending = if mode == "exit" { "exit 0" } else { "wait" };
        let script = peer(
            home.path(),
            &format!(
                r#"
trap '' TERM
/bin/sleep 30 &
echo "{{\"pids\":[$$,$!]}}"
{ending}
"#
            ),
        );
        let timeout = if mode == "timeout" {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(30)
        };
        let bridge = SdkBridge::start(&script, home.path(), 1, timeout).unwrap();
        let mut stream = BufReader::new(connect(&bridge));
        let pids = receive(&mut stream);
        let start = Instant::now();
        match mode {
            "cancel" => {
                bridge.cancel();
                assert!(
                    bridge
                        .finish()
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("cancelled")
                );
            }
            "timeout" => {
                assert!(
                    bridge
                        .finish()
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("timed out")
                );
            }
            "exit" => assert_eq!(bridge.finish().unwrap().len(), 1),
            _ => drop(bridge),
        }
        assert!(start.elapsed() < WAIT, "{mode}");
        for pid in pids["pids"].as_array().unwrap() {
            assert_gone(pid.as_i64().unwrap().try_into().unwrap());
        }
    }
}

#[test]
#[ignore = "supply the separately built relay executable in BRUK_TEST_RELAY"]
fn standalone_sdk_relay_negotiates_over_the_bridge() {
    let home = tempfile::tempdir().unwrap();
    let path = PathBuf::from(std::env::var_os("BRUK_TEST_RELAY").unwrap());
    let bridge = SdkBridge::start(&path, home.path(), 1, WAIT).unwrap();
    let mut stream = BufReader::new(connect(&bridge));
    let hello = json!({"jsonrpc":"2.0","id":1,"method":"module.hello","params":Offer::default()});
    writeln!(stream.get_mut(), "{hello}").unwrap();
    let response = receive(&mut stream);
    assert_eq!(response["result"]["manifest"]["id"], "acme.relay");
    let shutdown = json!({"jsonrpc":"2.0","id":2,"method":"module.shutdown","params":{}});
    writeln!(stream.get_mut(), "{shutdown}").unwrap();
    assert_eq!(receive(&mut stream)["id"], 2);
    drop(stream);
    let frames = bridge.finish().unwrap();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0].json().unwrap(), hello);
    assert_eq!(frames[1].json().unwrap(), response);
}
