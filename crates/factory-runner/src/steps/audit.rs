//! Worker observations share the operation already committed by the driver.
//! Never pass a command, transcript, credential, environment or report here.
use super::{StepEnv, StepInput};
use crate::RunnerError;
use factory_module_api::agent::{AgentEvent, ToolCallStatus};
use factory_modules::{HostSession, ModuleHost};
use factory_secrets::SecretRedactor;
use factory_workflow_runtime::{
    audit::{Actor, Observation, sha256},
    journal::Store,
};
use factory_workflows::step_context::{StepContextBundle, SubagentContextSpec};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub(super) struct Audit {
    store: Arc<dyn Store>,
    run: String,
    fields: BTreeMap<&'static str, String>,
}

impl StepInput<'_> {
    pub(super) fn audit(&self, env: &StepEnv<'_>) -> Option<Audit> {
        let store = env.store.clone().filter(|store| store.captures_audit())?;
        let (work, dispatch) = self.machine?;
        let mut fields = BTreeMap::from([
            ("operation_id", dispatch.id.to_string()),
            ("attempt", work.id.attempt.clone()),
            ("invocation", work.invoke_id.clone()),
            ("step_index", self.index.to_string()),
        ]);
        if let Some(lane) = &env.lane {
            fields.insert("lane", lane.lane.clone());
        }
        if let Some(context) = &env.telemetry {
            fields.insert("trace_id", context.context.trace_id.clone());
            fields.insert("span_id", context.context.span_id.clone());
        }
        Some(Audit {
            store,
            run: work.id.run_id.clone(),
            fields,
        })
    }
}

// Providers supply labels as well as IDs. Accept identifier-shaped
// metadata only and apply the execution redactor before signing it.
fn identifier(value: &str, redactor: &SecretRedactor) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-+/:".contains(&c))
        && !value.contains("://")
        && redactor.redact(value) == value
}

impl Audit {
    pub(super) fn operation_id(&self) -> &str {
        &self.fields["operation_id"]
    }

    pub(super) fn record(&self, mut fact: Observation) -> Result<(), RunnerError> {
        fact.fields.extend(self.fields.clone());
        self.store.observe(&self.run, &fact).map_err(|_| {
            log::warn!(target: "bruk::workflow", "workflow.audit.write_failed run_id={} action={}", self.run.escape_debug(), fact.action);
            RunnerError::OperationInterrupted
        })
    }

    pub(super) fn module(
        mut self,
        host: &ModuleHost,
        module: &str,
        redactor: &SecretRedactor,
    ) -> Self {
        self.fields.insert("module_id", module.into());
        if let Some(info) = host.module_info(module)
            && identifier(&info.manifest.version, redactor)
        {
            self.fields.insert("module_version", info.manifest.version);
        }
        self
    }

    pub(super) fn agent(mut self, env: &StepEnv<'_>, bundle: &StepContextBundle) -> Self {
        self.fields.insert("provider", bundle.provider.to_string());
        if let Some(agent) = &bundle.agent {
            self.fields
                .insert("agent_definition", agent.canonical_id.clone());
            // Include every inherited definition. No rendered task, live
            // settings or resolved credentials enter the definition digest.
            let lineage = agent
                .lineage
                .iter()
                .map(|id| env.request.catalog.raw_agent(id))
                .collect::<Option<Vec<_>>>();
            if let Some(defs) = lineage
                && let Ok(bytes) = serde_json::to_vec(&defs)
            {
                self.fields.insert("agent_revision", sha256(bytes));
            }
        }
        if let Some(model) = &bundle.model
            && identifier(model, &env.redactor)
        {
            self.fields.insert("requested_model", model.clone());
        }
        self
    }

    fn actor(&self) -> Actor {
        Actor::new(
            "agent",
            self.fields
                .get("agent_definition")
                .unwrap_or(&self.fields["provider"]),
            "module",
            "observed",
        )
    }

    pub(super) fn session(&self, session: &HostSession, redactor: &SecretRedactor) {
        let mut fact = Observation::new("agent.session", "agent", "confirmed").actor(self.actor());
        if !session.session_id().is_empty() {
            fact = fact.field("session_sha256", sha256(session.session_id()));
        }
        if let Some(model) = session
            .config_options()
            .iter()
            .find(|option| option.category.as_deref() == Some("model") || option.id == "model")
            && identifier(&model.current_value, redactor)
        {
            fact = fact.field("confirmed_model", model.current_value.clone());
        }
        let _ = self.record(fact);
    }

    pub(super) fn child(
        &self,
        child: &str,
        spec: &SubagentContextSpec,
        requested: Option<&str>,
        redactor: &SecretRedactor,
    ) -> Result<(), RunnerError> {
        let mut audit = self.clone();
        audit.fields.insert("parent_agent", self.actor().id);
        audit
            .fields
            .insert("agent_definition", spec.canonical_id.clone());
        audit.fields.remove("agent_revision");
        if let Ok(definition) = serde_json::to_vec(spec) {
            audit.fields.insert("agent_revision", sha256(definition));
        }
        audit.fields.remove("requested_model");
        if let Some(model) = requested
            && identifier(model, redactor)
        {
            audit.fields.insert("requested_model", model.to_owned());
        }
        audit.record(
            Observation::new("subagent.dispatch", "agent", "unknown")
                .actor(self.actor())
                .field("child_id", child),
        )
    }

    /// An agent's tool notifications are claims. They do not establish
    /// the result of a check that Bruk itself did not execute.
    pub(super) fn tool(&self, event: &AgentEvent, session: &str, child: Option<&str>) {
        let (id, status, kind) = match event {
            AgentEvent::ToolCallStarted(call) => (&call.id, call.status, Some(call.kind)),
            AgentEvent::ToolCallUpdated(update) => {
                let Some(status) = update.status else {
                    return;
                };
                (&update.id, status, None)
            }
            _ => return,
        };
        let outcome = match status {
            ToolCallStatus::Completed => "reported_success",
            ToolCallStatus::Failed => "reported_failure",
            _ => "unknown",
        };
        let mut fact = Observation::new("agent.tool", "tool", outcome)
            .field("tool_id_sha256", sha256(id))
            .field("status", format!("{status:?}"));
        if !session.is_empty() {
            fact = fact.field("session_sha256", sha256(session));
        }
        if let Some(kind) = kind {
            fact = fact.field("tool_kind", format!("{kind:?}"));
        }
        if let Some(child) = child {
            fact = fact
                .field("parent_agent", self.actor().id)
                .field("child_id", child)
                .actor(Actor::new("agent", child, "module", "observed"));
            // The child's dispatch carries its actual model request and
            // definition. These three fields belong to the parent alone.
            let mut audit = self.clone();
            audit.fields.remove("requested_model");
            audit.fields.remove("agent_definition");
            audit.fields.remove("agent_revision");
            let _ = audit.record(fact);
        } else {
            let _ = self.record(fact.actor(self.actor()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::agent::{ToolCall, ToolCallUpdate, ToolKind};
    use factory_workflow_runtime::journal::Journal;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Observation>>);
    impl Store for Recorder {
        fn commit(&self, _: &Journal, _: &[String]) -> Result<(), String> {
            unreachable!()
        }
        fn observe(&self, run: &str, fact: &Observation) -> Result<(), String> {
            assert_eq!(run, "run");
            self.0.lock().unwrap().push(fact.clone());
            Ok(())
        }
    }

    #[test]
    fn provider_metadata_must_be_a_non_secret_identifier() {
        let redactor = SecretRedactor::from_raw_pairs([("test".into(), "synthetic-secret".into())]);
        assert!(identifier("provider/model-1.2:default", &redactor));
        for value in [
            "https://example.test/token",
            "raw prompt",
            "synthetic-secret",
            "model/synthetic-secret",
        ] {
            assert!(!identifier(value, &redactor));
        }
    }

    #[test]
    fn agent_reports_join_without_copying_tool_arguments_session_or_output() {
        let store = Arc::new(Recorder::default());
        let audit = Audit {
            store: store.clone(),
            run: "run".into(),
            fields: BTreeMap::from([
                ("provider", "assistant".into()),
                ("requested_model", "parent-model".into()),
                ("operation_id", "op".into()),
            ]),
        };
        let start = AgentEvent::ToolCallStarted(
            ToolCall::new("secret-id", "secret-title", ToolKind::Execute)
                .with_raw_input(serde_json::json!({"command":"secret-command"})),
        );
        let finish = AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("secret-id")
                .with_status(ToolCallStatus::Failed)
                .with_output_text("secret-output"),
        );
        for event in [start, finish] {
            audit.tool(&event, "secret-session", None);
            audit.tool(&event, "", Some("reviewer-1"));
        }
        let facts = store.0.lock().unwrap();
        assert_eq!(facts.len(), 4);
        assert!(!format!("{facts:?}").contains("secret"));
        for fact in facts.iter() {
            assert_eq!(fact.fields["operation_id"], "op");
            assert_eq!(fact.fields["tool_id_sha256"], sha256("secret-id"));
        }
        assert_eq!(facts[0].fields["session_sha256"], sha256("secret-session"));
        assert_eq!(facts[2].outcome, "reported_failure");
        assert_eq!(facts[3].actor.id, "reviewer-1");
        assert_eq!(facts[3].fields["parent_agent"], "assistant");
        assert_eq!(facts[2].fields["requested_model"], "parent-model");
        assert!(!facts[3].fields.contains_key("requested_model"));
    }
}
