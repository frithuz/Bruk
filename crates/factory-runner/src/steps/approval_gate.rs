//! Approval gates: the run waits for a person, in the Inbox, with what it has changed so far.

use std::time::Instant;

use factory_config::inbox::ReviewFileStat;
use factory_secrets::SecretsCache;
use factory_types::DiffFileChange;
use factory_workflows::{
    definitions::ApprovalGateStepDef,
    workflow_run::{RunStepStatus, StepAgentInfo, StepTranscriptEntry},
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, current_git_info,
    step_outputs,
};
use crate::{GateDecision, RunnerError, RunnerEvent};

impl Step for ApprovalGateStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        run_approval_gate(env, self, input).into()
    }
}

/// Waits for a person to approve the run's changes so far, or to request changes or stop the run.
/// The run's secrets don't wait in memory meanwhile.
fn run_approval_gate(
    env: &mut StepEnv<'_>,
    step: &ApprovalGateStepDef,
    input: &StepInput<'_>,
) -> Result<StepOutput, RunnerError> {
    let step_index = input.index;
    let node_path = &input.path;
    let step_id = step.id.as_str();
    let step_name = step.name.as_str();
    let started = Instant::now();
    let rendered_prompt = input.template.render(&step.prompt);

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step_id.to_owned(),
        title: step_name.to_owned(),
        actor_badge: "You".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(StepAgentInfo {
            agent_name: "Human approval".to_owned(),
            agent_scope: None,
            provider: "Operator".to_owned(),
            model: "Manual gate".to_owned(),
            sandbox: "—".to_owned(),
            config: "Inbox".to_owned(),
            approvals: "Required".to_owned(),
        }),
        git_info: Box::new(current_git_info(env)),
    });

    let (diffs, diff_summary) = gate_diffs(env);
    let _ = env.tx.send(RunnerEvent::DiffUpdated { diffs });

    let gate_id = format!("gate-{}-{step_index}", env.request.run_id);
    // Open the gate before announcing it: listeners may resolve it as soon as they receive
    // ApprovalRequested, possibly before this thread reaches wait_for_gate.
    env.control.open_gate(&gate_id);
    let _ = env.tx.send(RunnerEvent::ApprovalRequested {
        gate_id: gate_id.clone(),
        step_index,
        node_path: node_path.clone(),
        step_title: step_name.to_owned(),
        prompt: env.redactor.redact(&rendered_prompt),
        branch_name: env.branch_name.to_owned(),
        base_branch: env.request.default_branch.clone(),
        diff_summary,
    });

    // Clear and zeroize RunSecrets immediately before suspending at an ApprovalGate (§4)
    // so decrypted credentials never sit in RAM while waiting for human review.
    env.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.gate.requested run_id={} gate_id={gate_id} step={:?}",
        env.request.run_id,
        step_name,
    );

    let decision = env.control.wait_for_gate();
    let duration_ms = started.elapsed().as_millis() as u64;
    let decision_label = match &decision {
        GateDecision::Approve { .. } => "approve",
        GateDecision::RequestChanges { .. } => "request_changes",
        GateDecision::Stop | GateDecision::StartWithout { .. } => "stop",
    };
    log::info!(
        "workflow.gate.decided run_id={} gate_id={gate_id} decision={decision_label} wait_ms={duration_ms}",
        env.request.run_id,
    );

    match decision {
        GateDecision::Approve { note } => {
            let msg = match note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(n) => format!("Approved: {n}"),
                None => "Approved by operator.".to_owned(),
            };
            let _ = env.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                node_path: node_path.clone(),
                entry: StepTranscriptEntry::UserSteering {
                    message: msg.clone(),
                },
            });
            let outputs = step_outputs(step_id, 0, &msg, "", &msg);
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Done,
                duration_ms,
                output_preview: msg.clone(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Ok(StepOutput {
                capture: StepOutputCapture {
                    exit_code: 0,
                    output: msg,
                    ..Default::default()
                },
                outputs,
            })
        }
        GateDecision::RequestChanges { note } => {
            let reason = note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Changes requested at review gate");
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Failed,
                duration_ms,
                output_preview: reason.to_owned(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(RunnerError::Process(reason.to_owned()))
        }
        // Starting without MCP servers answers a step waiting for them, not an approval.
        GateDecision::Stop | GateDecision::StartWithout { .. } => {
            let _ = env.tx.send(RunnerEvent::StepFinished {
                step_index,
                node_path: node_path.clone(),
                status: RunStepStatus::Stopped,
                duration_ms,
                output_preview: "Stopped at approval gate".to_owned(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(RunnerError::Stopped)
        }
    }
}

/// What the run has changed so far, redacted: the files' diffs, and their summary for a gate's
/// Inbox item.
fn gate_diffs(env: &StepEnv<'_>) -> (Vec<DiffFileChange>, Vec<ReviewFileStat>) {
    let mut diffs = env.diff_base.collect(env.working_dir);
    env.redactor.redact_diffs(&mut diffs);
    let summary = diffs
        .iter()
        .map(|d| ReviewFileStat {
            path: d.path.clone(),
            additions: d.additions as u32,
            deletions: d.deletions as u32,
        })
        .collect();
    (diffs, summary)
}
