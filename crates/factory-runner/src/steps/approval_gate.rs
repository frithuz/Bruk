//! Approval gates: the run waits for a person, in the Inbox, with what it has changed so far.
//! A gate offers Approve and Request Changes, or its own choices in their place (BRUK-171), and
//! gives the steps after it what the person picked as its `choice`, with their note as its
//! `output`.

use std::{collections::BTreeMap, time::Instant};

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

/// The `choice` a gate gives once someone approves it.
const APPROVE: &str = "approve";
/// The `choice` a gate gives once someone requests changes.
const REQUEST_CHANGES: &str = "request_changes";

impl Step for ApprovalGateStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        run_approval_gate(env, self, input).into()
    }
}

/// Waits for a person to approve the run's changes so far, or to request changes or stop the run;
/// at a gate with choices of its own, to pick one of them or stop the run. The run's secrets don't
/// wait in memory meanwhile.
///
/// Request Changes supplies a choice and a note on completion. The
/// chart determines whether to repeat work, fail or continue.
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
    let rendered_prompt = step.prompt.clone();

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step_id.to_owned(),
        title: step_name.to_owned(),
        actor_badge: "You".to_owned(),
        // In a review loop, its card says which round it waits in.
        attempt: input.attempt,
        max_attempts: input.max_attempts,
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

    let gate_id = input
        .machine
        .and_then(|(work, _)| work.gate_id())
        .unwrap_or_else(|| crate::approval_gate_id(&env.request.run_id, step_index));
    // Open the gate before announcing it: listeners may resolve it as soon as they receive
    // ApprovalRequested, possibly before this thread reaches wait_for_gate.
    // A gate answered while its run was held there (BRUK-175) takes that answer as it opens, and
    // asks nobody.
    let review = input.machine.and_then(|(work, _)| {
        work.review_id()?;
        let id = work.id.clone();
        let store = env.store.clone();
        Some(std::sync::Arc::new(move || {
            store.as_ref().is_some_and(|store| store.verify_review(&id))
        }) as crate::ReviewCheck)
    });
    let (original, policy) = input
        .machine
        .map(|(_, dispatch)| (dispatch.review.clone(), dispatch.checkout_policy))
        .unwrap_or_default();
    let checkout = crate::changes::Review::open(env, &gate_id, original, policy);
    let answered = env
        .control
        .open_review(
            &gate_id,
            step.choices
                .listed()
                .iter()
                .map(|choice| choice.id.clone())
                .collect(),
            review,
            Some(checkout),
        )
        .inspect_err(|error| {
            let _ = env.tx.send(RunnerEvent::StepStatusChanged {
                step_index,
                node_path: node_path.clone(),
                planned: None,
                status: RunStepStatus::Failed,
                output_preview: error.to_string(),
            });
        })?;
    if !answered {
        // A held answer refers to the snapshot presented originally.
        // Never associate it with the checkout at resume time.
        if let Some(audit) = input.audit(env) {
            let fact = factory_workflow_runtime::audit::Observation::new(
                "review.snapshot",
                "gate",
                "confirmed",
            )
            .field("gate_id", &gate_id);
            audit.record(super::revision::capture(env, fact))?;
        }
        let _ = env.tx.send(RunnerEvent::ApprovalRequested {
            gate_id: gate_id.clone(),
            step_index,
            node_path: node_path.clone(),
            step_title: step_name.to_owned(),
            prompt: env.redactor.redact(&rendered_prompt),
            branch_name: env.branch_name.to_owned(),
            base_branch: env.request.default_branch.clone(),
            diff_summary,
            choices: step.choices.listed().to_vec(),
        });
    }

    // Clear and zeroize RunSecrets immediately before suspending at an ApprovalGate (§4)
    // so decrypted credentials never sit in RAM while waiting for human review.
    env.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.gate.requested run_id={} gate_id={gate_id} invoke_id={}",
        env.request.run_id,
        step.id,
    );

    let decision = env.wait_for_gate();
    // Another step held the run while the gate waited (BRUK-175): it stays open, a position the
    // run goes on from, with its Inbox item, and waits again as the same step once the run goes on.
    if decision == GateDecision::Stop && env.control.is_held() && !env.control.is_stopped() {
        log::info!(
            "workflow.gate.held run_id={} gate_id={gate_id}",
            env.request.run_id,
        );
        return Err(RunnerError::HeldAtGate);
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    let decision_label = match &decision {
        GateDecision::Approve { .. } => APPROVE,
        GateDecision::RequestChanges { .. } => REQUEST_CHANGES,
        GateDecision::Choice { .. } => "custom",
        GateDecision::Stop | GateDecision::StartWithout { .. } => "stop",
    };
    log::info!(
        "workflow.gate.decided run_id={} gate_id={gate_id} decision={decision_label} wait_ms={duration_ms}",
        env.request.run_id,
    );
    let finish = |status: RunStepStatus, output_preview: &str| {
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index,
            node_path: node_path.clone(),
            status,
            duration_ms,
            output_preview: output_preview.to_owned(),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
    };
    let said = |message: &str| {
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            node_path: node_path.clone(),
            entry: StepTranscriptEntry::UserSteering {
                record: None,
                message: message.to_owned(),
            },
        });
    };

    match decision {
        GateDecision::Approve { note } => {
            let note = given_note(note).map(|n| env.redactor.redact(&n));
            let msg = match &note {
                Some(n) => format!("Approved: {n}"),
                None => "Approved by operator.".to_owned(),
            };
            said(&msg);
            finish(RunStepStatus::Done, &msg);
            Ok(gate_output(step_id, APPROVE, 0, note, ""))
        }
        GateDecision::Choice { id, note } => {
            let note = given_note(note).map(|n| env.redactor.redact(&n));
            let label = step
                .choices
                .listed()
                .iter()
                .find(|choice| choice.id == id)
                .map_or(id.as_str(), |choice| choice.label.as_str());
            let msg = match &note {
                Some(n) => format!("Chose \"{label}\": {n}"),
                None => format!("Chose \"{label}\"."),
            };
            said(&msg);
            finish(RunStepStatus::Done, &msg);
            Ok(gate_output(step_id, &id, 0, note, ""))
        }
        GateDecision::RequestChanges { note } => {
            let note = given_note(note).map(|n| env.redactor.redact(&n));
            let reason = note
                .clone()
                .unwrap_or_else(|| "Changes requested at review gate".to_owned());
            said(&match &note {
                Some(n) => format!("Requested changes: {n}"),
                None => "Requested changes.".to_owned(),
            });
            finish(RunStepStatus::Done, &reason);
            Ok(gate_output(step_id, REQUEST_CHANGES, 0, note, ""))
        }
        // Starting without MCP servers answers a step waiting for them, not an approval.
        GateDecision::Stop | GateDecision::StartWithout { .. } => {
            finish(RunStepStatus::Stopped, "Stopped at approval gate");
            Err(RunnerError::Stopped)
        }
    }
}

/// The note a person sent with their decision, without the blanks around it; `None` when they
/// sent none, or only blanks.
fn given_note(note: Option<String>) -> Option<String> {
    note.map(|note| note.trim().to_owned())
        .filter(|note| !note.is_empty())
}

/// What gate `step_id` gives once a person decided it: their `choice`, the `exit_code` it ends
/// with, their note as its `output` (and `stdout`), and why it failed, if it did, as its `stderr`.
fn gate_output(
    step_id: &str,
    choice: &str,
    exit_code: i32,
    note: Option<String>,
    stderr: &str,
) -> StepOutput {
    let note = note.unwrap_or_default();
    let mut outputs: BTreeMap<String, String> =
        step_outputs(step_id, exit_code, &note, stderr, &note);
    outputs.insert(format!("{step_id}.choice"), choice.to_owned());
    StepOutput {
        capture: StepOutputCapture {
            exit_code,
            stdout: note.clone(),
            stderr: stderr.to_owned(),
            output: note,
        },
        outputs,
    }
}

/// What the run has changed so far, redacted: the files' diffs, and their summary for a gate's
/// Inbox item.
fn gate_diffs(env: &StepEnv<'_>) -> (Vec<DiffFileChange>, Vec<ReviewFileStat>) {
    let mut diffs = env.diff_base.collect(&env.working_dir, &env.request.run_id);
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
