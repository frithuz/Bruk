//! Adapt a single, already initialized native connection to the host's Module API.

mod agents;
mod artifacts;
mod issues;
mod steps;

use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use factory_module_api::{
    CancelToken, Module, ModuleContext, ModuleError, ModuleManifest, ModuleSettingsHandler,
    agent::AgentProvider,
    commands::{CommandHandler, CommandOutcome, CommandRequest},
    definitions::DefinitionBundle,
    issues::IssueSourceProvider,
    settings::{FieldProblem, SettingActionOutcome, SettingsMap, SettingsSchema},
    steps::{StepPort, WorkflowStepHandler},
    verification::{Evidence, OperationId},
    views::{ViewAction, ViewActionOutcome, ViewDocument, ViewProvider, ViewRequest},
};
use factory_module_protocol::{Offer, Peer, Registration, RpcError};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::NativeModule;

/// The host owns process startup and shutdown. The default Module lifecycle
/// methods keep registration from repeating either RPC.
pub struct RemoteModuleProxy {
    native: Arc<NativeModule>,
    registration: Registration,
    agent_providers: Vec<Arc<dyn AgentProvider>>,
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
        let agent_providers = agents::prepare(&native, &registration.agent_providers);
        let issue_sources = issues::prepare(&native, &registration)?;
        let step_handlers = steps::prepare(&native, &registration)?;
        Ok(Self {
            native,
            registration,
            agent_providers,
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
    if result
        .get("secret_provider")
        .is_some_and(|decl| !decl.is_object())
    {
        return Err("Invalid secret provider in module.init.".into());
    }
    if result
        .get("artifact_exporter")
        .is_some_and(|decl| !decl.is_object())
    {
        return Err("Invalid artifact exporter in module.init.".into());
    }
    if result
        .get("exporter")
        .is_some_and(|value| !value.is_object())
    {
        return Err("Invalid exporter in module.init.".into());
    }
    let registration = Registration::deserialize(result)
        .map_err(|_| "Invalid contribution descriptors in module.init.".to_owned())?;
    registration.check(manifest, selected).map_err(|_| {
        "The handlers returned by module.init do not match module.json or the negotiated features."
            .to_owned()
    })?;

    agents::check_shapes(result, &registration.agent_providers)?;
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

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        self.agent_providers.clone()
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        self.issue_sources.clone()
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        self.step_handlers.clone()
    }

    fn secret_provider(
        &self,
    ) -> Option<Arc<dyn factory_module_api::secret_provider::SecretProvider>> {
        let descriptor = self.registration.secret_provider.clone()?;
        Some(Arc::new(
            factory_module_protocol::provider::RemoteProvider::new(
                self.native.peer().clone(),
                descriptor,
            ),
        ))
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn factory_module_api::artifact::Exporter>> {
        self.registration.artifact_exporter?;
        Some(Arc::new(RemoteWindow(self.native.clone())))
    }

    fn exporter(&self) -> Option<Arc<dyn factory_module_api::exporter::Exporter>> {
        self.registration.exporter.map(|_| {
            Arc::new(RemoteWindow(self.native.clone()))
                as Arc<dyn factory_module_api::exporter::Exporter>
        })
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

// A missing or unrecognizable reply cannot prove an operation failed. Only
// the handler's typed error or an explicit cancellation settles the call.
fn execution_error(error: RpcError) -> ModuleError {
    if error.code == RpcError::cancelled().code {
        return ModuleError::Cancelled;
    }
    error.decode().unwrap_or(ModuleError::Interrupted)
}

// A lookup is never a scoped execution call. No project, pick context,
// environment lease, log handle or original request crosses the connection.
fn verify(
    peer: &Peer,
    method: &str,
    id: &str,
    operation_id: OperationId,
    outputs: &[StepPort],
    cancel: &CancelToken,
) -> Result<Option<Evidence>, ModuleError> {
    let params = json!({"id":id, "operation_id":operation_id});
    let reply = peer
        .call(method, params, cancel, ACTION_TIMEOUT)
        .map_err(module_error)?;
    factory_module_protocol::decode_evidence(reply, operation_id, outputs).map_err(module_error)
}

/// Keep a borrowed sink on the caller's thread. The peer acknowledges each
/// callback after handoff, and drops the sender on reply, cancellation or
/// disconnect. A sink panic stops this RPC without cancelling sibling calls.
fn with_callback<T: DeserializeOwned + Send + 'static, R: Send>(
    peer: &Peer,
    method: &'static str,
    cancel: &CancelToken,
    sink: impl Fn(T),
    call: impl FnOnce(u64, &CancelToken) -> Result<R, ModuleError> + Send,
) -> Result<R, ModuleError> {
    let stop = CancelToken::new();
    let token = stop.clone();
    let _forward = cancel.on_cancel(move || token.cancel());
    let (send, events) = mpsc::sync_channel(0);
    let callback = peer
        .callbacks()
        .register(method, &stop, move |value| {
            if !value.is_object() {
                return Err(RpcError::invalid());
            }
            let event = serde_json::from_value(value).map_err(|_| RpcError::invalid())?;
            send.send(event).map_err(|_| RpcError::cancelled())?;
            Ok(Value::Null)
        })
        .map_err(module_error)?;
    thread::scope(|scope| {
        let rpc_cancel = &stop;
        let worker = thread::Builder::new()
            .name(format!("native {method}"))
            .spawn_scoped(scope, move || call(callback.id(), rpc_cancel))
            .map_err(|_| ModuleError::other("Could not start a module request worker"))?;
        for event in events {
            if cancel.is_cancelled() {
                break;
            }
            if crate::host::guard("receiving a module callback", || sink(event)).is_err() {
                stop.cancel();
                return Err(ModuleError::Interrupted);
            }
        }
        worker.join().unwrap_or(Err(ModuleError::Interrupted))
    })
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

    fn invoke_private_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
        input: factory_module_api::secret::SecretString,
    ) -> Result<SettingActionOutcome, ModuleError> {
        self.0
            .peer()
            .request(
                "settings.invoke_private_action",
                json!({"action_id":action_id, "values":values, "input":input}),
                &CancelToken::new(),
                ACTION_TIMEOUT,
            )
            .map_err(|_| ModuleError::other("Private action failed"))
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

use factory_module_api::exporter::{Ack, Batch, Destination, Exporter, Link, LogBatch};
impl Exporter for RemoteWindow {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        self.0.request("telemetry.destination", json!({}))
    }
    fn export(&self, _: &ModuleContext, batch: &Batch, cancel: &CancelToken) -> Ack {
        self.0
            .peer()
            .request(
                "telemetry.export",
                json!(batch),
                cancel,
                Duration::from_secs(4),
            )
            .unwrap_or(Ack::Rejected {})
    }
    fn export_logs(
        &self,
        _: &ModuleContext,
        batch: &LogBatch,
        cancel: &CancelToken,
    ) -> Result<Ack, ModuleError> {
        self.0
            .peer()
            .request(
                "telemetry.logs",
                json!(batch),
                cancel,
                Duration::from_secs(4),
            )
            .map_err(execution_error)
    }
    fn flush_logs(&self, cancel: &CancelToken) {
        let _: Result<(), _> = self.0.peer().request(
            "telemetry.flush_logs",
            json!({}),
            cancel,
            Duration::from_millis(200),
        );
    }
    fn shutdown_logs(&self) {
        let _: Result<(), _> = self.0.request("telemetry.shutdown_logs", json!({}));
    }
    fn link(&self, _: &ModuleContext, target: &Link) -> Option<String> {
        self.0
            .request("telemetry.link", json!(target))
            .ok()
            .flatten()
    }
    fn flush(&self, cancel: &CancelToken) {
        let _: Result<(), _> = self.0.peer().request(
            "telemetry.flush",
            json!({}),
            cancel,
            Duration::from_millis(200),
        );
    }
    fn shutdown(&self) {
        let _: Result<(), _> = self.0.request("telemetry.shutdown", json!({}));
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
    fn verification_sends_only_ids_and_checks_the_original_receipt_without_the_sdk() {
        use factory_module_api::verification::Verification;

        let id = OperationId::from_digest([42; 32]);
        let other = OperationId::from_digest([77; 32]);
        let receipt = Evidence::new(id, Verification::NeverExecuted);
        let (read, write) = std::io::pipe().unwrap();
        let peer = Peer::start(read, write, move |_, method, params, _| {
            let name = match method {
                "step.verify" => "save",
                "issues.verify" => "notes",
                _ => return Err(RpcError::unknown()),
            };
            if params != json!({"id": name, "operation_id": id}) {
                return Err(RpcError::invalid());
            }
            Ok(json!(Evidence::new(id, Verification::NeverExecuted)))
        });
        let cancel = CancelToken::new();
        for (method, name) in [("step.verify", "save"), ("issues.verify", "notes")] {
            assert_eq!(
                verify(&peer, method, name, id, &[], &cancel),
                Ok(Some(receipt.clone()))
            );
        }
        peer.close();
        for malformed in [
            json!({"outcome":"NeverExecuted"}),
            json!(Evidence::new(other, Verification::NeverExecuted)),
            json!({"operation_id":id, "outcome":{"Completed":{"output":"partial"}}}),
        ] {
            let (read, write) = std::io::pipe().unwrap();
            let peer = Peer::start(read, write, move |_, _, _, _| Ok(malformed.clone()));
            assert!(verify(&peer, "issues.verify", "notes", id, &[], &cancel).is_err());
            peer.close();
        }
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
