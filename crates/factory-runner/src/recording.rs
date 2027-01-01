//! Stamp at emission. A worker can wait behind a checkpoint for an
//! arbitrary time before the coordinator drains its channel.
use crate::{RunStepStatus, RunnerEvent};
use factory_secrets::SecretRedactor;
use factory_workflow_runtime::execution::Lane;
use factory_workflows::{
    machine::{Work, WorkId},
    run_facts::{Moment, RunFact, Timing, WaitingFor},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc,
    time::Instant,
};

#[derive(Debug, Clone)]
pub(crate) struct EventSender {
    tx: mpsc::Sender<(Moment, RunnerEvent)>,
    segment: u64,
    epoch: Instant,
    pub changes: std::sync::Arc<crate::changes::Monitor>,
}

impl EventSender {
    pub fn channel(segment: u64) -> (Self, mpsc::Receiver<(Moment, RunnerEvent)>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                tx,
                segment,
                epoch: Instant::now(),
                changes: Default::default(),
            },
            rx,
        )
    }

    pub fn now(&self) -> Moment {
        Moment {
            unix_ms: factory_types::current_unix_millis(),
            segment: self.segment,
            tick_ms: self.epoch.elapsed().as_millis() as u64,
        }
    }

    pub fn send(&self, event: RunnerEvent) -> Result<(), ()> {
        self.tx.send((self.now(), event)).map_err(|_| ())
    }
}

#[derive(Default)]
pub(crate) struct Recorder {
    pub route: factory_workflows::route::Route,
    pub requests: BTreeMap<String, usize>,
    starts: BTreeMap<usize, Timing>,
    permissions: BTreeMap<usize, BTreeSet<String>>,
}

impl Recorder {
    pub fn dispatch(&mut self, row: usize, work: &Work, lanes: &[Lane], redactor: &SecretRedactor) {
        self.starts.insert(
            row,
            Timing::Start {
                lanes: lanes.iter().map(|l| l.block.child(&l.id)).collect(),
                configured_agent: (work.src == "bruk.agent")
                    .then(|| {
                        work.input
                            .get("agent")?
                            .as_str()
                            .map(|name| redactor.redact(name))
                    })
                    .flatten(),
            },
        );
    }

    pub fn observe(
        &mut self,
        rows: &BTreeMap<usize, WorkId>,
        at: Moment,
        event: &RunnerEvent,
    ) -> Option<RunnerEvent> {
        use RunnerEvent::*;
        match event {
            ApprovalRequested {
                step_index,
                gate_id,
                ..
            }
            | McpServersBlocked {
                step_index,
                gate_id,
                ..
            }
            | SessionOpenTimedOut {
                step_index,
                gate_id,
                ..
            } => {
                self.requests.insert(gate_id.clone(), *step_index);
            }
            StepResumed { step_index, .. }
            | StepFinished { step_index, .. }
            | StepStatusChanged {
                step_index,
                status: RunStepStatus::Stopped,
                ..
            } => self.requests.retain(|_, row| row != step_index),
            PermissionRequested {
                step_index, prompt, ..
            } => {
                self.requests.insert(prompt.id.clone(), *step_index);
            }
            PermissionSettled { prompt_id, .. } => {
                self.requests.remove(prompt_id);
            }
            _ => {}
        }
        let (row, change) = match event {
            StepStarted { step_index, .. } => (*step_index, self.starts.get(step_index)?.clone()),
            StepStatusChanged {
                step_index,
                status: RunStepStatus::Running,
                ..
            } => (*step_index, self.starts.get(step_index)?.clone()),
            ApprovalRequested { step_index, .. } => (
                *step_index,
                Timing::Wait {
                    reason: WaitingFor::Review,
                },
            ),
            QuestionsRequested { step_index, .. } => (
                *step_index,
                Timing::Wait {
                    reason: WaitingFor::Questions,
                },
            ),
            AnswersSaved { step_index, .. } => (
                *step_index,
                Timing::Wait {
                    reason: WaitingFor::Dispatch,
                },
            ),
            PermissionRequested {
                step_index, prompt, ..
            } => {
                let pending = self.permissions.entry(*step_index).or_default();
                if !pending.insert(prompt.id.clone()) || pending.len() > 1 {
                    return None;
                }
                (
                    *step_index,
                    Timing::Wait {
                        reason: WaitingFor::Permission,
                    },
                )
            }
            PermissionSettled {
                step_index,
                prompt_id,
                ..
            } => {
                let pending = self.permissions.get_mut(step_index)?;
                if !pending.remove(prompt_id) || !pending.is_empty() {
                    return None;
                }
                (*step_index, Timing::Work)
            }
            McpServersBlocked { step_index, .. }
            | SessionOpenTimedOut { step_index, .. }
            | StepStatusChanged {
                step_index,
                status: RunStepStatus::Paused,
                ..
            } => (
                *step_index,
                Timing::Wait {
                    reason: WaitingFor::Setup,
                },
            ),
            StepResumed { step_index, .. } => (*step_index, Timing::Work),
            StepFinished {
                step_index,
                status,
                duration_ms,
                ..
            } => (
                *step_index,
                Timing::End {
                    status: *status,
                    duration_ms: Some(*duration_ms),
                },
            ),
            StepStatusChanged {
                step_index,
                status:
                    status @ (RunStepStatus::Stopped
                    | RunStepStatus::Done
                    | RunStepStatus::Failed
                    | RunStepStatus::TimedOut),
                ..
            } => (
                *step_index,
                Timing::End {
                    status: *status,
                    duration_ms: None,
                },
            ),
            _ => return None,
        };
        if matches!(change, Timing::End { .. }) {
            self.starts.remove(&row);
            self.permissions.remove(&row);
        }
        Some(Recorded {
            fact: Box::new(RunFact::TimingV1 {
                at,
                row,
                attempt: rows.get(&row)?.attempt.clone(),
                change,
            }),
        })
    }
}
