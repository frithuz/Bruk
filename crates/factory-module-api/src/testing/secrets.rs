//! Secrets kept in memory.

use std::{collections::BTreeMap, sync::Mutex};

use super::lock;
use crate::{
    ModuleError,
    secret::SecretString,
    services::{SecretsService, check_secret_name},
};

/// A [`SecretsService`] in memory, for tests. It checks names as Bruk does.
///
/// Secrets picked from Bruk's ([`SecretsService::get_picked`]) are those a test put in place
/// with [`MemorySecretsService::insert_picked`].
#[derive(Debug, Default)]
pub struct MemorySecretsService {
    /// By name: the label and the value.
    values: Mutex<BTreeMap<String, (String, SecretString)>>,
    /// Secrets people picked from Bruk's, by reference.
    picked: Mutex<BTreeMap<String, SecretString>>,
}

impl MemorySecretsService {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value kept as `name`.
    pub fn value(&self, name: &str) -> Option<String> {
        lock(&self.values)
            .get(name)
            .map(|(_, value)| value.expose().to_owned())
    }

    /// The label the secret called `name` was kept with.
    pub fn label(&self, name: &str) -> Option<String> {
        lock(&self.values).get(name).map(|(label, _)| label.clone())
    }

    /// The names of the secrets kept.
    pub fn names(&self) -> Vec<String> {
        lock(&self.values).keys().cloned().collect()
    }

    /// Keeps `value` as `name`, as if the module had kept it earlier.
    pub fn insert(&self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        lock(&self.values).insert(name.clone(), (name, SecretString::new(value)));
    }

    /// Puts a secret of Bruk's in place under `reference`, as if someone had picked it in one of
    /// the module's secret picker fields.
    pub fn insert_picked(&self, reference: impl Into<String>, value: impl Into<String>) {
        lock(&self.picked).insert(reference.into(), SecretString::new(value));
    }

    /// Takes away the secret picked as `reference`, as if it had been deleted from Bruk.
    pub fn remove_picked(&self, reference: &str) {
        lock(&self.picked).remove(reference);
    }
}

impl SecretsService for MemorySecretsService {
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError> {
        check_secret_name(name)?;
        Ok(lock(&self.values).get(name).map(|(_, value)| value.clone()))
    }

    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        lock(&self.values).insert(name.to_owned(), (label.to_owned(), value.clone()));
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        lock(&self.values).remove(name);
        Ok(())
    }

    fn get_picked(&self, reference: &str) -> Result<Option<SecretString>, ModuleError> {
        Ok(lock(&self.picked).get(reference).cloned())
    }
}

#[cfg(test)]
mod tests {
    use crate::{Capability, ModuleError, ModuleId, secret::SecretString, testing::TestHost};

    #[test]
    fn secrets_need_the_capability_and_a_plain_name() {
        let dir = tempfile::tempdir().unwrap();
        let id = ModuleId::from_static("acme.agent");
        let host = TestHost::new(id.clone(), dir.path()).with_capabilities([Capability::Secrets]);
        let ctx = host.context();
        let key = SecretString::new("sk-test-0123456789");
        ctx.secrets().set("api-key", "Agent API key", &key).unwrap();
        assert_eq!(ctx.secrets().get("api-key").unwrap(), Some(key));
        assert_eq!(
            host.secrets().label("api-key").as_deref(),
            Some("Agent API key")
        );
        assert!(matches!(
            ctx.secrets().get("API key"),
            Err(ModuleError::InvalidInput { .. })
        ));
        ctx.secrets().delete("api-key").unwrap();
        ctx.secrets().delete("api-key").unwrap();
        assert_eq!(ctx.secrets().get("api-key").unwrap(), None);

        let without = TestHost::new(id, dir.path()).with_capabilities([Capability::Storage]);
        assert!(matches!(
            without.context().secrets().get("api-key"),
            Err(ModuleError::Denied { .. })
        ));
    }

    #[test]
    fn providers_need_a_handler_and_cannot_read_picked_secrets() {
        use crate::{
            Module, ModuleManifest,
            secret_provider::{Operation, ProviderDescriptor},
        };
        struct MissingHandler;
        impl Module for MissingHandler {
            fn manifest(&self) -> ModuleManifest {
                ModuleManifest::new(ModuleId::from_static("acme.vault"), "Vault", "1")
                    .with_capability(Capability::Secrets)
                    .with_secret_provider(ProviderDescriptor::new(
                        [Operation::Stores, Operation::Read],
                        false,
                    ))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let host = TestHost::for_module(&MissingHandler, dir.path());
        MissingHandler.manifest().validate().unwrap();
        assert!(matches!(
            host.load(&MissingHandler),
            Err(ModuleError::InvalidManifest { .. })
        ));
        host.secrets().insert_picked("ref-1", "consumer");
        let ctx = host.context();
        assert!(matches!(
            ctx.secrets().get_picked("ref-1"),
            Err(ModuleError::Denied { .. })
        ));
        ctx.secrets()
            .set("login", "Login", &SecretString::new("provider"))
            .unwrap();
        assert_eq!(host.secrets().value("login").as_deref(), Some("provider"));
    }

    #[test]
    fn picked_secrets_are_read_by_reference_with_the_capability() {
        let dir = tempfile::tempdir().unwrap();
        let id = ModuleId::from_static("acme.pane");
        let host = TestHost::new(id.clone(), dir.path()).with_capabilities([Capability::Secrets]);
        host.secrets().insert_picked("ref-1", "sk-or-0123456789");
        let ctx = host.context();
        assert_eq!(
            ctx.secrets().get_picked("ref-1").unwrap(),
            Some(SecretString::new("sk-or-0123456789"))
        );
        assert_eq!(ctx.secrets().get_picked("ref-2").unwrap(), None);
        host.secrets().remove_picked("ref-1");
        assert_eq!(ctx.secrets().get_picked("ref-1").unwrap(), None);

        let without = TestHost::new(id, dir.path()).with_capabilities([Capability::Settings]);
        assert!(matches!(
            without.context().secrets().get_picked("ref-1"),
            Err(ModuleError::Denied { .. })
        ));
    }
}
