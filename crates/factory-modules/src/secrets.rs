//! Secrets modules keep (an API key typed into a sign-in form, say), in the secret store Bruk keeps
//! its own in: the Keychain, or memory in tests.
//!
//! Each module's secrets are Keychain items of Bruk's service, under the account
//! `<namespace>:module:<module id>:<name>`. The namespace is the Bruk database's instance id, as for
//! Bruk's own secrets, so two Bruk folders on one Mac keep theirs apart. Every value a module keeps
//! or reads is removed from what it logs and reports from then on.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use factory_module_api::{
    ModuleError, ModuleId,
    secret::SecretString,
    services::{SecretsService, check_secret_name},
};
use factory_secrets::{SecretRedactor, SecretStore};
use secrecy::ExposeSecret;

use crate::{
    lock,
    log::{ActiveRedactors, RedactorLease},
};

/// [`SecretsService`] for one module.
pub(crate) struct HostSecretsService {
    module_id: ModuleId,
    store: Arc<dyn SecretStore>,
    namespace: String,
    redactors: Arc<ActiveRedactors>,
    /// Keeps each value the module has kept or read in the redactors, by name.
    redacted: Mutex<BTreeMap<String, RedactorLease>>,
}

impl HostSecretsService {
    pub(crate) fn new(
        module_id: ModuleId,
        store: Arc<dyn SecretStore>,
        namespace: impl Into<String>,
        redactors: Arc<ActiveRedactors>,
    ) -> Self {
        Self {
            module_id,
            store,
            namespace: namespace.into(),
            redactors,
            redacted: Mutex::default(),
        }
    }

    /// The Keychain account the secret called `name` is kept under.
    pub(crate) fn account(&self, name: &str) -> String {
        format!("{}:module:{}:{name}", self.namespace, self.module_id)
    }

    fn redact(&self, name: &str, value: &str) {
        let lease = self
            .redactors
            .register(Arc::new(SecretRedactor::from_raw_pairs([(
                format!("{}:{name}", self.module_id),
                value.to_owned(),
            )])));
        lock(&self.redacted).insert(name.to_owned(), lease);
    }

    fn failed(&self, doing: &str, name: &str, err: impl std::fmt::Display) -> ModuleError {
        log::warn!(
            target: "bruk::modules",
            "module={} secret={name} {doing}_failed error={err}",
            self.module_id
        );
        ModuleError::other(format!(
            "Bruk couldn't {doing} the secret in the Keychain: {err}"
        ))
    }
}

impl SecretsService for HostSecretsService {
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError> {
        check_secret_name(name)?;
        let value = self
            .store
            .get(&self.account(name))
            .map_err(|err| self.failed("read", name, err))?;
        Ok(value.map(|value| {
            let value = value.expose_secret();
            self.redact(name, value);
            SecretString::new(value)
        }))
    }

    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        // Redacted before it reaches the Keychain, so nothing logged meanwhile shows it.
        self.redact(name, value.expose());
        let label = match label.trim() {
            "" => format!("Bruk: {name} ({})", self.module_id),
            label => format!("Bruk: {label}"),
        };
        self.store
            .set(
                &self.account(name),
                &label,
                &secrecy::SecretString::from(value.expose().to_owned()),
            )
            .map_err(|err| self.failed("keep", name, err))
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        self.store
            .delete(&self.account(name))
            .map_err(|err| self.failed("delete", name, err))
    }
}

#[cfg(test)]
mod tests {
    use factory_secrets::MemoryStore;

    use super::*;

    const KEY: &str = "sk-ant-api03-0123456789abcdef";

    fn service(module: &'static str, store: &Arc<MemoryStore>) -> HostSecretsService {
        HostSecretsService::new(
            ModuleId::from_static(module),
            store.clone(),
            "db-1",
            ActiveRedactors::new(),
        )
    }

    #[test]
    fn each_module_keeps_its_own_secrets_under_the_databases_namespace() {
        let store = Arc::new(MemoryStore::new());
        let claude = service("bruk.claude", &store);
        let codex = service("bruk.codex", &store);
        claude
            .set("api-key", "Claude API key", &SecretString::new(KEY))
            .unwrap();
        assert_eq!(claude.account("api-key"), "db-1:module:bruk.claude:api-key");
        assert_eq!(
            store.label_of("db-1:module:bruk.claude:api-key").as_deref(),
            Some("Bruk: Claude API key")
        );
        assert_eq!(
            store
                .get("db-1:module:bruk.claude:api-key")
                .unwrap()
                .map(|value| value.expose_secret().to_owned())
                .as_deref(),
            Some(KEY)
        );
        assert_eq!(claude.get("api-key").unwrap(), Some(SecretString::new(KEY)));
        assert_eq!(codex.get("api-key").unwrap(), None);
        assert!(claude.get("../other").is_err());

        claude.delete("api-key").unwrap();
        claude.delete("api-key").unwrap();
        assert_eq!(claude.get("api-key").unwrap(), None);
    }

    #[test]
    fn kept_and_read_values_are_redacted() {
        let store = Arc::new(MemoryStore::new());
        let redactors = ActiveRedactors::new();
        let kept = HostSecretsService::new(
            ModuleId::from_static("bruk.claude"),
            store.clone(),
            "db-1",
            redactors.clone(),
        );
        kept.set("api-key", "", &SecretString::new(KEY)).unwrap();
        assert!(!redactors.redact(&format!("key={KEY}")).contains(KEY));

        // A later host reads it back, and redacts it from then on.
        let redactors = ActiveRedactors::new();
        let read = HostSecretsService::new(
            ModuleId::from_static("bruk.claude"),
            store,
            "db-1",
            redactors.clone(),
        );
        assert!(redactors.redact(KEY).contains(KEY));
        read.get("api-key").unwrap();
        assert!(!redactors.redact(&format!("key={KEY}")).contains(KEY));
    }

    #[test]
    fn a_store_that_fails_says_so() {
        let store = Arc::new(MemoryStore::new());
        store.set_status(factory_secrets::StoreStatus::Locked);
        let err = service("bruk.claude", &store).get("api-key").unwrap_err();
        assert!(err.to_string().contains("Keychain"), "{err}");
    }
}
