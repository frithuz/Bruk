//! Collect handlers once. The same instances that supplied the descriptors
//! at registration receive calls for the lifetime of the connection.

mod agents;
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
    ModuleSettingsHandler,
    agent::AgentProvider,
    commands::CommandHandler,
    issues::IssueSourceProvider,
    settings::SettingsMap,
    steps::{StepTypeDescriptor, WorkflowStepHandler},
    views::ViewProvider,
};
use factory_module_protocol::{MAX_ID, Offer, Peer, Registration, RpcError, VERIFY};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Reply;

pub(crate) struct Handlers {
    sessions: sessions::Sessions,
    agents: BTreeMap<AgentProviderId, Arc<dyn AgentProvider>>,
    sources: BTreeMap<IssueSourceId, Arc<dyn IssueSourceProvider>>,
    steps: Vec<(StepTypeDescriptor, Arc<dyn WorkflowStepHandler>)>,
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
        let handlers = Self {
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
            settings: module.settings_handler(),
            commands: module.command_handler(),
            views: module.view_provider(),
        };
        let mut registration = Registration {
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
            ..Default::default()
        };
        if selected.features.iter().any(|feature| feature == VERIFY) {
            for (descriptor, step) in &handlers.steps {
                if step.operation_verifier().is_some() {
                    registration.step_verifiers.push(descriptor.id.clone());
                }
            }
            for (id, source) in &handlers.sources {
                if source.comment_verifier().is_some() {
                    registration.comment_verifiers.push(id.clone());
                }
            }
        }
        Ok((handlers, registration))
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
            "settings.settings_schema" => reply(pane()?.settings_schema(ctx)),
            "settings.validate_settings" => reply(pane()?.validate_settings(ctx, &values()?)),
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
