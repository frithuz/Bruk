//! Collect handlers once. The same instances that supplied the descriptors
//! at registration receive calls for the lifetime of the connection.

mod agents;
mod artifacts;
mod issues;
mod sessions;
mod steps;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_module_api::{
    AgentProviderId, CancelToken, IssueSourceId, Module, ModuleContext, ModuleError,
    ModuleSettingsHandler, StepTypeId,
    agent::AgentProvider,
    commands::CommandHandler,
    issues::IssueSourceProvider,
    settings::SettingsMap,
    steps::{StepTypeDescriptor, WorkflowStepHandler},
    verification::OperationId,
    views::ViewProvider,
};
use factory_module_protocol::{
    MAX_ID, Offer, Peer, Registration, RpcError, VERIFY, validate_evidence,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Reply;

pub(crate) struct Handlers {
    provider: Option<factory_module_protocol::provider::Handler>,
    artifacts: Option<artifacts::Handler>,
    exporter: Option<(
        factory_module_api::exporter::Contribution,
        Arc<dyn factory_module_api::exporter::Exporter>,
    )>,
    sessions: sessions::Sessions,
    agents: BTreeMap<AgentProviderId, Arc<dyn AgentProvider>>,
    sources: BTreeMap<IssueSourceId, Arc<dyn IssueSourceProvider>>,
    steps: Vec<(StepTypeDescriptor, Arc<dyn WorkflowStepHandler>)>,
    step_verifiers: Vec<StepTypeId>,
    comment_verifiers: Vec<IssueSourceId>,
    pub(crate) settings: Option<Arc<dyn ModuleSettingsHandler>>,
    pub(crate) commands: Option<Arc<dyn CommandHandler>>,
    pub(crate) views: Option<Arc<dyn ViewProvider>>,
}

impl Handlers {
    pub(crate) fn collect(
        module: &dyn Module,
        selected: &Offer,
    ) -> Result<(Self, Registration), RpcError> {
        let agents = module.agent_providers();
        let agent_providers: Vec<_> = agents.iter().map(|a| a.descriptor()).collect();
        let sources = module.issue_sources();
        let issue_sources: Vec<_> = sources.iter().map(|s| s.descriptor()).collect();
        let exporter = match (module.manifest().contributions.exporter, module.exporter()) {
            (None, None) => None,
            (Some(decl), Some(handler))
                if decl.valid() && selected.features.iter().any(|f| f == decl.feature()) =>
            {
                Some((decl, handler))
            }
            _ => return Err(RpcError::invalid()),
        };
        let mut handlers = Self {
            provider: factory_module_protocol::provider::Handler::collect(module, selected)?,
            artifacts: artifacts::Handler::collect(module, selected)?,
            exporter,
            sessions: sessions::Sessions::default(),
            agents: agent_providers
                .iter()
                .map(|a| a.id.clone())
                .zip(agents)
                .collect(),
            sources: issue_sources
                .iter()
                .map(|s| s.id.clone())
                .zip(sources)
                .collect(),
            steps: module
                .step_handlers()
                .into_iter()
                .map(|step| (step.descriptor(), step))
                .collect(),
            step_verifiers: Vec::new(),
            comment_verifiers: Vec::new(),
            settings: module.settings_handler(),
            commands: module.command_handler(),
            views: module.view_provider(),
        };
        // Freeze eligibility at registration. A handler that gains a verifier
        // later cannot enable a method its peer never negotiated.
        if selected.features.iter().any(|feature| feature == VERIFY) {
            for (descriptor, step) in &handlers.steps {
                if step.operation_verifier().is_some() {
                    handlers.step_verifiers.push(descriptor.id.clone());
                }
            }
            for (id, source) in &handlers.sources {
                if source.comment_verifier().is_some() {
                    handlers.comment_verifiers.push(id.clone());
                }
            }
        }
        let registration = Registration {
            secret_provider: handlers.provider.as_ref().map(|h| h.descriptor().clone()),
            artifact_exporter: handlers.artifacts.as_ref().map(|h| h.decl),
            exporter: handlers.exporter.as_ref().map(|p| p.0),
            agent_providers,
            issue_sources,
            step_types: handlers
                .steps
                .iter()
                .map(|(descriptor, _)| descriptor.clone())
                .collect(),
            settings_pane: handlers.settings.is_some(),
            commands: handlers.commands.is_some(),
            views: handlers.views.is_some(),
            definitions: module.definitions(),
            step_verifiers: handlers.step_verifiers.clone(),
            comment_verifiers: handlers.comment_verifiers.clone(),
        };
        Ok((handlers, registration))
    }

    /// Lookups never receive the module context, execution request, callback
    /// handles or a connection on which to request services.
    pub(crate) fn verify(&self, method: &str, params: &Value, cancel: &CancelToken) -> Reply {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Lookup {
            id: String,
            operation_id: OperationId,
        }
        let lookup = || object::<Lookup>(params);
        let (verifier, operation_id, ports) = match method {
            "step.verify" if !self.step_verifiers.is_empty() => {
                let Lookup { id, operation_id } = lookup()?;
                let (descriptor, step) = self
                    .steps
                    .iter()
                    .find(|(d, _)| d.id.as_str() == id && self.step_verifiers.contains(&d.id))
                    .ok_or_else(RpcError::invalid)?;
                (
                    step.operation_verifier(),
                    operation_id,
                    descriptor.outputs.as_slice(),
                )
            }
            "issues.verify" if !self.comment_verifiers.is_empty() => {
                let Lookup { id, operation_id } = lookup()?;
                let source = self
                    .sources
                    .get(id.as_str())
                    .filter(|_| self.comment_verifiers.iter().any(|i| i.as_str() == id))
                    .ok_or_else(RpcError::invalid)?;
                (source.comment_verifier(), operation_id, &[][..])
            }
            _ => return Err(RpcError::unknown()),
        };
        let result = verifier
            .ok_or_else(RpcError::unknown)?
            .lookup(operation_id, cancel);
        if cancel.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        if let Ok(Some(receipt)) = &result {
            validate_evidence(receipt, operation_id, ports)?;
        }
        reply(result)
    }

    pub(crate) fn dispatch(
        &self,
        ctx: &ModuleContext,
        peer: &Peer,
        method: &str,
        params: Value,
        cancel: &CancelToken,
    ) -> Reply {
        let pane = || self.settings.as_ref().ok_or_else(RpcError::unknown);
        let values =
            || SettingsMap::deserialize(&params["values"]).map_err(|_| RpcError::invalid());
        let views = || self.views.as_ref().ok_or_else(RpcError::unknown);
        match method {
            _ if method.starts_with("secret.") => self
                .provider
                .as_ref()
                .ok_or_else(RpcError::unknown)?
                .dispatch(method, params, cancel),
            _ if method.starts_with("artifact.") => self
                .artifacts
                .as_ref()
                .ok_or_else(RpcError::unknown)?
                .dispatch(ctx, peer, method, &params, cancel),
            _ if method.starts_with("telemetry.") => {
                let (decl, exporter) = self.exporter.as_ref().ok_or_else(RpcError::unknown)?;
                match method {
                    "telemetry.destination" => reply(exporter.destination(ctx)),
                    "telemetry.export" => {
                        let batch: factory_module_api::exporter::Batch = object(&params)?;
                        if !batch.valid(*decl) {
                            return Err(RpcError::invalid());
                        }
                        reply(Ok(exporter.export(ctx, &batch, cancel)))
                    }
                    "telemetry.logs" if decl.supports_logs() => {
                        let batch: factory_module_api::exporter::LogBatch = object(&params)?;
                        if !batch.valid(*decl) {
                            return Err(RpcError::invalid());
                        }
                        reply(exporter.export_logs(ctx, &batch, cancel))
                    }
                    "telemetry.flush_logs" if decl.supports_logs() => {
                        exporter.flush_logs(cancel);
                        Ok(Value::Null)
                    }
                    "telemetry.shutdown_logs" if decl.supports_logs() => {
                        exporter.shutdown_logs();
                        Ok(Value::Null)
                    }
                    "telemetry.link" if decl.links => {
                        reply(Ok(exporter.link(ctx, &object(&params)?)))
                    }
                    "telemetry.flush" => {
                        exporter.flush(cancel);
                        Ok(Value::Null)
                    }
                    "telemetry.shutdown" => {
                        exporter.shutdown();
                        Ok(Value::Null)
                    }
                    _ => Err(RpcError::unknown()),
                }
            }
            "settings.settings_schema" => reply(pane()?.settings_schema(ctx)),
            "settings.validate_settings" => reply(pane()?.validate_settings(ctx, &values()?)),
            "settings.invoke_private_action" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Submission {
                    action_id: String,
                    values: SettingsMap,
                    input: factory_module_api::secret::SecretString,
                }
                let submit: Submission = object(&params)?;
                if submit.input.is_empty()
                    || submit.input.expose().len() > 65536
                    || submit.action_id.is_empty()
                {
                    return Err(RpcError::invalid());
                }
                let result = pane()?
                    .invoke_private_action(ctx, &submit.action_id, &submit.values, submit.input)
                    .map_err(|_| RpcError::new(-32000, "Private action failed"))?;
                reply(Ok(result))
            }
            "settings.invoke_setting_action" => reply(pane()?.invoke_setting_action(
                ctx,
                params["action_id"].as_str().ok_or_else(RpcError::invalid)?,
                &values()?,
            )),
            "command.run_command" => {
                let commands = self.commands.as_ref().ok_or_else(RpcError::unknown)?;
                reply(commands.run_command(ctx, request(&params)?, cancel))
            }
            "view.render_view" => reply(views()?.render_view(ctx, &request(&params)?)),
            "view.on_view_action" => reply(views()?.on_view_action(ctx, request(&params)?)),
            "step.settings_schema" | "step.execute" if !self.steps.is_empty() => {
                self.dispatch_step(ctx, peer, method, &params, cancel)
            }
            _ if method.starts_with("agent.") && !self.agents.is_empty() => {
                self.dispatch_agent(ctx, peer, method, &params, cancel)
            }
            "session.prompt"
            | "session.config_options"
            | "session.steer"
            | "session.cancel"
            | "session.close"
                if !self.agents.is_empty() =>
            {
                self.sessions.dispatch(method, &params, cancel)
            }
            _ if method.starts_with("issues.") => {
                self.dispatch_issues(ctx, method, &params, cancel)
            }
            _ => Err(RpcError::unknown()),
        }
    }
}

fn request<T: DeserializeOwned>(params: &Value) -> Result<T, RpcError> {
    let request = &params["request"];
    if request.get("context").is_some_and(|ctx| !ctx.is_object()) {
        return Err(RpcError::invalid());
    }
    object(request)
}

fn object<T: DeserializeOwned>(value: &Value) -> Result<T, RpcError> {
    // Serde also accepts positional arrays for structs. The protocol requires objects.
    if !value.is_object() {
        return Err(RpcError::invalid());
    }
    T::deserialize(value).map_err(|_| RpcError::invalid())
}

fn reply(result: Result<impl Serialize, ModuleError>) -> Reply {
    let value = result.map_err(|error| RpcError::typed(&error))?;
    serde_json::to_value(value).map_err(|_| RpcError::protocol())
}

// A rejected callback stops just this operation. Keep it distinct from
// host cancellation and from an error reported by the module.
fn with_callback<Event: Serialize, Output: Serialize>(
    peer: &Peer,
    method: &str,
    handle: &Value,
    cancel: &CancelToken,
    run: impl FnOnce(&(dyn Fn(Event) + Send + Sync), &CancelToken) -> Result<Output, ModuleError>,
) -> Reply {
    const CALLBACK_TIMEOUT: Duration = Duration::from_secs(30);
    let handle = handle
        .as_u64()
        .filter(|id| (1..=MAX_ID).contains(id))
        .ok_or_else(RpcError::invalid)?;
    let stop = CancelToken::new();
    let token = stop.clone();
    let _registration = cancel.on_cancel(move || token.cancel());
    if stop.is_cancelled() {
        return Err(RpcError::cancelled());
    }
    let failed = Mutex::new(false);
    let send = |value: Event| {
        // A handler may report from several threads. Await each acknowledgement
        // in order, without blocking another invocation.
        let mut failed = failed.lock().unwrap();
        if *failed || stop.is_cancelled() {
            return;
        }
        let args = json!({"handle":handle, "value":value});
        if peer
            .request::<()>(method, args, &stop, CALLBACK_TIMEOUT)
            .is_err()
        {
            *failed = true;
            drop(failed);
            stop.cancel();
        }
    };
    let outcome = run(&send, &stop);
    if cancel.is_cancelled() {
        return Err(RpcError::cancelled());
    }
    if failed.into_inner().unwrap() {
        return Err(RpcError::protocol());
    }
    reply(outcome)
}

#[cfg(test)]
mod tests;
