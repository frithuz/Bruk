//! External, read-only help checks. scripts/check-mcp.sh selects a built
//! headless example, desktop executable or sandboxed package and its version.
mod checkout;
mod client;
#[cfg(unix)]
mod guides;
mod installation;
mod manual;
mod validation;
mod workflows;

use client::Sandbox;
use serde_json::{Value, json};
use std::path::Path;

fn repo() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn text(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected string, got {value}"))
}

fn rows(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value}"))
}

fn column<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    rows(value).iter().map(|v| text(&v[key])).collect()
}

#[test]
#[ignore = "requires a built help executable"]
fn protocol() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    assert!(c.info["capabilities"].get("tools").is_some());
    for tool in &c.tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert_eq!(tool["inputSchema"]["type"], "object");
        c.rejects(text(&tool["name"]), json!({"unexpected":"SENTINEL"}));
    }
    c.rejects("unknown", json!({}));
    c.notify("notifications/cancelled", json!({"requestId":99}));
    c.request("ping", json!({}));
    let bad = client::run(
        env.command().args(["mcp", "--http", "SENTINEL"]),
        Vec::new(),
    );
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    assert!(!bad.stderr_text().contains("SENTINEL"));
    c.send(format!("SENTINEL\n{}\n", "SENTINEL".repeat(36_000)).into_bytes());
    c.request("ping", json!({}));
}
