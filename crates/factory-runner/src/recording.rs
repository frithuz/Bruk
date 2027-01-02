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
    sequence: u64,
    parents: BTreeMap<(String, String), EntryId>,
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
use factory_workflows::{
    StepTranscriptEntry,
    transcript::{EntryId, EntryRecord, Order},
};

impl Recorder {
    fn order(&mut self, at: Moment) -> Order {
        self.sequence += 1;
        Order {
            segment: at.segment,
            sequence: self.sequence,
        }
    }

    pub fn failure(&mut self, work: &WorkId, at: Moment) -> Box<EntryRecord> {
        let mut record = EntryRecord::new(EntryId::new_v4());
        record.initial = self.order(at);
        record.updated = record.initial;
        record.recorded_ms = at.unix_ms;
        record.attempt = work.attempt.clone();
        Box::new(record)
    }

    pub fn identify(
        &mut self,
        rows: &BTreeMap<usize, WorkId>,
        at: Moment,
        event: &mut RunnerEvent,
    ) {
        let (row, child, entry, replace) = match event {
            RunnerEvent::TranscriptAppended {
                step_index, entry, ..
            } => (*step_index, None, entry, false),
            RunnerEvent::SubagentTranscriptAppended {
                step_index,
                child_id,
                entry,
                ..
            } => (*step_index, Some(child_id.clone()), entry, false),
            RunnerEvent::TranscriptReplaced {
                step_index, entry, ..
            } => (
                *step_index,
                entry.record().and_then(|m| m.child.clone()),
                entry,
                true,
            ),
            _ => return,
        };
        let Some(owner) = rows.get(&row) else { return };
        let parent = child.as_ref().and_then(|id| {
            self.parents
                .get(&(owner.attempt.clone(), id.clone()))
                .copied()
        });
        let order = self.order(at);
        let started = matches!(entry, StepTranscriptEntry::Subagent { run, .. }
            if run.status == factory_types::SubagentStatus::Running);
        let record = entry
            .metadata()
            .get_or_insert_with(|| Box::new(EntryRecord::new(EntryId::new_v4())));
        record.attempt.clone_from(&owner.attempt);
        record.child = child;
        record.parent = parent;
        record.updated = order;
        let id = record.id;
        if !replace {
            record.recorded_ms = at.unix_ms;
            record.initial = order;
            if started {
                record.started_ms = Some(at.unix_ms);
            }
        }
        if let StepTranscriptEntry::Subagent { run, .. } = entry {
            self.parents
                .insert((owner.attempt.clone(), run.child_id.clone()), id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_workflows::{NodePath, RunStepDetail};
    #[test]
    fn child_updates_do_not_cross_another_occurrence_or_reused_row() {
        let path = NodePath::new().child("lead");
        let work = |attempt: &str| WorkId {
            attempt: attempt.into(),
            path: path.clone(),
            run_id: "run".into(),
            runtime_id: "operation".into(),
        };
        let mut recorder = Recorder::default();
        let mut step = RunStepDetail::default();
        let mut ids = BTreeSet::new();
        let mut parents = BTreeSet::new();
        for (segment, attempt) in [(1, "one"), (2, "one"), (3, "retry")] {
            let at = Moment {
                unix_ms: 12,
                segment,
                tick_ms: 0,
            };
            let rows = BTreeMap::from([(0, work(attempt))]);
            let mut event = RunnerEvent::TranscriptAppended {
                step_index: 0,
                node_path: path.clone(),
                entry: StepTranscriptEntry::Subagent {
                    record: None,
                    run: factory_types::SubagentRun::started(
                        "child", "reviewer", "Reviewer", "Check", false,
                    ),
                },
            };
            recorder.identify(&rows, at, &mut event);
            let RunnerEvent::TranscriptAppended { entry, .. } = event else {
                unreachable!()
            };
            let parent = entry.id().unwrap();
            assert!(parents.insert(parent));
            step.transcript.push(entry);
            let mut event = RunnerEvent::SubagentTranscriptAppended {
                step_index: 0,
                node_path: path.clone(),
                child_id: "child".into(),
                entry: StepTranscriptEntry::Notice {
                    record: None,
                    message: "message".into(),
                },
            };
            recorder.identify(&rows, at, &mut event);
            let RunnerEvent::SubagentTranscriptAppended { entry, .. } = event else {
                unreachable!()
            };
            let record = entry.record().unwrap();
            assert_eq!(record.attempt, attempt);
            assert_eq!(record.recorded_ms, 12);
            assert_eq!(record.parent, Some(parent));
            assert!(ids.insert(record.id));
            step.subagent_mut("child")
                .unwrap()
                .entries
                .push(entry.clone());
            let mut event = RunnerEvent::TranscriptReplaced {
                step_index: 0,
                node_path: path.clone(),
                entry,
            };
            recorder.identify(&rows, at, &mut event);
            let RunnerEvent::TranscriptReplaced { mut entry, .. } = event else {
                unreachable!()
            };
            let StepTranscriptEntry::Notice { message, .. } = &mut entry else {
                unreachable!()
            };
            *message = attempt.into();
            assert!(step.replace_entry(&entry));
        }
        let messages = step
            .subagents()
            .map(|run| match &run.entries[0] {
                StepTranscriptEntry::Notice { message, .. } => message.as_str(),
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        assert_eq!(messages, ["one", "one", "retry"]);
    }
}
