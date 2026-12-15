use crate::server::Help;
use factory_storage::storage::inspection::Saved;
use factory_workflow_runtime::journal::Phase;
use factory_workflows::RunExecutionState::*;
use serde_json::{Value, json};

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    project_id: i64,
    #[schemars(length(min = 1, max = 128))]
    run_id: String,
}

pub fn register(help: &mut Help, saved: Saved) {
    help.add(
        "explain_run",
        "Explain a saved run by project ID and run ID, including recorded attempts and next steps in Bruk.",
        move |a: Run| explain(&saved, a),
    );
}

fn explain(saved: &Saved, a: Run) -> Result<Value, &'static str> {
    if a.run_id.trim().is_empty() || a.run_id.chars().count() > 128 {
        return Err("Supply a run ID of 1 to 128 characters.");
    }
    let run = saved
        .run(a.project_id, &a.run_id)
        .map_err(|_| "Run history unavailable for this project and run ID.")?;
    let interrupted = run.phase == Some(Phase::Interrupted) || run.state == Some(Interrupted);
    let verification = interrupted && run.pending != Some(0);
    let (reason, action, section) = match if interrupted {
        Some(Interrupted)
    } else {
        run.state
    } {
        Some(Interrupted) => (
            "interrupted",
            if verification {
                "Use Recover Run to check for effects. Verify the destination before Confirm Retry. Stop Run if the action already happened."
            } else {
                "Open the interrupted run and review Recover Run or Stop Run."
            },
            "/held-runs#checking-interrupted-work",
        ),
        Some(NeedsApproval) => (
            "approval",
            "Review the pending decision in the run before answering.",
            "/statecharts#approval-and-waiting-cycles",
        ),
        Some(Failed) if run.checkout_attempts.is_some() => (
            "checkout_failed",
            "Check pull request access and review the checkout retry in Bruk.",
            "/held-runs#pull-request-checkout",
        ),
        Some(Failed) if run.retry_record => (
            "operation_failed",
            "Check for partial effects before using Retry Step on the failed row.",
            "#retry-step-on-a-failed-run",
        ),
        Some(Failed) => (
            "failed",
            "Review the failure in the run. No saved step retry was found.",
            "#when-a-step-fails",
        ),
        Some(Stopped) => (
            "stopped",
            "Review completed work before starting fresh.",
            "#a-projects-run-history",
        ),
        Some(Succeeded) => (
            "completed",
            "Review the completed run in Run history.",
            "#a-projects-run-history",
        ),
        Some(Running) => (
            "running",
            "Open the live run to check current progress.",
            "#a-runs-view",
        ),
        Some(Pausing) => (
            "pausing",
            "Wait until saving finishes before quitting.",
            "/held-runs#pausing-work",
        ),
        Some(Resuming) => (
            "resuming",
            "Wait for Bruk to check run access.",
            "/held-runs#pausing-work",
        ),
        Some(WaitingForSetup) => (
            "setup",
            "Resolve the session setup question in Bruk.",
            "/held-runs",
        ),
        Some(Paused) => (
            "paused",
            "Review the paused run before resuming.",
            "#a-runs-view",
        ),
        Some(TimedOut) => (
            "timed_out",
            "Check the quiet step before using Retry Step.",
            "/held-runs#timed-out-runs",
        ),
        Some(NeedsSignIn) => (
            "sign_in",
            "Sign in to the agent and review Resume.",
            "/held-runs#runs-whose-agent-turns-out-to-be-signed-out",
        ),
        Some(SettingsChanged) => (
            "settings_changed",
            "Review the files before choosing Keep or Undo.",
            "/held-runs#agent-settings-changes",
        ),
        Some(MergeConflict) => (
            "merge_conflict",
            "Resolve conflicts before resuming.",
            "/held-runs#merge-conflicts",
        ),
        Some(Frozen) => (
            "held",
            "Review the hold and available actions in Bruk.",
            "/held-runs",
        ),
        None => (
            "incomplete",
            "Check the run in Bruk. The saved status is incomplete.",
            "#a-projects-run-history",
        ),
    };
    Ok(json!({
        "snapshot": "Saved history only. Live state may have changed. No action or verification was performed.",
        "status": run.state,
        "journal_phase": run.phase,
        "last_recorded_step_index": run.step_index,
        "attempt": run.attempt,
        "checkout_attempts": run.checkout_attempts,
        "reason": reason,
        "outcome_uncertain": verification || run.state.is_none() || run.pending.is_some_and(|n| n > 0),
        "action": action,
        "manual": format!("bruk://manual/workflows{section}"),
    }))
}
