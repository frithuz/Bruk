#![cfg(unix)]

//! Exercise the transport with real pipes. The child is a test peer, with
//! no access to the desktop's module registry or its service bindings.

use std::{
    process::{Command, Stdio},
    time::Duration,
};

use factory_module_api::CancelToken;
use factory_module_protocol::{Peer, RpcError, drain_stderr};
use serde_json::json;

#[test]
fn stderr_can_fill_a_pipe_and_the_peer_can_exit_during_a_request() {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"
            IFS= read -r request || exit 1
            /bin/dd if=/dev/zero bs=65536 count=16 >&2 2>/dev/null
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":"ready"}'
            IFS= read -r request || exit 1
            printf '%s' '{"jsonrpc":"2.0","id":2'
        "#,
        ])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let drain = drain_stderr(child.stderr.take().unwrap()).unwrap();
    let peer = Peer::start(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        |_, _, _, _| Err(RpcError::unknown()),
    );
    let call = || {
        peer.call(
            "test",
            json!({}),
            &CancelToken::new(),
            Duration::from_secs(5),
        )
    };
    let ready = call();
    let interrupted = call();
    peer.close();
    // Reap even if an assertion below fails.
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(drain.join().unwrap().unwrap(), 1024 * 1024);
    assert_eq!(ready.unwrap(), json!("ready"));
    assert!(interrupted.is_err());
    assert_ne!(interrupted.unwrap_err(), RpcError::timeout());
}
