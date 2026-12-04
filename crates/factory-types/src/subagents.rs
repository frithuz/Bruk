//! What Bruk shows of the subagents a step's or chat's agent starts (BRUK-113): each child's run,
//! nested where its start call was, with what it did and how it ended, and each wait for them.
//!
//! The record is Bruk's own (what it started, what each child's session did and reported), not
//! what the parent's agent shows of its calls: Antigravity shows a summary its model wrote in place
//! of a call's result.

use serde::{Deserialize, Serialize};

use crate::util::format_cost_micros;

/// How a subagent's run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    /// Started past the limit of subagents at once: it waits for one of them to finish.
    #[default]
    Queued,
    Running,
    /// It finished its task; its report is its final reply.
    Finished,
    /// It couldn't start, its turn failed, or its agent refused to carry on.
    Failed,
    /// Stop, quitting, or its parent finishing first ended it.
    Stopped,
}

impl SubagentStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    /// It has ended, one way or another.
    pub fn is_over(self) -> bool {
        matches!(self, Self::Finished | Self::Failed | Self::Stopped)
    }
}

/// One subagent run: a child the parent's agent started on a task, with what it did (`entries`,
/// in the transcript's own kind of entry) and, once it ended, its report and what it used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentRun<E> {
    /// The id the parent's agent waits on (`reviewer-1`).
    pub child_id: String,
    /// Its Bruk agent's id (`reviewer`).
    pub subagent_id: String,
    /// Its Bruk agent's name (`Reviewer`).
    pub name: String,
    /// What the parent's agent asked it to do, redacted.
    pub task: String,
    pub status: SubagentStatus,
    /// Its replies, tool calls and notices, in order.
    pub entries: Vec<E>,
    /// What it reported, from Bruk's record of it: its final reply, or why it has none. Empty
    /// until it ends.
    pub report: String,
    /// How long it ran, once it ended; `None` for one that never started.
    pub duration_ms: Option<u64>,
    pub tokens: u64,
    /// In millionths of a dollar.
    pub cost_micros: u64,
    /// `cost_micros` is the agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
    /// It was stopped before its agent reported its tokens: Bruk gave up on it, and agents report
    /// a turn's tokens only when the turn ends, so `tokens` counts none of what it used.
    pub tokens_unreported: bool,
}

impl<E> Default for SubagentRun<E> {
    fn default() -> Self {
        Self {
            child_id: String::new(),
            subagent_id: String::new(),
            name: String::new(),
            task: String::new(),
            status: SubagentStatus::Queued,
            entries: Vec::new(),
            report: String::new(),
            duration_ms: None,
            tokens: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            tokens_unreported: false,
        }
    }
}

/// What a subagent run stopped before its agent reported its tokens says in place of them.
pub const TOKENS_UNREPORTED: &str = "stopped before it reported its tokens";

impl<E> SubagentRun<E> {
    /// A run that has just been started on `task`, running or `queued`.
    pub fn started(
        child_id: impl Into<String>,
        subagent_id: impl Into<String>,
        name: impl Into<String>,
        task: impl Into<String>,
        queued: bool,
    ) -> Self {
        Self {
            child_id: child_id.into(),
            subagent_id: subagent_id.into(),
            name: name.into(),
            task: task.into(),
            status: if queued {
                SubagentStatus::Queued
            } else {
                SubagentStatus::Running
            },
            ..Self::default()
        }
    }

    /// `Reviewer (reviewer-1)`.
    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.child_id)
    }

    /// Records how it ended. A run that ended stays as it ended.
    pub fn finish(&mut self, end: &SubagentEnd) {
        self.status = end.status;
        self.report = end.report.clone();
        self.duration_ms = end.duration_ms;
        self.tokens = end.tokens;
        self.cost_micros = end.cost_micros;
        self.cost_is_estimate = end.cost_is_estimate;
        self.tokens_unreported = end.tokens_unreported;
    }

    /// What it took, once it ended: `1:04 · 2310 tok · $0.03`, leaving out what it doesn't have.
    /// One stopped before its agent reported its tokens says so in their place:
    /// `1:04 · stopped before it reported its tokens`.
    pub fn usage_label(&self) -> String {
        let mut parts = self.measured();
        if self.tokens_unreported {
            parts.push(TOKENS_UNREPORTED.to_owned());
        }
        parts.join(" \u{b7} ")
    }

    /// Its status, and what it took once it ended: `finished \u{b7} 1:04 \u{b7} 2310 tok`. One
    /// stopped before its agent reported its tokens says so in place of its status:
    /// `stopped before it reported its tokens \u{b7} 1:04`.
    pub fn status_line(&self) -> String {
        let status = if self.tokens_unreported {
            TOKENS_UNREPORTED
        } else {
            self.status.label()
        };
        let mut parts = vec![status.to_owned()];
        parts.extend(self.measured());
        parts.join(" \u{b7} ")
    }

    /// How long it ran, and the tokens and cost its agent reported, as far as it has them.
    fn measured(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(ms) = self.duration_ms {
            parts.push(format_duration_ms(ms));
        }
        if self.tokens > 0 {
            parts.push(format!("{} tok", self.tokens));
        }
        if self.cost_micros > 0 {
            parts.push(format_cost_micros(self.cost_micros, self.cost_is_estimate));
        }
        parts
    }

    /// A child the parent's agent waits on, as a wait names it.
    pub fn to_ref(&self) -> SubagentRef {
        SubagentRef {
            child_id: self.child_id.clone(),
            name: self.name.clone(),
            status: self.status,
        }
    }
}

/// How a subagent run ended, from Bruk's record of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubagentEnd {
    pub status: SubagentStatus,
    pub report: String,
    pub duration_ms: Option<u64>,
    pub tokens: u64,
    pub cost_micros: u64,
    pub cost_is_estimate: bool,
    /// See [`SubagentRun::tokens_unreported`].
    pub tokens_unreported: bool,
}

/// A child, as a wait names it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentRef {
    pub child_id: String,
    pub name: String,
    /// How it stood when the wait returned.
    pub status: SubagentStatus,
}

impl SubagentRef {
    /// `Reviewer (reviewer-1)`.
    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.child_id)
    }
}

/// One wait of the parent's agent for its subagents, as it returned: the reports it handed over,
/// and the children still to report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentWait {
    /// The children whose reports it returned, with how each ended.
    pub reported: Vec<SubagentRef>,
    /// Children it was asked about that are still running, or queued.
    pub still_running: Vec<SubagentRef>,
    /// Children it was asked about whose reports an earlier wait returned.
    pub earlier: Vec<SubagentRef>,
    /// Ids it was asked about that no child has.
    pub unknown: Vec<String>,
}

impl SubagentWait {
    /// What it returned, in a line: "Got reports from Reviewer (reviewer-1)".
    pub fn headline(&self) -> String {
        if self.reported.is_empty() {
            if self.still_running.is_empty() {
                "Nothing to wait for".to_owned()
            } else {
                "No reports yet".to_owned()
            }
        } else {
            let names: Vec<String> = self.reported.iter().map(SubagentRef::label).collect();
            format!("Got reports from {}", names.join(", "))
        }
    }

    /// The rest, a line each: the reports it returned and how each ended, the children still
    /// running, and the ones reported earlier or unknown.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for child in &self.reported {
            lines.push(format!(
                "Reported: {} ({})",
                child.label(),
                child.status.label()
            ));
        }
        for child in &self.still_running {
            let how = if child.status == SubagentStatus::Queued {
                "queued"
            } else {
                "running"
            };
            lines.push(format!("Still running: {} ({how})", child.label()));
        }
        if !self.earlier.is_empty() {
            let names: Vec<String> = self.earlier.iter().map(SubagentRef::label).collect();
            lines.push(format!("Reported earlier: {}", names.join(", ")));
        }
        if !self.unknown.is_empty() {
            lines.push(format!(
                "No subagent has the id {}",
                self.unknown.join(", ")
            ));
        }
        lines
    }
}

/// `1:04`, as a step's duration reads.
fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_reads_its_status_and_what_it_took() {
        let mut run: SubagentRun<String> =
            SubagentRun::started("reviewer-1", "reviewer", "Reviewer", "Check it.", true);
        assert_eq!(run.label(), "Reviewer (reviewer-1)");
        assert_eq!(run.status_line(), "queued");
        run.finish(&SubagentEnd {
            status: SubagentStatus::Finished,
            report: "Looks fine.".to_owned(),
            duration_ms: Some(64_500),
            tokens: 2310,
            cost_micros: 30_000,
            cost_is_estimate: true,
            tokens_unreported: false,
        });
        assert_eq!(
            run.status_line(),
            "finished \u{b7} 1:04 \u{b7} 2310 tok \u{b7} ~$0.03"
        );
        assert_eq!(run.usage_label(), "1:04 \u{b7} 2310 tok \u{b7} ~$0.03");
        assert_eq!(run.report, "Looks fine.");
        assert!(run.status.is_over());
    }

    /// Agents report a turn's tokens only when it ends, so a run Bruk gave up on has none: its line
    /// in the transcript and the inspector says so rather than counting nothing without a word
    /// (BRUK-160).
    #[test]
    fn a_run_stopped_before_it_reported_its_tokens_says_so() {
        let mut run: SubagentRun<String> =
            SubagentRun::started("reviewer-1", "reviewer", "Reviewer", "Check it.", false);
        run.finish(&SubagentEnd {
            status: SubagentStatus::Stopped,
            report: "Reviewer was stopped before it finished.".to_owned(),
            duration_ms: Some(12_000),
            tokens_unreported: true,
            ..SubagentEnd::default()
        });
        assert_eq!(
            run.status_line(),
            "stopped before it reported its tokens \u{b7} 0:12"
        );
        assert_eq!(
            run.usage_label(),
            "0:12 \u{b7} stopped before it reported its tokens"
        );
        // Saved with the transcript and read back as it was; one saved before reads as reported.
        let saved = serde_json::to_string(&run).unwrap();
        let loaded: SubagentRun<String> = serde_json::from_str(&saved).unwrap();
        assert!(loaded.tokens_unreported);
        let mut older = serde_json::to_value(&run).unwrap();
        older.as_object_mut().unwrap().remove("tokens_unreported");
        let older: SubagentRun<String> = serde_json::from_value(older).unwrap();
        assert!(!older.tokens_unreported);
        assert_eq!(older.status_line(), "stopped \u{b7} 0:12");
    }

    #[test]
    fn a_wait_says_what_it_returned_and_what_is_still_to_come() {
        let wait = SubagentWait {
            reported: vec![SubagentRef {
                child_id: "reviewer-1".to_owned(),
                name: "Reviewer".to_owned(),
                status: SubagentStatus::Finished,
            }],
            still_running: vec![SubagentRef {
                child_id: "scout-1".to_owned(),
                name: "Scout".to_owned(),
                status: SubagentStatus::Queued,
            }],
            earlier: Vec::new(),
            unknown: vec!["ghost-1".to_owned()],
        };
        assert_eq!(wait.headline(), "Got reports from Reviewer (reviewer-1)");
        assert_eq!(
            wait.lines(),
            [
                "Reported: Reviewer (reviewer-1) (finished)",
                "Still running: Scout (scout-1) (queued)",
                "No subagent has the id ghost-1",
            ]
        );
        assert_eq!(SubagentWait::default().headline(), "Nothing to wait for");
    }

    #[test]
    fn a_run_saved_without_some_fields_still_loads() {
        let run: SubagentRun<String> =
            serde_json::from_str(r#"{"child_id":"reviewer-1","name":"Reviewer"}"#).unwrap();
        assert_eq!(run.status, SubagentStatus::Queued);
        assert!(run.entries.is_empty());
    }
}
