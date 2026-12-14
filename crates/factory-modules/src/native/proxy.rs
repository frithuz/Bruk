//! Adapt a single, already initialized native connection to the host's Module API.

mod issues;
mod steps;

use std::{sync::Arc, time::Duration};

use factory_module_api::{
    CancelToken, Module, ModuleContext, ModuleError, ModuleManifest, ModuleSettingsHandler,
    commands::{CommandHandler, CommandOutcome, CommandRequest},
    definitions::DefinitionBundle,
    issues::IssueSourceProvider,
    settings::{FieldProblem, SettingActionOutcome, SettingsMap, SettingsSchema},
    steps::WorkflowStepHandler,
    views::{ViewAction, ViewActionOutcome, ViewDocument, ViewProvider, ViewRequest},
};
use factory_module_protocol::{Offer, Registration, RpcError};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::NativeModule;

/// The host owns process startup and shutdown. The default Module lifecycle
/// methods keep registration from repeating either RPC.
pub struct RemoteModuleProxy {
    native: Arc<NativeModule>,
    registration: Registration,
    issue_sources: Vec<Arc<dyn IssueSourceProvider>>,
    step_handlers: Vec<Arc<dyn WorkflowStepHandler>>,
}

impl RemoteModuleProxy {
    pub(super) fn new(native: Arc<NativeModule>) -> Result<Self, String> {
        let registration = checked_registration(
            native.registration(),
            native.package().manifest(),
            native.selected(),
        )?;
        let issue_sources = issues::prepare(&native, &registration.issue_sources)?;
        let step_handlers = steps::prepare(&native, &registration.step_types)?;
        Ok(Self {
            native,
            registration,
            issue_sources,
            step_handlers,
        })
    }
}

fn checked_registration(
    result: &Value,
    manifest: &ModuleManifest,
    selected: &Offer,
) -> Result<Registration, String> {
    let registration = Registration::deserialize(result)
        .map_err(|_| "Invalid contribution descriptors in module.init.".to_owned())?;
    registration.check(manifest, selected).map_err(|_| {
        "The handlers returned by module.init do not match module.json or the negotiated features."
            .to_owned()
    })?;

    // Never publish a subset if one of the handlers lacks a host adapter.
    if !registration.agent_providers.is_empty() {
        return Err(
            "This version of Bruk does not support all the requested native handlers.".into(),
        );
    }
    // Serde also accepts positional arrays for structs. Require named
    // fields for descriptors (especially the write flag) and their ports.
    for (index, step) in registration.step_types.iter().enumerate() {
        let raw = &result["step_types"][index];
        let invalid_ports = ["inputs", "outputs"].iter().any(|key| {
            raw[key]
                .as_array()
                .is_some_and(|ports| ports.iter().any(|port| !port.is_object()))
        });
        if !raw.is_object() || invalid_ports || step.validate().is_err() {
            return Err(format!("Invalid step type `{}` in module.init.", step.id));
        }
    }
    Ok(registration)
}

impl Module for RemoteModuleProxy {
    fn manifest(&self) -> ModuleManifest {
        self.native.package().manifest().clone()
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        self.issue_sources.clone()
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        self.step_handlers.clone()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        self.registration
            .settings_pane
            .then(|| Arc::new(RemoteWindow(self.native.clone())) as Arc<dyn ModuleSettingsHandler>)
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        self.registration
            .commands
            .then(|| Arc::new(RemoteWindow(self.native.clone())) as Arc<dyn CommandHandler>)
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        self.registration
            .views
            .then(|| Arc::new(RemoteWindow(self.native.clone())) as Arc<dyn ViewProvider>)
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        self.registration.definitions.clone()
    }
}

impl NativeModule {
    /// Keep the host-selected project binding alive until this reply, cancellation
    /// or deadline. A project ID inside the request is only display context.
    pub(super) fn scoped_request<T: DeserializeOwned>(
        &self,
        ctx: &ModuleContext,
        method: &str,
        mut params: Value,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<T, ModuleError> {
        let _scope = self
            .bind_context(ctx, &mut params, cancel)
            .map_err(module_error)?;
        self.peer()
            .request(method, params, cancel, timeout)
            .map_err(module_error)
    }

    /// Short requests with no caller-provided cancellation token. The host
    /// redacts typed errors just as it does for in-process modules.
    fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, ModuleError> {
        self.peer()
            .request(method, params, &CancelToken::new(), SHORT_TIMEOUT)
            .map_err(module_error)
    }
}

pub(super) fn module_error(error: RpcError) -> ModuleError {
    if error.code == RpcError::cancelled().code {
        return ModuleError::Cancelled;
    }
    error
        .decode()
        .unwrap_or_else(|| ModuleError::other(error.to_string()))
}

struct RemoteWindow(Arc<NativeModule>);

impl ModuleSettingsHandler for RemoteWindow {
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        self.0.request("settings.settings_schema", json!({}))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        self.0
            .request("settings.validate_settings", json!({ "values": values }))
    }

    fn invoke_setting_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        self.0
            .peer()
            .request(
                "settings.invoke_setting_action",
                json!({"action_id": action_id, "values":values}),
                &CancelToken::new(),
                ACTION_TIMEOUT,
            )
            .map_err(module_error)
    }
}

const SHORT_TIMEOUT: Duration = Duration::from_secs(5);
// Calls that contact a remote service or need a Keychain prompt can take longer.
const ACTION_TIMEOUT: Duration = Duration::from_secs(120);

impl CommandHandler for RemoteWindow {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        self.0.scoped_request(
            ctx,
            "command.run_command",
            json!({"request":request}),
            cancel,
            ACTION_TIMEOUT,
        )
    }
}

impl ViewProvider for RemoteWindow {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        self.0.scoped_request(
            ctx,
            "view.render_view",
            json!({"request":request}),
            &CancelToken::new(),
            SHORT_TIMEOUT,
        )
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        self.0.scoped_request(
            ctx,
            "view.on_view_action",
            json!({"request":action}),
            &CancelToken::new(),
            ACTION_TIMEOUT,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{ModuleId, StepTypeId};

    fn manifest() -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.notes"), "Notes", "1.2.0")
            .with_settings_pane()
    }

    #[test]
    fn rejects_malformed_missing_and_undeclared_handlers_without_echoing_the_reply() {
        for result in [
            json!({"settings_pane": "secret-value"}),
            json!({}),
            json!({"settings_pane": true, "commands": true}),
            json!({"settings_pane": true, "step_verifiers": ["missing"]}),
        ] {
            let error = checked_registration(&result, &manifest(), &Offer::default()).unwrap_err();
            assert!(error.contains("module.init"));
            assert!(!error.contains("secret-value"));
        }
    }

    #[test]
    fn window_handlers_are_required_exactly_when_declared() {
        use factory_module_api::{
            CommandId, ViewId, commands::CommandContribution, views::ViewContribution,
        };
        let manifest = manifest()
            .with_command(CommandContribution::new(
                CommandId::from_static("open"),
                "Open",
            ))
            .with_view(ViewContribution::new(
                ViewId::from_static("detail"),
                "Detail",
            ));
        for settings_pane in [false, true] {
            for commands in [false, true] {
                for views in [false, true] {
                    let reply =
                        json!({"settings_pane":settings_pane,"commands": commands,"views":views});
                    assert_eq!(
                        checked_registration(&reply, &manifest, &Offer::default()).is_ok(),
                        settings_pane && commands && views
                    );
                }
            }
        }
    }

    #[test]
    fn issue_sources_must_match_the_manifest_before_loading_qualifiers() {
        use factory_module_api::IssueSourceId;

        let manifest = manifest().with_issue_source(IssueSourceId::from_static("boards"));
        let check = |id: &str| {
            let result = json!({
                "settings_pane": true,
                "issue_sources": [{"id": id, "name": "Boards", "badge": "B",
                                   "work_kinds": ["issue", "pull_request"]}]
            });
            checked_registration(&result, &manifest, &Offer::default())
        };
        assert!(check("other").is_err());
        let source = &check("boards").unwrap().issue_sources[0];
        assert_eq!(source.id.as_str(), "boards");
        assert_eq!(source.work_kinds.len(), 2);
    }

    #[test]
    fn verifies_negotiated_features_before_accepting_any_handler() {
        let manifest = manifest().with_step_type(StepTypeId::from_static("save"));
        let result = json!({
            "settings_pane": true,
            "step_types": [{"id": "save", "title": "Save", "monogram": "S"}],
            "step_verifiers": ["save"]
        });
        let mut selected = Offer::default();
        selected.features.clear();
        let error = checked_registration(&result, &manifest, &selected).unwrap_err();
        assert!(error.contains("negotiated features"));

        let registration = checked_registration(&result, &manifest, &Offer::default()).unwrap();
        assert_eq!(registration.step_verifiers, ["save"]);
    }

    #[test]
    fn validates_step_ids_ports_and_write_flags_before_requesting_forms() {
        let manifest = manifest().with_step_type(StepTypeId::from_static("save"));
        let check = |step: Value| {
            let result = json!({"settings_pane": true, "step_types": [step]});
            checked_registration(&result, &manifest, &Offer::default())
        };
        let mut step = json!({"id": "save", "title": "Save", "monogram": "S"});
        assert!(check(step.clone()).unwrap().step_types[0].writes);
        step["writes"] = json!(false);
        assert!(!check(step.clone()).unwrap().step_types[0].writes);
        for bad in [
            json!({"id": "unknown"}),
            json!({"writes": "no"}),
            json!({"outputs": [["name", "Name"]]}),
            json!({"outputs": [{"id":"output", "label":"Reserved"}]}),
            json!({"inputs": [{"id":"a","label":"A"}, {"id":"a","label":"B"}]}),
        ] {
            let mut invalid = step.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            assert!(check(invalid).is_err());
        }
        assert!(check(json!(["save", "Save", "", "S", [], [], false])).is_err());
    }

    #[test]
    fn settings_and_definitions_must_match_together() {
        let bundle = DefinitionBundle::new().with_skill("notes", "Take notes.");
        let manifest = manifest().with_definitions(bundle.manifest());
        let check = |result: Value| checked_registration(&result, &manifest, &Offer::default());
        assert!(check(json!({"settings_pane": true})).is_err());
        assert!(check(json!({"definitions": bundle})).is_err());
        let result = check(json!({"settings_pane": true, "definitions": bundle})).unwrap();
        assert_eq!(result.definitions, Some(bundle));
    }

    #[test]
    fn preserves_typed_errors_and_cancellation_but_hides_transport_messages() {
        let error = ModuleError::invalid_input("choose a value");
        assert_eq!(module_error(RpcError::typed(&error)), error);
        assert_eq!(module_error(RpcError::cancelled()), ModuleError::Cancelled);
        let error = module_error(RpcError::new(-32603, "secret-value"));
        assert!(!error.to_string().contains("secret-value"));
    }
}
