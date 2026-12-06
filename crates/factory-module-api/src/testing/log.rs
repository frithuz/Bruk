//! Log lines kept in memory.

use std::{sync::Mutex, time::Duration};

use super::{Changes, lock};
use crate::services::{LogLevel, LogService};

/// One line a module logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

/// A [`LogService`] that keeps every line, for tests. A test waits for a line logged from another
/// thread with [`MemoryLogService::wait_for`] or [`MemoryLogService::wait_until`].
#[derive(Debug, Default)]
pub struct MemoryLogService {
    records: Mutex<Vec<LogRecord>>,
    changes: Changes,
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
        self.changes.note();
    }

    /// Waits up to `timeout` for a line that contains `text`, logged already or still to come,
    /// and says whether one came.
    pub fn wait_for(&self, text: &str, timeout: Duration) -> bool {
        self.wait_until(|| self.contains(text), timeout)
    }

    /// Waits up to `timeout` for `check` to hold, checking again each time a line is logged, and
    /// says whether it did. `check` can read the lines through the other methods.
    pub fn wait_until(&self, check: impl FnMut() -> bool, timeout: Duration) -> bool {
        self.changes.wait_until(timeout, check)
    }
}

impl LogService for MemoryLogService {
    fn log(&self, level: LogLevel, target: &str, message: &str) {
        lock(&self.records).push(LogRecord {
            level,
            target: target.to_owned(),
            message: message.to_owned(),
        });
        self.changes.note();
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use super::*;

    #[test]
    fn waits_end_when_the_line_is_logged_and_give_up_otherwise() {
        let log = Arc::new(MemoryLogService::new());
        assert!(!log.wait_for("ready", Duration::from_millis(1)));

        let logger = {
            let log = log.clone();
            thread::spawn(move || {
                log.log(LogLevel::Info, "test", "starting");
                log.log(LogLevel::Info, "test", "ready");
            })
        };
        assert!(log.wait_for("ready", Duration::from_secs(30)));
        logger.join().unwrap();
        // Lines logged already count.
        assert!(log.wait_for("starting", Duration::ZERO));
        assert!(log.wait_until(|| log.messages().len() == 2, Duration::ZERO));
    }
}
