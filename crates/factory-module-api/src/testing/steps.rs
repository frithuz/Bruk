//! A step log that keeps what a step type logs, for tests.

use std::sync::Mutex;

use super::lock;
use crate::steps::{StepLogEntry, StepLogLevel, StepLogSink};

/// Keeps every line a step logs, in order, for
/// [`WorkflowStepHandler::execute`](crate::steps::WorkflowStepHandler::execute) tests.
#[derive(Debug, Default)]
pub struct RecordingStepLog {
    entries: Mutex<Vec<StepLogEntry>>,
}

impl RecordingStepLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every line, in order.
    pub fn entries(&self) -> Vec<StepLogEntry> {
        lock(&self.entries).clone()
    }

    /// The lines' messages, in order.
    pub fn messages(&self) -> Vec<String> {
        lock(&self.entries)
            .iter()
            .map(|entry| entry.message.clone())
            .collect()
    }

    /// The messages of the lines at `level`.
    pub fn at(&self, level: StepLogLevel) -> Vec<String> {
        lock(&self.entries)
            .iter()
            .filter(|entry| entry.level == level)
            .map(|entry| entry.message.clone())
            .collect()
    }
}

impl StepLogSink for RecordingStepLog {
    fn log(&self, entry: StepLogEntry) {
        lock(&self.entries).push(entry);
    }
}
