//! The `fail` step (BRUK-170): it fails on purpose, with its message, and its failure goes to the
//! nearest `on_failure:` handler around it, as any step's does.

use factory_workflows::{
    definitions::FailStepDef,
    workflow_run::{RunStepStatus, StepAgentInfo, StepTranscriptEntry},
};

use super::{Step, StepEnv, StepInput, StepResult, current_git_info, truncate_for_prompt};
use crate::{RunnerError, RunnerEvent};

impl Step for FailStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        let rendered = env
            .redactor
            .redact(input.template.render(&self.message).trim());
        let message = if rendered.is_empty() {
            format!("step '{}' failed on purpose", self.name)
        } else {
            rendered
        };
        let _ = env.tx.send(RunnerEvent::StepStarted {
            step_index: input.index,
            node_path: input.path.clone(),
            step_id: self.id.clone(),
            title: self.name.clone(),
            actor_badge: "Fail".to_owned(),
            attempt: input.attempt,
            max_attempts: input.max_attempts,
            agent_info: Box::new(StepAgentInfo {
                agent_name: "Fail".to_owned(),
                agent_scope: None,
                provider: "—".to_owned(),
                model: "—".to_owned(),
                sandbox: "—".to_owned(),
                config: "Fails on purpose".to_owned(),
                approvals: "—".to_owned(),
            }),
            git_info: Box::new(current_git_info(env)),
        });
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: input.index,
            node_path: input.path.clone(),
            entry: StepTranscriptEntry::Notice {
                message: message.clone(),
            },
        });
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index: input.index,
            node_path: input.path.clone(),
            status: RunStepStatus::Failed,
            duration_ms: 0,
            output_preview: truncate_for_prompt(&message, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        log::info!(
            "workflow.step.fail run_id={} step_index={} step={:?}",
            env.request.run_id,
            input.index,
            self.name,
        );
        Err(RunnerError::Fail(message)).into()
    }
}
