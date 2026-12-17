//! The secret never enters the pane's settings map. Bind a submission to
//! the live handler, connection, visible action and saved account fields.

use super::*;
use factory_module_api::{secret::SecretString, settings::SettingsItem};

impl ModuleHost {
    pub fn invoke_private_action(
        &self,
        module: &str,
        revision: Option<u64>,
        action_id: &str,
        values: &SettingsMap,
        input: SecretString,
    ) -> Result<SettingActionOutcome, HostError> {
        let pane = self.pane(module)?;
        let current = || {
            self.native_revision(module) == revision
                && !self.is_shut_down()
                && self
                    .pane(module)
                    .is_ok_and(|p| Arc::ptr_eq(&pane.handler, &p.handler))
        };
        if !current() || input.is_empty() || input.expose().len() > 65536 {
            return Err(ModuleError::Cancelled.into());
        }
        let schema = self.module_settings_schema(module)?;
        let matches = || {
            self.module_settings(module)
                .is_ok_and(|saved| schema.resolve(&saved) == *values)
                && current()
        };
        if !schema.items().any(|item| {
            matches!(item, SettingsItem::Action(action)
                if action.id == action_id && action.private_input.is_some()
                && SettingsSchema::is_visible(item, values))
        }) || !matches()
        {
            return Err(ModuleError::Cancelled.into());
        }

        self.shared.redactors.module_values.add(
            "private_action",
            &secrecy::SecretString::from(input.expose().to_owned()),
        );
        // Don't surface the provider's own diagnostics, even when the
        // credential is a single character embedded in an error message.
        let result = guard("running a private action", || {
            pane.handler
                .invoke_private_action(&pane.ctx, action_id, values, input)
        })
        .and_then(|r| r)
        .map_err(|_| {
            HostError::Module(ModuleError::other(
                "Private action failed. Check the account and try again.",
            ))
        });
        self.secret_accounts_changed(module);
        if !matches() {
            return Err(ModuleError::Cancelled.into());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{
        Capability,
        settings::{Field, SettingAction, SettingsSection},
    };
    use serde_json::json;

    #[derive(Clone, Default)]
    struct Login {
        calls: Arc<AtomicUsize>,
        legacy: bool,
    }

    impl Module for Login {
        fn manifest(&self) -> ModuleManifest {
            let manifest = ModuleManifest::new(ModuleId::from_static("test.login"), "Login", "1")
                .with_capability(Capability::Settings)
                .with_settings_pane();
            if self.legacy {
                manifest.with_api_version(factory_module_api::ApiVersion::new(0, 10))
            } else {
                manifest
            }
        }
        fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
            Some(Arc::new(self.clone()))
        }
    }

    impl ModuleSettingsHandler for Login {
        fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
            Ok(SettingsSchema::new().with_section(
                SettingsSection::new("login", "Login")
                    .with_item(
                        Field::new("work", "Use work account", FieldKind::Bool).with_default(false),
                    )
                    .with_item(SettingAction::new("browser", "Open browser"))
                    .with_item(SettingAction::new("submit", "Sign in").with_private_input("Token")),
            ))
        }

        fn invoke_private_action(
            &self,
            _: &ModuleContext,
            action: &str,
            values: &SettingsMap,
            input: SecretString,
        ) -> Result<SettingActionOutcome, ModuleError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(action, "submit");
            assert_eq!(values.len(), 1);
            if input.expose() == "dev" {
                Ok(SettingActionOutcome::RefreshSchema)
            } else {
                Err(ModuleError::other(format!(
                    "credential{}private",
                    input.expose()
                )))
            }
        }
    }

    #[test]
    fn private_input_requires_module_api_0_11() {
        let home = tempfile::tempdir().unwrap();
        let login = Login {
            legacy: true,
            ..Login::default()
        };
        let host = ModuleHost::start(ModuleHostConfig::new(home.path()), vec![Arc::new(login)]);
        let error = host.module_settings_schema("test.login").unwrap_err();
        assert!(error.to_string().contains("API 0.11"), "{error}");
    }

    #[test]
    fn only_the_current_action_can_receive_the_value() {
        let home = tempfile::tempdir().unwrap();
        let login = Login::default();
        let calls = login.calls.clone();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(home.path()),
            vec![Arc::new(login)],
        ));
        let id = "test.login";
        let schema = host.module_settings_schema(id).unwrap();
        assert!(schema.items().any(|item| {
            matches!(item, SettingsItem::Action(a) if a.private_input.as_deref() == Some("Token"))
        }));
        let old = schema.defaults();
        let submit = |action: &str, values: &SettingsMap, value: &str| {
            host.invoke_private_action(id, None, action, values, SecretString::new(value))
        };
        assert!(submit("browser", &old, "dev").is_err());
        assert!(submit("submit", &old, "").is_err());
        assert!(
            host.invoke_private_action(id, Some(1), "submit", &old, "dev".into())
                .is_err()
        );
        let new = [("work".into(), json!(true))].into();
        host.save_module_settings(id, &new).unwrap();
        assert!(submit("submit", &old, "dev").is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            submit("submit", &new, "dev").unwrap(),
            SettingActionOutcome::RefreshSchema
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_ne!(host.shared.redactors.redact("dev"), "dev");
        let error = submit("submit", &new, "321").unwrap_err();
        assert!(!format!("{error:?}").contains("321"));
        assert_eq!(host.module_settings(id).unwrap(), new);
        for token in ["action", "submit", "work", "field"] {
            host.shared
                .redactors
                .module_values
                .add("picked", &token.to_owned().into());
        }
        assert!(submit("submit", &new, "dev").is_ok());
        let slot = crate::ModuleHostSlot::running(host.clone());
        slot.begin_start();
        assert!(!host.is_shut_down());
        assert!(submit("submit", &new, "dev").is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }
}
