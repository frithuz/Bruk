//! Log lines kept in memory.

use std::sync::Mutex;

use super::lock;
use crate::services::{LogLevel, LogService};

/// One line a module logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

/// A [`LogService`] that keeps every line, for tests.
#[derive(Debug, Default)]
pub struct MemoryLogService {
    records: Mutex<Vec<LogRecord>>,
}

impl MemoryLogService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> Vec<LogRecord> {
        lock(&self.records).clone()
    }

    pub fn messages(&self) -> Vec<String> {
        lock(&self.records)
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }

    /// Whether any line contains `text`.
    pub fn contains(&self, text: &str) -> bool {
        lock(&self.records)
            .iter()
            .any(|record| record.message.contains(text))
    }

    pub fn clear(&self) {
        lock(&self.records).clear();
    }
}

impl LogService for MemoryLogService {
    fn log(&self, level: LogLevel, target: &str, message: &str) {
        lock(&self.records).push(LogRecord {
            level,
            target: target.to_owned(),
            message: message.to_owned(),
        });
    }
}
