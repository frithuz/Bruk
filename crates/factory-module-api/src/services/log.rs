//! Logging through the host.

use serde::{Deserialize, Serialize};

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
