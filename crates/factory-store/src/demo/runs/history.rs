//! The demo sends the same events as a runner. Each run keeps its own
//! journal and small, single-page tool results for this visit.
use super::*;
use factory_runner_api::{RunnerEvent, apply_runner_event_to_view_data};
use factory_workflows::{
    output::{Page, Part, Seal, State as ResultState, Stream},
    run_facts::{Moment, RunFact, Timing},
    transcript::{EntryId, EntryRecord},
};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) struct History {
    pub started_ms: i64,
    pub id: String,
    pub session: EntryId,
    project: u64,
    pub events: Vec<RunnerEvent>,
    pub results: BTreeMap<EntryId, Page>,
    attempt: String,
    first: i64,
}

pub(super) struct Writer<'a> {
    pub view: &'a mut View,
    pub history: &'a mut History,
    pub now: i64,
}

impl History {
    pub fn new(id: String, project: u64, started_ms: i64) -> Self {
        Self {
            id,
            project,
            session: EntryId::new_v4(),
            started_ms,
            events: Vec::new(),
            results: BTreeMap::new(),
            attempt: String::new(),
            first: started_ms,
        }
    }
    pub(super) fn writer<'a>(&'a mut self, view: &'a mut View, now: i64) -> Writer<'a> {
        Writer {
            view,
            history: self,
            now,
        }
    }
}

impl Writer<'_> {
    pub fn event(&mut self, event: RunnerEvent) {
        apply_runner_event_to_view_data(self.view, &event);
        self.history.events.push(event);
    }

    pub fn record(&mut self, fact: RunFact) {
        self.event(RunnerEvent::Recorded {
            fact: Box::new(fact),
        });
    }

    pub fn moment(&self) -> Moment {
        Moment {
            unix_ms: self.now,
            tick_ms: self.now.abs_diff(self.history.started_ms),
            segment: 1,
        }
    }
    pub fn timing(&mut self, change: Timing) {
        if matches!(change, Timing::Start { .. }) {
            self.history.first = self.now;
            self.history.attempt = format!(
                "{}-try-{}",
                self.history.id,
                self.view.facts.tries.len() + 1
            );
        }
        self.record(RunFact::TimingV1 {
            at: self.moment(),
            row: self.view.active_step_index,
            attempt: self.attempt(),
            change,
        })
    }
    pub fn attempt(&self) -> String {
        self.history.attempt.clone()
    }
    pub fn elapsed(&self) -> u64 {
        self.now.abs_diff(self.history.first)
    }

    pub fn entry(
        &mut self,
        mut entry: StepTranscriptEntry,
        output: Option<(Stream, String)>,
        code: Option<i32>,
    ) {
        let row = self.view.active_step_index;
        let seq = self.history.events.len() as u64 + 1;
        let mut record = EntryRecord::new(EntryId::from_u128(
            (u128::from(self.history.project) << 64)
                | (u128::from(self.view.run_number) << 32)
                | u128::from(seq),
        ));
        record.initial.sequence = seq;
        record.initial.segment = 1;
        record.updated = record.initial;
        record.recorded_ms = self.now;
        record.attempt = self.attempt();
        record.exit_code = code;
        if let StepTranscriptEntry::ToolCall { target, .. } = &entry {
            record.started_ms = Some(self.now);
            let live = entry.running();
            if !live {
                record.ended_ms = Some(self.now);
            }
            let mut parts = vec![(Stream::Target, target.clone())];
            if let Some(out) = output {
                parts.push(out);
            }
            let parts = parts
                .into_iter()
                .enumerate()
                .map(|(i, (stream, text))| Part {
                    stream,
                    generation: 0,
                    sequence: i as u64,
                    text,
                })
                .collect::<Vec<_>>();
            let seal = Seal {
                entry: record.id,
                count: parts.len() as u64,
                complete: !live,
            };
            self.history.results.insert(
                record.id,
                Page {
                    parts,
                    next: None,
                    state: if live {
                        ResultState::Incomplete
                    } else {
                        ResultState::Complete
                    },
                },
            );
            if !live {
                self.record(RunFact::OutputV1 { seal });
            }
        }
        *entry.metadata() = Some(Box::new(record));
        self.event(RunnerEvent::TranscriptAppended {
            step_index: row,
            node_path: self.view.steps[row].node_path.clone(),
            entry,
        });
    }
}

use factory_workflows::route::{Frame, Outcome, ResultKind, Route, Taken};

impl Writer<'_> {
    pub fn begin(
        &mut self,
        row: usize,
        agent: StepAgentInfo,
        git: StepGitInfo,
        iteration: Option<u32>,
    ) {
        let step = &self.view.steps[row];
        self.event(RunnerEvent::StepStarted {
            step_index: row,
            node_path: step.node_path.clone(),
            step_id: step.step_id.clone(),
            title: step.title.clone(),
            actor_badge: step.actor_badge.clone(),
            attempt: iteration,
            max_attempts: iteration.map(|_| 5),
            agent_info: Box::new(agent),
            git_info: Box::new(git),
        });
        self.timing(Timing::Start {
            lanes: Vec::new(),
            configured_agent: None,
        });
        self.position(None, iteration);
    }

    pub fn position(&mut self, request: Option<&str>, iteration: Option<u32>) {
        let step = &self.view.steps[self.view.active_step_index];
        let mut route = Route::default();
        if let Some((path, _)) = self
            .view
            .chart
            .as_ref()
            .and_then(|c| c.resolve(&step.node_path))
        {
            route.frames.push(Frame {
                active: vec![path],
                counters: iteration
                    .map(|n| ("attempt".to_owned(), n))
                    .into_iter()
                    .collect(),
                ..Default::default()
            });
        }
        if let Some(request) = request {
            route
                .requests
                .insert(request.to_owned(), step.node_path.clone());
        }
        self.record(RunFact::RouteV1 { route });
    }

    pub fn finish(
        &mut self,
        status: Step,
        code: Option<i64>,
        choice: Option<&str>,
        edge: usize,
        usage: (u64, u64),
    ) {
        let row = self.view.active_step_index;
        let path = self.view.steps[row].node_path.clone();
        let mut route = Route::default();
        if status == Step::Done
            && let Some((_, card)) = self.view.chart.as_ref().and_then(|c| c.resolve(&path))
            && let Some(index) = card
                .edges
                .iter()
                .filter(|e| e.trigger == "onDone")
                .nth(edge)
                .and_then(|edge| edge.index)
        {
            route.taken.push(Taken {
                frame: NodePath::new(),
                invocation: None,
                edge: index,
                attempt: Some(self.attempt()),
                join: None,
            });
        }
        route.outcomes.push(Outcome {
            path: path.clone(),
            attempt: self.attempt(),
            choice: choice.map(str::to_owned),
            exit_code: code,
            result: if status == Step::Done {
                ResultKind::Completed
            } else {
                ResultKind::Failed
            },
        });
        self.record(RunFact::RouteV1 { route });
        self.timing(Timing::End {
            status,
            duration_ms: Some(self.elapsed()),
        });
        self.event(RunnerEvent::StepFinished {
            step_index: row,
            node_path: path,
            status,
            duration_ms: self.elapsed(),
            output_preview: String::new(),
            tokens_used: usage.0,
            cost_micros: usage.1,
            cost_is_estimate: false,
            cost_unreported: false,
        });
    }

    pub fn end(&mut self, status: State, summary: &str) {
        let failure = (status == State::Failed).then_some(self.view.active_step_index);
        self.record(RunFact::SegmentEndV1 {
            at: self.moment(),
            status,
            failure: None,
        });
        let usage = &self.view.usage;
        self.event(RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: failure,
            status,
            total_duration_ms: self.moment().tick_ms,
            total_tokens: usage.tokens,
            total_cost_micros: usage.spent_micros,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: summary.into(),
            error: None,
        });
    }

    pub fn status(&mut self, status: Step) {
        let step_index = self.view.active_step_index;
        self.event(RunnerEvent::StepStatusChanged {
            step_index,
            node_path: self.view.steps[step_index].node_path.clone(),
            planned: None,
            status,
            output_preview: String::new(),
        });
    }

    pub fn notice(&mut self, message: impl Into<String>) {
        self.entry(
            StepTranscriptEntry::Notice {
                record: None,
                message: message.into(),
            },
            None,
            None,
        );
    }
}
