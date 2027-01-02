//! Interpose only at the journal boundary. A shell command can run
//! only after the runner commits a dispatch reservation. Stop at the
//! previous commit, which makes publish pending for the first time.
use super::*;
use factory_runner_api::{
    Launch, ReviewFailure, RunHandle, Runner, RunnerEvent, WorkflowRunRequest,
};
use factory_workflow_runtime::{
    artifact::{Capture, Input},
    audit::Observation,
    checkpoint::HostState,
    journal::{Journal, Phase, RecoveryAccess, Store},
};
use factory_workflows::{
    changes::{CheckoutPolicy, ReviewSeal},
    machine::WorkId,
    output::Sink,
    run_hold::MergeConflict,
};
use std::sync::mpsc;

#[derive(Clone, Default)]
pub(super) struct BeforePublish {
    pub arrived: Arc<AtomicBool>,
    pub dispatched: Arc<AtomicBool>,
}

impl Runner for BeforePublish {
    fn spawn(
        &self,
        request: WorkflowRunRequest,
        mut launch: Launch,
    ) -> (RunHandle, mpsc::Receiver<RunnerEvent>) {
        let (tx, rx) = mpsc::sync_channel(1);
        launch.store = Arc::new(Guard {
            inner: launch.store,
            barrier: self.clone(),
            control: Mutex::new(rx),
        });
        let (handle, events) = LocalRunner.spawn(request, launch);
        tx.send(handle.clone()).unwrap();
        (handle, events)
    }

    fn verify_checkout(
        &self,
        host: &HostState,
        seal: &ReviewSeal,
        policy: CheckoutPolicy,
    ) -> Result<(), ReviewFailure> {
        LocalRunner.verify_checkout(host, seal, policy)
    }
    fn recovery<'a>(
        &'a self,
        request: &'a WorkflowRunRequest,
        cancel: &'a CancelToken,
    ) -> Box<dyn RecoveryAccess + 'a> {
        LocalRunner.recovery(request, cancel)
    }
    fn keep_lane_version(
        &self,
        conflict: &MergeConflict,
        lane: &str,
    ) -> Result<Vec<String>, String> {
        LocalRunner.keep_lane_version(conflict, lane)
    }
    fn remove_lane_copies(&self, copies: &[PathBuf]) {
        LocalRunner.remove_lane_copies(copies)
    }
    fn lanes_with_change(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
        dir: &Path,
        change: &factory_types::AgentSettingsChange,
    ) -> Result<Vec<String>, String> {
        LocalRunner.lanes_with_change(request, host, dir, change)
    }
    fn claim_workspace(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
    ) -> Result<fs::File, String> {
        LocalRunner.claim_workspace(request, host)
    }
}

struct Guard {
    inner: Arc<dyn Store>,
    barrier: BeforePublish,
    control: Mutex<mpsc::Receiver<RunHandle>>,
}

impl Store for Guard {
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        let publisher = journal
            .checkpoint()
            .state()
            .snapshot
            .history()
            .iter()
            .find(|v| v.work.invoke_id == "publish" && v.ended_ms.is_none());
        if let Some(step) = publisher
            && journal.issued().iter().any(|i| i.work == step.work.id)
        {
            self.barrier.dispatched.store(true, Ordering::SeqCst);
            return Err("Unexpected publication dispatch".into());
        }
        self.inner.commit(journal, events)?;
        if publisher.is_some()
            && journal.phase() == Phase::Running
            && !self.barrier.arrived.swap(true, Ordering::SeqCst)
        {
            let control = self.control.lock().unwrap().recv_timeout(LIMIT).unwrap();
            control.stop();
        }
        Ok(())
    }
    fn output(&self, run: &str) -> Option<Arc<dyn Sink>> {
        self.inner.output(run)
    }
    fn verify_review(&self, id: &WorkId) -> bool {
        self.inner.verify_review(id)
    }
    fn artifact_store(&self) -> Option<Arc<dyn Store>> {
        self.inner.artifact_store()
    }
    fn artifact_input(&self, i: Input<'_>) -> Result<Option<Vec<u8>>, &'static str> {
        self.inner.artifact_input(i)
    }
    fn capture_artifact(&self, c: Capture<'_>) -> Result<String, &'static str> {
        self.inner.capture_artifact(c)
    }
    fn captures_audit(&self) -> bool {
        self.inner.captures_audit()
    }
    fn launch_failed(&self, run: &str, digest: &str) -> Result<(), String> {
        self.inner.launch_failed(run, digest)
    }
    fn observe(&self, id: &str, event: &Observation) -> Result<(), String> {
        self.inner.observe(id, event)
    }
}
