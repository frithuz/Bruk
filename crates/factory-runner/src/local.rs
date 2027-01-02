//! The desktop runner. Only the operator's side of a control handle escapes
//! through the store interface. Steps and their cancellation stay here.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use factory_module_api::CancelToken;
use factory_runner_api::{
    GateDecision, Launch, RunControl, RunHandle, Runner, RunnerEvent, WorkflowRunRequest,
};
use factory_types::AgentSettingsChange;
use factory_workflow_runtime::{checkpoint::HostState, journal::RecoveryAccess};
use factory_workflows::run_hold::MergeConflict;

use crate::{RunControlHandle, chart, chart_lanes::ChartLanes, lanes, recovery::Providers};

pub struct LocalRunner;

impl Runner for LocalRunner {
    fn verify_checkout(
        &self,
        host: &factory_workflow_runtime::checkpoint::HostState,
        seal: &factory_workflows::changes::ReviewSeal,
        policy: factory_workflows::changes::CheckoutPolicy,
    ) -> Result<(), factory_runner_api::ReviewFailure> {
        crate::changes::verify_saved(host, seal, policy)
    }

    fn spawn(
        &self,
        request: WorkflowRunRequest,
        launch: Launch,
    ) -> (RunHandle, mpsc::Receiver<RunnerEvent>) {
        let (control, events) = chart::spawn(request, launch);
        (Arc::new(control), events)
    }

    fn recovery<'a>(
        &'a self,
        request: &'a WorkflowRunRequest,
        cancel: &'a CancelToken,
    ) -> Box<dyn RecoveryAccess + 'a> {
        Box::new(Providers { request, cancel })
    }

    fn keep_lane_version(
        &self,
        conflict: &MergeConflict,
        lane: &str,
    ) -> Result<Vec<String>, String> {
        lanes::keep_lane_version(conflict, lane)
    }

    fn remove_lane_copies(&self, copies: &[PathBuf]) {
        lanes::remove_lane_copies(copies);
    }

    fn lanes_with_change(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
        dir: &Path,
        change: &AgentSettingsChange,
    ) -> Result<Vec<String>, String> {
        let Some(saved) = &host.lane_state else {
            return Ok(vec![]);
        };
        let mut lanes: ChartLanes = serde_json::from_value(saved.clone())
            .map_err(|e| format!("Invalid lane workspace: {e}"))?;
        lanes.check_folders(
            &request.runtime_root(),
            &host.working_dir,
            &host.lane_copies,
        )?;
        lanes.with_change(dir, change)
    }

    fn claim_workspace(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
    ) -> Result<std::fs::File, String> {
        crate::claim_workspace(request, host)
    }
}

impl RunControl for RunControlHandle {
    fn interrupt(&self) {
        self.interrupt();
    }

    fn stop(&self) {
        self.stop();
    }

    fn is_stopped(&self) -> bool {
        self.is_stopped()
    }

    fn is_paused(&self) -> bool {
        self.is_paused()
    }

    fn pause(&self) {
        self.pause();
    }

    fn resolve_gate(&self, gate_id: &str, decision: GateDecision) -> bool {
        self.resolve_gate(gate_id, decision)
    }

    fn submit_review(
        &self,
        gate_id: &str,
        seal: Option<&factory_workflows::changes::ReviewSeal>,
        decision: GateDecision,
    ) -> Result<(), factory_runner_api::ReviewFailure> {
        self.submit_review(gate_id, seal, decision)
    }

    fn answer_questions(&self, id: &str, answers: Vec<String>) -> bool {
        self.answer_questions(id, answers)
    }

    fn push_steering(&self, note: String) {
        self.push_steering(note);
    }

    fn push_steering_to(&self, step_index: usize, note: String) {
        self.push_steering_to(step_index, note);
    }
}
