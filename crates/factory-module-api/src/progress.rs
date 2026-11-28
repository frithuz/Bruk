//! Progress reports for long calls such as installs and downloads.

use serde::{Deserialize, Serialize};

/// What [`ProgressReport::completed`] and [`ProgressReport::total`] count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProgressUnit {
    Bytes,
    Steps,
    /// No measurable progress: show the phase with a spinner.
    Indeterminate,
}

/// How far a long call has got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProgressReport {
    /// What is happening, for people (`"Downloading Codex 0.40.0"`).
    pub phase: String,
    pub completed: u64,
    /// `None` when the total isn't known (a download without a size).
    #[serde(default)]
    pub total: Option<u64>,
    pub unit: ProgressUnit,
}

impl ProgressReport {
    pub fn bytes(phase: impl Into<String>, completed: u64, total: Option<u64>) -> Self {
        Self {
            phase: phase.into(),
            completed,
            total,
            unit: ProgressUnit::Bytes,
        }
    }

    pub fn steps(phase: impl Into<String>, completed: u64, total: u64) -> Self {
        Self {
            phase: phase.into(),
            completed,
            total: Some(total),
            unit: ProgressUnit::Steps,
        }
    }

    pub fn indeterminate(phase: impl Into<String>) -> Self {
        Self {
            phase: phase.into(),
            completed: 0,
            total: None,
            unit: ProgressUnit::Indeterminate,
        }
    }

    /// `completed / total` in `0.0..=1.0`, when there is a total.
    pub fn fraction(&self) -> Option<f64> {
        match (self.unit, self.total) {
            (ProgressUnit::Indeterminate, _) | (_, None) => None,
            (_, Some(0)) => Some(1.0),
            (_, Some(total)) => Some((self.completed as f64 / total as f64).clamp(0.0, 1.0)),
        }
    }
}

/// Receives [`ProgressReport`]s. Hosts throttle what they show, so report as often as is
/// convenient. Closures `Fn(ProgressReport)` are sinks too.
pub trait ProgressSink: Send + Sync {
    fn report(&self, report: ProgressReport);
}

impl<F> ProgressSink for F
where
    F: Fn(ProgressReport) + Send + Sync,
{
    fn report(&self, report: ProgressReport) {
        self(report);
    }
}

/// A [`ProgressSink`] that ignores every report.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report(&self, _report: ProgressReport) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_needs_a_total() {
        assert_eq!(
            ProgressReport::bytes("x", 5, Some(10)).fraction(),
            Some(0.5)
        );
        assert_eq!(ProgressReport::bytes("x", 5, None).fraction(), None);
        assert_eq!(ProgressReport::steps("x", 3, 0).fraction(), Some(1.0));
        assert_eq!(ProgressReport::steps("x", 30, 10).fraction(), Some(1.0));
        assert_eq!(ProgressReport::indeterminate("x").fraction(), None);
    }
}
