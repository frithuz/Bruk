//! What an installer is doing, for its status.

use std::sync::Mutex;

use factory_module_api::{ProgressReport, ProgressSink};

use crate::fsutil::lock;

#[derive(Debug, Clone, Default)]
pub(super) struct Activity {
    /// The version being installed, and how far it has got.
    pub(super) installing: Option<(String, Option<ProgressReport>)>,
    /// The last version that failed to install. Cleared when an install succeeds.
    pub(super) failure: Option<Failure>,
}

#[derive(Debug, Clone)]
pub(super) struct Failure {
    pub(super) version: String,
    pub(super) message: String,
    pub(super) retryable: bool,
    /// When trying again can work, if that's known (a release too new to install yet).
    pub(super) retry_after_unix: Option<u64>,
}

/// Passes progress on, naming the phase, and remembers the latest report for
/// [`InstallStatus::Installing`](factory_module_api::agent::InstallStatus::Installing).
pub(super) struct Tracked<'a> {
    pub(super) activity: &'a Mutex<Activity>,
    pub(super) inner: &'a dyn ProgressSink,
    pub(super) phase: Option<String>,
}

impl ProgressSink for Tracked<'_> {
    fn report(&self, mut report: ProgressReport) {
        if let Some(phase) = &self.phase {
            report.phase.clone_from(phase);
        }
        if let Some((_, progress)) = &mut lock(self.activity).installing {
            *progress = Some(report.clone());
        }
        self.inner.report(report);
    }
}
