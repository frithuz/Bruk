//! The provider's callback is the flow-control boundary. Save the result
//! before handing a bounded preview to the step. Stop, steering, permission
//! and child shutdown use separate signals and never wait on a queue slot.

use super::{AgentEvent, Signal, StepEnv, is_subagent_tool_call, tools};
use crate::steps::output::{self, Source};
use factory_module_api::agent::ToolCallStatus;
use factory_workflows::{
    output::{Stream, Writer},
    transcript::EntryId,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

/// Parent and children can use identical IDs, as can the next turn.
type Key = (Option<String>, String);
pub(super) struct Results {
    source: Option<Arc<Source>>,
    calls: Mutex<HashMap<Key, Option<Recording>>>,
}

#[derive(Clone)]
pub(super) struct Recording {
    pub entry: EntryId,
    capture: Arc<Mutex<Capture>>,
}

struct Capture {
    writer: Option<Writer>,
    last: Option<Instant>,
    unsupported: bool,
    preview: usize,
    edits: super::edits::Edits,
}

impl Recording {
    pub fn finish(self, env: &StepEnv<'_>, complete: bool) {
        let mut c = self
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(writer) = c.writer.take() {
            output::finish(env, writer, complete && !c.unsupported);
        }
    }
}

impl Results {
    pub fn new(env: &StepEnv<'_>, step: usize) -> Self {
        Self {
            source: Source::new(env, step).map(Arc::new),
            calls: Mutex::default(),
        }
    }

    pub fn observe(
        &self,
        child: Option<&str>,
        event: &mut AgentEvent,
        tx: &mpsc::Sender<Signal>,
    ) -> bool {
        let (id, hidden, started) = match event {
            AgentEvent::ToolCallStarted(c) => {
                (&c.id, child.is_none() && is_subagent_tool_call(c), true)
            }
            AgentEvent::ToolCallUpdated(u) => (&u.id, false, false),
            _ => return true,
        };
        let key = (child.map(str::to_owned), id.clone());
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if started && calls.contains_key(&key) {
            return false;
        }
        let recording = calls
            .entry(key)
            .or_insert_with(|| {
                if hidden {
                    return None;
                }
                let source = self.source.as_ref();
                let entry = EntryId::new_v4();
                let recording = Recording {
                    entry,
                    capture: Arc::new(Mutex::new(Capture {
                        writer: source.map(|src| src.writer(entry)),
                        edits: Default::default(),
                        last: None,
                        unsupported: false,
                        preview: 0,
                    })),
                };
                let _ = tx.send(Signal::Recording {
                    child: child.map(str::to_owned),
                    id: id.clone(),
                    recording: recording.clone(),
                });
                Some(recording)
            })
            .clone();
        drop(calls);
        let mut capture = recording.as_ref().map(|r| {
            r.capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let mut edited = false;
        if let Some(Capture { edits, writer, .. }) = capture.as_deref_mut() {
            let id = id.clone();
            if let Some(preview) = edits.observe(event, writer.as_mut()) {
                edited = true;
                let _ = tx.send(Signal::Edits {
                    child: child.map(str::to_owned),
                    id,
                    preview,
                });
            }
        }
        let (title, text, append, status, unsupported) = match event {
            AgentEvent::ToolCallStarted(call) => {
                if !hidden {
                    call.raw_input = None;
                    call.locations.clear();
                }
                (Some(&mut call.title), None, false, Some(call.status), false)
            }
            AgentEvent::ToolCallUpdated(update) => {
                // Raw payloads are for the provider and policy layer. There
                // is no fallback which stringifies arbitrary JSON.
                let omitted = update.unsupported_output
                    || (update.raw_output.is_some()
                        && update.output_text.is_none()
                        && !edited
                        && update.exit_code.is_none());
                update.raw_output = None;
                update.locations.clear();
                (
                    update.title.as_mut(),
                    update.output_text.as_mut(),
                    update.append_output,
                    update.status,
                    omitted,
                )
            }
            _ => unreachable!(),
        };
        let mut budget = tools::PREVIEW_BYTES;
        if let Some(Capture {
            writer: Some(writer),
            last,
            unsupported: missing,
            preview,
            ..
        }) = capture.as_deref_mut()
        {
            if let Some(label) = title.as_deref() {
                writer.replace(Stream::Target, label);
            }
            if let Some(body) = text.as_deref() {
                if append {
                    writer.push(Stream::Result, body);
                    budget -= *preview;
                } else {
                    writer.replace(Stream::Result, body);
                    *preview = 0;
                }
                *preview += body.len().min(budget);
                *missing = unsupported;
            } else {
                *missing |= unsupported;
            }
            if last.is_none_or(|at| at.elapsed() >= tools::WINDOW)
                || matches!(
                    status,
                    Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                )
            {
                writer.flush();
                *last = Some(Instant::now());
            }
        }
        if let Some(label) = title {
            *label = tools::bounded(std::mem::take(label), 1024);
        }
        if let Some(body) = text {
            *body = if budget < 3 {
                String::new()
            } else {
                tools::bounded(std::mem::take(body), budget)
            };
        }
        edited
            || !matches!(event,AgentEvent::ToolCallUpdated(u) if append && budget==0 && u.title.is_none()&&u.exit_code.is_none()&&u.status.is_none()&&u.diffs.is_empty())
    }
}
