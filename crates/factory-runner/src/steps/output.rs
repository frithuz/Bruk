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

pub(super) fn start(env: &StepEnv<'_>, step: usize, entry: EntryId) -> Option<Writer> {
    let sink = env.store.as_ref()?.output(&env.request.run_id)?;
    let run = env.request.run_id.clone();
    let control = env.control.clone();
    let tx = env.tx.clone();
    Some(Writer::new(
        entry,
        Arc::new(env.redactor.clone()),
        move |part| {
            if let Err(reason) = sink.write(&run, part) {
                control.pause_for_storage(
                    &tx,
                    StoragePause {
                        entry,
                        step,
                        reason,
                    },
                );
            }
        },
    ))
}

pub(super) fn finish(env: &StepEnv<'_>, writer: Writer, complete: bool) {
    let seal = writer.finish(complete);
    let _ = env.tx.send(RunnerEvent::Recorded {
        fact: Box::new(RunFact::OutputV1 { seal }),
    });
}
