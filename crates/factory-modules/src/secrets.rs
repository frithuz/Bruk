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
    services::{SecretsService, SettingsScope, check_secret_name},
};
use factory_secrets::{HandledSecrets, SecretRedactor, SecretStore};
use secrecy::ExposeSecret;

use crate::{
    lock,
    log::{ActiveRedactors, RedactorLease},
    settings::SettingsBackend,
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

#[derive(Default)]
struct Redactions {
    owned: BTreeMap<String, RedactorLease>,
    // A module may still report the old value after someone rotates a picked secret.
    picked: HandledSecrets,
    picked_lease: Option<RedactorLease>,
}

/// [`SecretsService`] for one module. Scoped copies share redaction for the module's lifetime.
#[derive(Clone)]
pub(crate) struct HostSecretsService {
    module_id: ModuleId,
    store: Arc<dyn SecretStore>,
    namespace: String,
    redactors: Arc<ActiveRedactors>,
    /// Where secrets picked from Bruk's are read; `None` where Bruk has no secrets to pick from.
    picked: Option<Arc<dyn PickedSecrets>>,
    bindings: Option<(Arc<dyn SettingsBackend>, SettingsScope)>,
    redacted: Arc<Mutex<Redactions>>,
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
            bindings: None,
            redacted: Arc::default(),
        }
    }

    pub(crate) fn with_picked(mut self, picked: Option<Arc<dyn PickedSecrets>>) -> Self {
        self.picked = picked;
        self
    }

    pub(crate) fn with_bindings(
        mut self,
        settings: Arc<dyn SettingsBackend>,
        scope: SettingsScope,
    ) -> Self {
        self.bindings = Some((settings, scope));
        self
    }

    fn check_pick(&self, reference: &str) -> Result<&dyn SettingsBackend, ModuleError> {
        if let Some((settings, scope)) = &self.bindings
            && matches!(
                settings.permits_secret(&self.module_id, *scope, reference),
                Ok(true)
            )
        {
            return Ok(settings.as_ref());
        }
        Err(ModuleError::denied(
            "Pick the secret again for this module in Bruk.",
        ))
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
        lock(&self.redacted).owned.insert(name.to_owned(), lease);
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
            "Bruk couldn't {doing} the secret in the Keychain ({kind})."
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
        if reference.trim().is_empty() {
            return Err(ModuleError::invalid_input(
                "Pick a secret for this module in Bruk.",
            ));
        }
        let settings = self.check_pick(reference)?;
        let Some(picked) = &self.picked else {
            return Err(ModuleError::unsupported(
                "reading secrets picked from Bruk's before Bruk's secrets have loaded",
            ));
        };
        let value = picked.resolve(reference).map_err(|_| {
            log::warn!(
                target: "bruk::modules",
                "picked_secret.read_failed module={}",
                self.module_id
            );
            ModuleError::other(
                "Bruk couldn't read the picked secret. Check access in Settings › Secrets.",
            )
        })?;
        let Some(value) = value else {
            settings.forget_deleted_secret(reference).map_err(|_| {
                ModuleError::denied(
                    "Bruk couldn't remove the old selection. Pick the secret again.",
                )
            })?;
            log::warn!(target: "bruk::secrets", "picked_secret.missing module={}", self.module_id);
            return Ok(None);
        };
        // A Keychain prompt or secret manager may have blocked while the user replaced the pick.
        self.check_pick(reference)?;
        let mut redacted = lock(&self.redacted);
        redacted.picked.add("picked", &value);
        redacted.picked_lease = Some(self.redactors.register(redacted.picked.redactor()));
        Ok(Some(SecretString::new(value.expose_secret())))
    }
}

#[cfg(test)]
mod tests {
    use factory_secrets::MemoryStore;

    use super::*;
    use crate::settings::{MemorySettings, SqliteSettings};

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

    struct Picks(Mutex<Option<String>>);

    impl PickedSecrets for Picks {
        fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
            match reference {
                "id-1" => Ok(lock(&self.0).clone().map(secrecy::SecretString::from)),
                "id-2" => Err(format!("Vault error with {KEY}")),
                _ => panic!("denied references must never reach the resolver"),
            }
        }
    }

    #[test]
    fn absent_or_unreadable_picks_are_denied_before_resolution() {
        let app = service("acme.pane", &Arc::new(MemoryStore::new()))
            .with_picked(Some(Arc::new(Picks(Mutex::default()))));
        let denied = |app: &HostSecretsService| {
            let err = app.get_picked(KEY).unwrap_err();
            assert!(matches!(err, ModuleError::Denied { .. }));
            assert!(err.to_string().contains("again") && !err.to_string().contains(KEY));
        };
        denied(&app);
        let settings = Arc::new(SqliteSettings::open_in_memory().unwrap());
        let app = app.with_bindings(settings.clone(), SettingsScope::Global);
        denied(&app);
        assert!(app.get_picked(" ").is_err());
        settings.close();
        denied(&app);
    }

    #[test]
    fn picked_secrets_stay_redacted_across_rotation_deletion_and_failure() {
        let picks = Arc::new(Picks(Mutex::new(Some(KEY.to_owned()))));
        let app =
            service("acme.pane", &Arc::new(MemoryStore::new())).with_picked(Some(picks.clone()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let settings = Arc::new(SqliteSettings::open(&path).unwrap());
        let scope = SettingsScope::Project(7);
        let project = app.clone().with_bindings(settings.clone(), scope);
        settings
            .set_picked_secret(&app.module_id, scope, "api-key", Some("id-1"))
            .unwrap();
        let without = project.clone().with_picked(None);
        assert!(matches!(
            without.get_picked("id-1"),
            Err(ModuleError::Unsupported { .. })
        ));
        assert!(app.redactors.redact(KEY).contains(KEY));
        assert_eq!(
            project.get_picked("id-1").unwrap(),
            Some(SecretString::new(KEY))
        );
        let rotated = "sk-or-0123456789abcd";
        *lock(&picks.0) = Some(rotated.to_owned());
        assert_eq!(
            project.get_picked("id-1").unwrap(),
            Some(SecretString::new(rotated))
        );
        let bytes = std::fs::read(path).unwrap();
        let db = String::from_utf8_lossy(&bytes);
        assert!(db.contains("id-1"));
        assert!(!db.contains(KEY) && !db.contains(rotated));
        *lock(&picks.0) = None;
        assert_eq!(project.get_picked("id-1").unwrap(), None);
        *lock(&picks.0) = Some(rotated.to_owned());
        assert!(matches!(
            project.get_picked("id-1"),
            Err(ModuleError::Denied { .. })
        ));

        settings
            .set_picked_secret(&app.module_id, scope, "api-key", Some("id-2"))
            .unwrap();
        let logs = crate::log::capture("bruk::modules", || {
            let err = project.get_picked("id-2").unwrap_err();
            assert!(!err.to_string().contains(KEY));
        });
        assert!(!logs.contains(KEY));
        drop(project);
        drop(without);
        let line = app.redactors.redact(&format!("{KEY} {rotated}"));
        assert!(!line.contains(KEY) && !line.contains(rotated));
    }

    #[test]
    fn a_pick_cleared_while_the_manager_was_reading_returns_no_secret() {
        use SettingsScope::Global;
        struct ClearOnResolve(Arc<MemorySettings>, ModuleId);
        impl PickedSecrets for ClearOnResolve {
            fn resolve(&self, _reference: &str) -> Result<Option<secrecy::SecretString>, String> {
                self.0
                    .set_picked_secret(&self.1, Global, "key", None)
                    .unwrap();
                Ok(Some(secrecy::SecretString::from(KEY.to_owned())))
            }
        }
        let settings = Arc::new(MemorySettings::new());
        let app = service("acme.pane", &Arc::new(MemoryStore::new()));
        settings
            .set_picked_secret(&app.module_id, Global, "key", Some("id-1"))
            .unwrap();
        let picks = ClearOnResolve(settings.clone(), app.module_id.clone());
        let app = app
            .with_picked(Some(Arc::new(picks)))
            .with_bindings(settings, Global);
        assert!(matches!(
            app.get_picked("id-1"),
            Err(ModuleError::Denied { .. })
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
