//! Durable addresses use runner-generated IDs. A provider's call ID
//! is local to a session and is never a storage or navigation key.
use crate::{RunStepStatus, StepTranscriptEntry, ToolStatusTone};
use serde::{Deserialize, Serialize};

pub type EntryId = uuid::Uuid;
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Order {
    pub segment: u64,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRecord {
    pub id: EntryId,
    pub attempt: String,
    pub parent: Option<EntryId>,
    pub child: Option<String>,
    pub recorded_ms: i64,
    pub initial: Order,
    pub updated: Order,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The step itself returned this operation's error. A tool
    /// failing inside an agent does not establish this relationship.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub step_error: bool,
}

impl EntryRecord {
    pub fn new(id: EntryId) -> Self {
        Self {
            id,
            attempt: String::new(),
            parent: None,
            child: None,
            recorded_ms: 0,
            initial: Order::default(),
            updated: Order::default(),
            started_ms: None,
            ended_ms: None,
            exit_code: None,
            step_error: false,
        }
    }
}

impl StepTranscriptEntry {
    pub fn record(&self) -> Option<&EntryRecord> {
        match self {
            Self::AgentTurn { record, .. }
            | Self::ToolCall { record, .. }
            | Self::UserSteering { record, .. }
            | Self::McpProblem { record, .. }
            | Self::SecretProblem { record, .. }
            | Self::Notice { record, .. }
            | Self::Failure { record, .. }
            | Self::Subagent { record, .. }
            | Self::SubagentWait { record, .. } => record.as_deref(),
        }
    }

    pub fn metadata(&mut self) -> &mut Option<Box<EntryRecord>> {
        match self {
            Self::AgentTurn { record, .. }
            | Self::ToolCall { record, .. }
            | Self::UserSteering { record, .. }
            | Self::McpProblem { record, .. }
            | Self::SecretProblem { record, .. }
            | Self::Notice { record, .. }
            | Self::Failure { record, .. }
            | Self::Subagent { record, .. }
            | Self::SubagentWait { record, .. } => record,
        }
    }

    pub fn id(&self) -> Option<EntryId> {
        self.record().map(|m| m.id)
    }

    pub fn running(&self) -> bool {
        matches!(
            self,
            Self::ToolCall {
                status_tone: ToolStatusTone::Running,
                ..
            }
        )
    }

    pub fn settle(&mut self, status: RunStepStatus) {
        match self {
            Self::ToolCall {
                status_tone,
                status_text,
                ..
            } if *status_tone == ToolStatusTone::Running => {
                *status_tone = ToolStatusTone::Error;
                *status_text = match status {
                    RunStepStatus::Stopped => "Stopped",
                    RunStepStatus::TimedOut => "Timed out",
                    _ => "Didn’t finish",
                }
                .to_owned();
            }
            Self::Subagent { run, .. } => {
                for item in &mut run.entries {
                    item.settle(status);
                }
            }
            _ => {}
        }
    }
}

fn child_by_id(
    entries: &mut [StepTranscriptEntry],
    id: EntryId,
) -> Option<&mut crate::workflow_run::StepSubagentRun> {
    entries.iter_mut().rev().find_map(|item| {
        let StepTranscriptEntry::Subagent { run, record } = item else {
            return None;
        };
        if record.as_ref().is_some_and(|m| m.id == id) {
            Some(run)
        } else {
            child_by_id(&mut run.entries, id)
        }
    })
}

impl crate::RunStepDetail {
    /// A replacement is local to the original row, try and parent occurrence.
    /// Keep the initial position and expanded state across all later updates.
    pub fn replace_entry(&mut self, incoming: &StepTranscriptEntry) -> bool {
        let Some(next) = incoming.record() else {
            return false;
        };
        let list = if let Some(parent) = next.parent {
            let Some(run) = child_by_id(&mut self.transcript, parent) else {
                return false;
            };
            if next.child.as_deref() != Some(&run.child_id) {
                return false;
            }
            &mut run.entries
        } else {
            if next.child.is_some() {
                return false;
            }
            &mut self.transcript
        };
        let Some(target) = list.iter_mut().rev().find(|e| e.id() == Some(next.id)) else {
            return false;
        };
        let Some(original) = target.record() else {
            return false;
        };
        if original.attempt != next.attempt
            || original.parent != next.parent
            || original.child != next.child
        {
            return false;
        }
        if next.updated <= original.updated {
            return true;
        }
        let mut replacement = incoming.clone();
        let mut record = original.clone();
        record.updated = next.updated;
        record.ended_ms = record.ended_ms.or(next.ended_ms);
        record.exit_code = record.exit_code.or(next.exit_code);
        record.step_error |= next.step_error && target.running();
        if let (
            StepTranscriptEntry::ToolCall {
                expanded,
                status_text,
                status_tone,
                ..
            },
            StepTranscriptEntry::ToolCall {
                expanded: open,
                status_text: label,
                status_tone: tone,
                ..
            },
        ) = (&*target, &mut replacement)
        {
            *open = *expanded;
            if *status_tone != ToolStatusTone::Running {
                label.clone_from(status_text);
                *tone = *status_tone;
            }
        }
        *replacement.metadata() = Some(Box::new(record));
        *target = replacement;
        true
    }

    pub fn settle_calls(&mut self, status: RunStepStatus) {
        for item in &mut self.transcript {
            item.settle(status);
        }
    }
}

impl crate::WorkflowRunViewData {
    pub fn settle_entries(&mut self, status: RunStepStatus) {
        for step in &mut self.steps {
            step.settle_calls(status);
        }
    }
}
