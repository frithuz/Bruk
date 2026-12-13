//! Secrets modules keep (an API key typed into a sign-in form, say), in the secret store Bruk keeps
//! its own in: the Keychain, or memory in tests; and the secrets of Bruk's own that people picked
//! for a module in a secret picker field (Settings › Modules).
//!
//! Each module's secrets are Keychain items of Bruk's service, under the account
//! `<namespace>:module:<module id>:<name>`. The namespace is the Bruk database's instance id, as for
//! Bruk's own secrets, so two Bruk folders on one Mac keep theirs apart. Picked secrets are read
//! through [`PickedSecrets`], which the app gives the host. Every value a module keeps or reads is
//! removed from what it logs and reports from then on.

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

/// Bruk's own secrets (Settings › Secrets), as modules read the ones people picked for them in
/// a secret picker field
/// ([`FieldKind::SecretPicker`](factory_module_api::settings::FieldKind::SecretPicker)). The app
/// implements it over its secret resolver; a reference is a secret's id.
pub trait PickedSecrets: Send + Sync {
    /// The secret `reference` stands for, or `None` when no secret has it any more. Called on
    /// the worker threads Bruk calls modules on; the error says why the value couldn't be read.
    fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String>;
}

/// [`SecretsService`] for one module.
pub(crate) struct HostSecretsService {
    module_id: ModuleId,
    store: Arc<dyn SecretStore>,
    namespace: String,
    redactors: Arc<ActiveRedactors>,
    /// Where secrets picked from Bruk's are read; `None` where Bruk has no secrets to pick from.
    picked: Option<Arc<dyn PickedSecrets>>,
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
            picked: None,
            redacted: Mutex::default(),
        }
    }

    pub(crate) fn with_picked(mut self, picked: Option<Arc<dyn PickedSecrets>>) -> Self {
        self.picked = picked;
        self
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

    fn failed(&self, doing: &str, name: &str, err: factory_secrets::SecretError) -> ModuleError {
        use factory_secrets::SecretError;
        let kind = match err {
            SecretError::Locked => "locked",
            SecretError::Unavailable(_) => "unavailable",
            SecretError::Platform(_) => "platform",
            SecretError::InvalidUtf8 => "invalid_utf8",
        };
        log::warn!(
            target: "bruk::modules",
            "module={} secret={name} {doing}_failed kind={kind}",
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
            .inspect(|_| log::info!(target: "bruk::secrets", "module_secret.kept module={} name={name}", self.module_id))
            .map_err(|err| self.failed("keep", name, err))
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        self.store
            .delete(&self.account(name))
            .inspect(|_| log::info!(target: "bruk::secrets", "module_secret.deleted module={} name={name}", self.module_id))
            .map_err(|err| self.failed("delete", name, err))
    }

    fn get_picked(&self, reference: &str) -> Result<Option<SecretString>, ModuleError> {
        let Some(picked) = &self.picked else {
            return Err(ModuleError::unsupported(
                "reading secrets picked from Bruk's before Bruk's secrets have loaded",
            ));
        };
        if reference.trim().is_empty() {
            return Err(ModuleError::invalid_input("no secret is picked"));
        }
        let value = picked.resolve(reference).map_err(|err| {
            log::warn!(
                target: "bruk::modules",
                "picked_secret.read_failed module={}",
                self.module_id
            );
            ModuleError::other(format!("Bruk couldn't read the picked secret: {err}"))
        })?;
        if value.is_none() {
            log::warn!(target: "bruk::secrets", "picked_secret.missing module={}", self.module_id);
        }
        Ok(value.map(|value| {
            let value = value.expose_secret();
            self.redact(&format!("picked:{reference}"), value);
            SecretString::new(value)
        }))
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

    struct Picks(BTreeMap<String, Result<String, String>>);

    impl PickedSecrets for Picks {
        fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
            match self.0.get(reference) {
                None => Ok(None),
                Some(Ok(value)) => Ok(Some(secrecy::SecretString::from(value.clone()))),
                Some(Err(err)) => Err(err.clone()),
            }
        }
    }

    #[test]
    fn picked_secrets_are_read_through_bruk_and_redacted() {
        let redactors = ActiveRedactors::new();
        let picks = Picks(BTreeMap::from([
            ("id-1".to_owned(), Ok("sk-or-0123456789abcd".to_owned())),
            ("id-2".to_owned(), Err("Vault is locked".to_owned())),
        ]));
        let service = HostSecretsService::new(
            ModuleId::from_static("acme.pane"),
            Arc::new(MemoryStore::new()),
            "db-1",
            redactors.clone(),
        )
        .with_picked(Some(Arc::new(picks)));

        assert!(redactors.redact("sk-or-0123456789abcd").contains("sk-or"));
        assert_eq!(
            service.get_picked("id-1").unwrap(),
            Some(SecretString::new("sk-or-0123456789abcd"))
        );
        assert!(
            !redactors
                .redact("key sk-or-0123456789abcd")
                .contains("sk-or")
        );
        assert_eq!(service.get_picked("gone").unwrap(), None);
        let err = service.get_picked("id-2").unwrap_err();
        assert!(err.to_string().contains("Vault is locked"), "{err}");
        assert!(service.get_picked(" ").is_err());

        let without = service.with_picked(None);
        assert!(matches!(
            without.get_picked("id-1"),
            Err(ModuleError::Unsupported { .. })
        ));
    }

    #[test]
    fn a_store_that_fails_says_so() {
        let store = Arc::new(MemoryStore::new());
        store.set_status(factory_secrets::StoreStatus::Locked);
        let err = service("bruk.claude", &store).get("api-key").unwrap_err();
        assert!(err.to_string().contains("Keychain"), "{err}");
    }
}
