//! Adapt a single, already initialized native connection to the host's Module API.

use std::{sync::Arc, time::Duration};

use factory_module_api::{
    CancelToken, Module, ModuleContext, ModuleError, ModuleManifest, ModuleSettingsHandler,
    definitions::DefinitionBundle,
    settings::{FieldProblem, SettingsMap, SettingsSchema},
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
}

impl RemoteModuleProxy {
    pub(super) fn new(native: Arc<NativeModule>) -> Result<Self, String> {
        let registration = checked_registration(
            native.registration(),
            native.package().manifest(),
            native.selected(),
        )?;
        Ok(Self {
            native,
            registration,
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
    if !registration.agent_providers.is_empty()
        || !registration.issue_sources.is_empty()
        || !registration.step_types.is_empty()
        || registration.commands
        || registration.views
    {
        return Err(
            "This version of Bruk does not support all the requested native handlers.".into(),
        );
    }
    Ok(registration)
}

impl Module for RemoteModuleProxy {
    fn manifest(&self) -> ModuleManifest {
        self.native.package().manifest().clone()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        self.registration.settings_pane.then(|| {
            Arc::new(RemoteSettings(self.native.clone())) as Arc<dyn ModuleSettingsHandler>
        })
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        self.registration.definitions.clone()
    }
}

impl NativeModule {
    /// Short requests with no caller-provided cancellation token. The host
    /// redacts typed errors just as it does for in-process modules.
    fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, ModuleError> {
        self.peer()
            .request(method, params, &CancelToken::new(), Duration::from_secs(5))
            .map_err(module_error)
    }
}

fn module_error(error: RpcError) -> ModuleError {
    if error.code == RpcError::cancelled().code {
        return ModuleError::Cancelled;
    }
    error
        .decode()
        .unwrap_or_else(|| ModuleError::other(error.to_string()))
}

struct RemoteSettings(Arc<NativeModule>);

impl ModuleSettingsHandler for RemoteSettings {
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

        // Even if the verifier was negotiated, the pane cannot be registered
        // on its own until the host can also provide the step handler.
        let error = checked_registration(&result, &manifest, &Offer::default()).unwrap_err();
        assert!(error.contains("does not support"));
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
