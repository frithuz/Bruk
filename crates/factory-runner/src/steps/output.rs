//! Storage errors request the same cooperative stop at a safe point as
//! Pause. Never change the result consumed by the workflow.
use super::StepEnv;
use crate::{RunControlHandle, RunnerEvent, recording::EventSender};
use factory_workflows::{
    output::{Failure, StoragePause, Writer},
    run_facts::RunFact,
    transcript::EntryId,
};
use std::sync::Arc;

impl RunControlHandle {
    pub(crate) fn storage_pause(&self) -> Option<StoragePause> {
        *self.shared.storage.lock().expect("storage pause")
    }

    pub(crate) fn pause_for_storage(&self, tx: &EventSender, pause: StoragePause) {
        self.pause();
        let mut saved = self.shared.storage.lock().expect("storage pause");
        if saved.is_none()
            || (pause.reason == Failure::Lost && saved.is_some_and(|s| s.reason != Failure::Lost))
        {
            *saved = Some(pause);
            let _ = tx.send(RunnerEvent::Recorded {
                fact: Box::new(RunFact::StorageV1 { pause: *saved }),
            });
        }
    }
}

/// Shared by all the operations of one step. Session sinks need owned
/// handles because providers can call back on their own threads.
pub(super) struct Source {
    sink: Arc<dyn factory_workflows::output::Sink>,
    run: String,
    step: usize,
    control: RunControlHandle,
    tx: EventSender,
    redactor: Arc<factory_secrets::SecretRedactor>,
}

impl Source {
    pub fn new(env: &StepEnv<'_>, step: usize) -> Option<Self> {
        Some(Self {
            sink: env.store.as_ref()?.output(&env.request.run_id)?,
            run: env.request.run_id.clone(),
            control: env.control.clone(),
            tx: env.tx.clone(),
            redactor: Arc::new(env.redactor.clone()),
            step,
        })
    }
    pub fn writer(self: &Arc<Self>, entry: EntryId) -> Writer {
        let source = self.clone();
        Writer::new(entry, self.redactor.clone(), move |part| {
            if let Err(reason) = source.sink.write(&source.run, part) {
                source.control.pause_for_storage(
                    &source.tx,
                    StoragePause {
                        entry,
                        step: source.step,
                        reason,
                    },
                );
            }
        })
    }
}

pub(super) fn start(env: &StepEnv<'_>, step: usize, entry: EntryId) -> Option<Writer> {
    Some(Arc::new(Source::new(env, step)?).writer(entry))
}

pub(super) fn finish(env: &StepEnv<'_>, writer: Writer, complete: bool) {
    let seal = writer.finish(complete);
    let _ = env.tx.send(RunnerEvent::Recorded {
        fact: Box::new(RunFact::OutputV1 { seal }),
    });
}
