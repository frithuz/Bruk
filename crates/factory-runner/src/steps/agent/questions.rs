//! One collector per parent turn. MCP acknowledges immediately. The
//! coordinator publishes the batch only once the turn has succeeded.
use super::*;
use factory_config::mcp::acp_session_servers;
use factory_modules::{BrukTool, BrukToolCall, BrukTools};
use factory_types::AgentQuestion;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Mutex;

pub(super) const UNAVAILABLE: &str =
    "Bruk's MCP server failed to start. This workflow requires ask_questions.";

pub(super) fn reopening(env: &StepEnv<'_>, input: &StepInput<'_>) -> bool {
    input.machine.is_some_and(|(work, op)| {
        op.conversation.is_some()
            || (work.input["conversation"] == true && env.control.suspended.is_some())
    })
}

// Once there is a session to return to, failing before dispatch cannot
// be treated as an ordinary turn failure by an authored onError transition.
pub(super) fn setup_error(
    env: &StepEnv<'_>,
    input: &StepInput<'_>,
    error: RunnerError,
) -> RunnerError {
    if reopening(env, input) {
        RunnerError::ConversationLost(error.to_string())
    } else {
        error
    }
}

#[derive(Default, Clone)]
pub(super) struct Questions(Arc<Mutex<Vec<AgentQuestion>>>);

impl Questions {
    pub(super) fn from_saved(questions: &[AgentQuestion]) -> Self {
        Self(Arc::new(Mutex::new(questions.to_vec())))
    }

    pub(super) fn attach(&self, request: &mut SessionRequest) {
        const MAX_QUESTIONS: usize = 32;
        let tool = BrukTool::new(
            "ask_questions",
            "Ask the operator one or more questions. Options are optional suggestions. \
             End this turn after asking. Bruk sends all answers together in your next turn. \
             A turn without questions completes the step.",
        ).with_input_schema(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["questions"],
            "properties": {
                "questions": {
                    "type": "array", "minItems": 1, "maxItems": MAX_QUESTIONS,
                    "items": {
                        "type": "object", "additionalProperties": false, "required": ["question"],
                        "properties": {
                            "question": {"type": "string", "minLength": 1},
                            "options": {"type": "array", "items": {"type": "string", "minLength": 1}}
                        }
                    }
                }
            }
        }));
        let batch = self.clone();
        let handler = Arc::new(move |call: &BrukToolCall, cancel: &CancelToken| {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Ask {
                questions: Vec<AgentQuestion>,
            }
            let Ask { questions } = serde_json::from_value(call.arguments.clone())
                .map_err(|_| "Supply a list of questions with optional string options")?;
            let mut pending = batch.0.lock().expect("questions");
            if cancel.is_cancelled()
                || questions.is_empty()
                || pending.len() + questions.len() > MAX_QUESTIONS
                || questions.iter().any(|q| {
                    q.question.trim().is_empty()
                        || q.options.iter().any(|item| item.trim().is_empty())
                })
            {
                return Err(format!(
                    "Ask up to {MAX_QUESTIONS} nonempty questions per turn, with nonempty options"
                ));
            }
            pending.extend(questions);
            Ok("Questions recorded. End this turn to wait for the answers.".into())
        });
        request.workflow_conversation = true;
        request.bruk_tools = Some(match request.bruk_tools.take() {
            Some(tools) => tools.with_handler(tool, handler),
            None => BrukTools::new(handler).with_tool(tool),
        });
    }

    pub(super) fn take(&self, env: &StepEnv<'_>) -> Vec<AgentQuestion> {
        let mut items = std::mem::take(&mut *self.0.lock().expect("questions"));
        for item in &mut items {
            item.question = env.redactor.redact(item.question.trim());
            for option in &mut item.options {
                *option = env.redactor.redact(option.trim());
            }
        }
        items
    }
}

// The configuration remains live. Refuse to reopen with a changed workspace
// or policy instead of freezing credentials or widening access on resume.
pub(super) fn access(
    env: &StepEnv<'_>,
    bundle: &StepContextBundle,
    request: &SessionRequest,
    children: Option<&StepChildren>,
) -> String {
    // Expand with the same environment as the host, after Start Without It.
    // Children inherit the base request, without the parent's artifact lease.
    // Expanded values can contain secrets. Only the digest leaves this function.
    let servers = |set: &ResolvedMcpSet, environment: &SessionEnvironment| {
        // Static definitions were already complete in earlier checkpoints.
        if set
            .servers
            .iter()
            .all(|s| s.def.env_references().is_empty())
        {
            return json!(set.servers.iter().map(|s| &s.def).collect::<Vec<_>>());
        }
        json!(acp_session_servers(set, &environment.agent_env()))
    };
    let specs = children.map_or(&[][..], |c| c.launcher.specs.as_slice());
    let child_env = children.map_or(&request.environment, |c| &c.launcher.base.environment);
    let policy = json!([
        env.request.project_id,
        env.working_dir,
        env.is_isolated_worktree,
        env.shared_working_dir,
        bundle.sandbox,
        env.request.sandbox_network,
        bundle.tools,
        bundle.include_repo_instructions,
        servers(&request.mcp_servers, &request.environment),
        specs,
        specs
            .iter()
            .map(|s| servers(&s.mcp, child_env))
            .collect::<Vec<_>>()
    ]);
    format!("{:x}", Sha256::digest(policy.to_string()))
}
