//! Collect handlers once. The same instances that supplied the descriptors
//! at registration receive calls for the lifetime of the connection.

use std::sync::Arc;

use factory_module_api::{
    CancelToken, Module, ModuleContext, ModuleSettingsHandler, agent::AgentProvider,
    commands::CommandHandler, issues::IssueSourceProvider, steps::WorkflowStepHandler,
    views::ViewProvider,
};
use factory_module_protocol::{Offer, Peer, Registration, RpcError, VERIFY};
use serde_json::Value;

pub(crate) struct Handlers {
    pub(crate) agents: Vec<Arc<dyn AgentProvider>>,
    pub(crate) sources: Vec<Arc<dyn IssueSourceProvider>>,
    pub(crate) steps: Vec<Arc<dyn WorkflowStepHandler>>,
    pub(crate) settings: Option<Arc<dyn ModuleSettingsHandler>>,
    pub(crate) commands: Option<Arc<dyn CommandHandler>>,
    pub(crate) views: Option<Arc<dyn ViewProvider>>,
}

impl Handlers {
    pub(crate) fn collect(
        module: &dyn Module,
        selected: &Offer,
    ) -> Result<(Self, Registration), RpcError> {
        let handlers = Self {
            agents: module.agent_providers(),
            sources: module.issue_sources(),
            steps: module.step_handlers(),
            settings: module.settings_handler(),
            commands: module.command_handler(),
            views: module.view_provider(),
        };
        let mut registration = Registration {
            agent_providers: handlers.agents.iter().map(|a| a.descriptor()).collect(),
            issue_sources: handlers.sources.iter().map(|s| s.descriptor()).collect(),
            step_types: handlers.steps.iter().map(|s| s.descriptor()).collect(),
            settings_pane: handlers.settings.is_some(),
            commands: handlers.commands.is_some(),
            views: handlers.views.is_some(),
            definitions: module.definitions(),
            ..Default::default()
        };
        if selected.features.iter().any(|feature| feature == VERIFY) {
            for (step, descriptor) in handlers.steps.iter().zip(&registration.step_types) {
                if step.operation_verifier().is_some() {
                    registration.step_verifiers.push(descriptor.id.clone());
                }
            }
            for (source, descriptor) in handlers.sources.iter().zip(&registration.issue_sources) {
                if source.comment_verifier().is_some() {
                    registration.comment_verifiers.push(descriptor.id.clone());
                }
            }
        }
        Ok((handlers, registration))
    }

    pub(crate) fn dispatch(
        &self,
        ctx: &ModuleContext,
        _peer: &Peer,
        method: &str,
        params: Value,
        _cancel: &CancelToken,
    ) -> Result<Value, RpcError> {
        let pane = || self.settings.as_ref().ok_or_else(RpcError::unknown);
        match method {
            "settings.settings_schema" => {
                let schema = pane()?
                    .settings_schema(ctx)
                    .map_err(|e| RpcError::typed(&e))?;
                serde_json::to_value(schema).map_err(|_| RpcError::protocol())
            }
            "settings.validate_settings" => {
                let values = serde_json::from_value(params["values"].clone())
                    .map_err(|_| RpcError::invalid())?;
                let problems = pane()?
                    .validate_settings(ctx, &values)
                    .map_err(|e| RpcError::typed(&e))?;
                serde_json::to_value(problems).map_err(|_| RpcError::protocol())
            }
            _ => Err(RpcError::unknown()),
        }
    }
}
