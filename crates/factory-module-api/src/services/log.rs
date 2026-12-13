//! Logging through the host.

use serde::{Deserialize, Serialize};

/// Accept identifiers from the agent, never a command line, URL or full text field.
pub fn diagnostic_id(value: &str) -> &str {
    if !value.is_empty()
        && value.len() <= 192
        && !value.contains("//")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.:+/".contains(&c))
    {
        value
    } else {
        "<redacted>"
    }
}

#[test]
fn diagnostics_only_accept_short_identifiers() {
    assert_eq!(diagnostic_id("acme/swift-1:beta"), "acme/swift-1:beta");
    for value in [
        "https://user:token@example.org",
        "env=secret",
        "run --token",
        "a\nb",
        &"a".repeat(193),
    ] {
        assert_eq!(diagnostic_id(value), "<redacted>");
    }
}

/// How important a log line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

/// Writes log lines. The host removes known secret values from each line and records it in
/// macOS Unified Logging under `bruk::module::<module id>`. Every module may log.
pub trait LogService: Send + Sync {
    /// `target` names the part of the module (`"install"`, `"session"`); it can be empty.
    fn log(&self, level: LogLevel, target: &str, message: &str);

    /// Times a single agent process launch through the protocol handshake. Keep the guard
    /// until initialization finishes. Hosts without timing support return an inert guard.
    #[must_use]
    fn agent_startup(&self) -> Box<dyn Send> {
        Box::new(())
    }

    fn error(&self, target: &str, message: &str) {
        self.log(LogLevel::Error, target, message);
    }

    fn warn(&self, target: &str, message: &str) {
        self.log(LogLevel::Warn, target, message);
    }

    fn info(&self, target: &str, message: &str) {
        self.log(LogLevel::Info, target, message);
    }

    fn debug(&self, target: &str, message: &str) {
        self.log(LogLevel::Debug, target, message);
    }
}
