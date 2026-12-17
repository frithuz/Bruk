//! Secret handlers belong to one live registration. Do not hold a host,
//! database or registry lock while asking the module about a destination.
use super::*;
use factory_module_api::secret_provider::*;
use factory_secrets::ProviderRegistry;

#[derive(Default)]
pub(super) struct Registry {
    entries: Mutex<BTreeMap<String, Handle>>,
    generation: AtomicU64,
    retired: AtomicBool,
}

#[derive(Clone)]
struct Handle {
    name: String,
    descriptor: ProviderDescriptor,
    handler: Weak<dyn SecretProvider>,
    gate: Arc<Gate>,
    redactors: Arc<ActiveRedactors>,
    retired: CancelToken,
}

pub(super) fn collect(entry: &ModuleEntry) -> Result<Option<Arc<dyn SecretProvider>>, ModuleError> {
    let handler = guard("registering a secret provider", || {
        entry.module.secret_provider()
    })?;
    if handler.is_some() != entry.manifest.contributions.secret_provider.is_some() {
        return Err(ModuleError::InvalidManifest {
            message: "The secret provider handler must match the manifest.".into(),
        });
    }
    Ok(handler)
}

impl ModuleHost {
    pub fn secret_providers(&self) -> Arc<dyn ProviderRegistry> {
        self.secret_providers.clone()
    }
    pub(crate) fn stop_secret_providers(&self) {
        self.secret_providers.stop();
    }
    pub(crate) fn secret_accounts_changed(&self, module: &str) {
        if self.secret_providers.changed(module) {
            self.shared.notifications.secret_providers_changed();
        }
    }
    /// Local removal must also revoke selections in scopes outside the current project.
    pub fn forget_secret(&self, reference: &str) -> Result<(), HostError> {
        self.shared.settings.forget_deleted_secret(reference)?;
        Ok(())
    }
    pub fn secret_recipients(&self, reference: &str) -> Vec<String> {
        self.shared
            .settings
            .secret_recipients(reference)
            .unwrap_or_else(|_| vec!["Could not check module selections".to_owned()])
    }
}

impl Registry {
    pub(super) fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }
    pub(super) fn register(
        &self,
        entry: &ModuleEntry,
        provider: &Arc<dyn SecretProvider>,
        redactors: Arc<ActiveRedactors>,
    ) {
        let mut entries = lock(&self.entries);
        if self.is_retired() {
            return;
        }
        let handle = Handle {
            name: entry.manifest.name.clone(),
            descriptor: entry
                .manifest
                .contributions
                .secret_provider
                .clone()
                .expect("checked declaration"),
            handler: Arc::downgrade(provider),
            gate: entry.ctx.gate.clone(),
            redactors,
            retired: CancelToken::new(),
        };
        let old = entries.insert(entry.manifest.id.to_string(), handle);
        self.generation.fetch_add(1, Ordering::Release);
        drop(entries);
        if let Some(old) = old {
            old.retired.cancel();
        }
    }
    fn changed(&self, module: &str) -> bool {
        let mut entries = lock(&self.entries);
        let Some(handle) = entries.get_mut(module) else {
            return false;
        };
        let previous = std::mem::take(&mut handle.retired);
        self.generation.fetch_add(1, Ordering::Release);
        drop(entries);
        previous.cancel();
        true
    }
    pub(super) fn withdraw(&self, module: &str) -> bool {
        let removed = lock(&self.entries).remove(module);
        if let Some(handle) = removed {
            self.generation.fetch_add(1, Ordering::Release);
            handle.retired.cancel();
            true
        } else {
            false
        }
    }
    fn stop(&self) {
        self.retired.store(true, Ordering::Release);
        let entries = std::mem::take(&mut *lock(&self.entries));
        self.generation.fetch_add(1, Ordering::Release);
        for handle in entries.into_values() {
            handle.retired.cancel();
        }
    }
}

impl ProviderRegistry for Registry {
    fn providers(&self) -> Vec<(String, String)> {
        let entries = lock(&self.entries).clone();
        entries
            .into_iter()
            .filter(|(_, h)| h.active().is_ok())
            .map(|(id, h)| (id, h.name))
            .collect()
    }
    fn provider(&self, module: &str) -> Option<Arc<dyn SecretProvider>> {
        let handle = lock(&self.entries).get(module)?.clone();
        handle.active().ok()?;
        Some(Arc::new(handle))
    }
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

impl Handle {
    fn active(&self) -> Result<(), ProviderError> {
        if self.retired.is_cancelled() || self.handler.strong_count() == 0 {
            return Err(ProviderError::Unavailable);
        }
        self.gate.active().map_err(|_| ProviderError::Denied)
    }
    // Every operation rechecks the live destination before any value crosses
    // the boundary. Discovery alone needs no reference or value.
    fn run<T>(
        &self,
        ctx: &ProviderContext,
        operation: Operation,
        store: Option<&str>,
        call: impl FnOnce(
            &dyn SecretProvider,
            &ProviderContext,
            Option<&Store>,
        ) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        ctx.check()?;
        self.active()?;
        if !self.descriptor.operations.contains(&operation) {
            return Err(ProviderError::Unsupported);
        }
        let handler = self.handler.upgrade().ok_or(ProviderError::Unavailable)?;
        let cancel = CancelToken::new();
        let retire = cancel.clone();
        let _retired = self.retired.on_cancel(move || retire.cancel());
        let forward = cancel.clone();
        let _cancel = ctx.cancel.on_cancel(move || forward.cancel());
        let local = ProviderContext::new(cancel, ctx.deadline);
        let destination = if let Some(id) = store {
            let stores = self.stores(&local)?;
            let destination = stores
                .into_iter()
                .find(|s| s.id == id)
                .ok_or(ProviderError::Unavailable)?;
            if let Some(problem) = destination.error {
                return Err(problem);
            }
            if !destination.supports(operation) {
                return Err(ProviderError::Unsupported);
            }
            Some(destination)
        } else {
            None
        };
        self.active()?;
        local.check()?;
        let writing = matches!(
            operation,
            Operation::Create | Operation::Replace | Operation::Delete
        );
        let result = guard("calling a secret provider", || {
            call(handler.as_ref(), &local, destination.as_ref())
        })
        .unwrap_or(Err(if writing {
            ProviderError::UnknownOutcome
        } else {
            ProviderError::Invalid
        }));
        if let Err(e) = self.active().and_then(|_| local.check()) {
            return Err(if writing {
                ProviderError::UnknownOutcome
            } else {
                e
            });
        }
        match result {
            Err(ProviderError::Timeout | ProviderError::Cancelled | ProviderError::Invalid)
                if writing =>
            {
                Err(ProviderError::UnknownOutcome)
            }
            result => result,
        }
    }
    fn remember(&self, value: &factory_module_api::secret::SecretString) {
        self.redactors.module_values.add(
            "provider",
            &secrecy::SecretString::from(value.expose().to_owned()),
        );
    }
}

impl SecretProvider for Handle {
    fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        self.run(ctx, Operation::Stores, None, |provider, ctx, _| {
            let stores = provider.stores(ctx)?;
            self.descriptor.validate_stores(&stores)?;
            Ok(stores)
        })
    }
    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        validate_reads(requests)?;
        self.run(ctx, Operation::Read, Some(store), |provider, ctx, _| {
            let results = provider.read(ctx, store, requests)?;
            validate_results(requests, &results)?;
            for result in &results {
                if let Ok(value) = &result.result {
                    self.remember(value);
                }
            }
            Ok(results)
        })
    }
    fn find(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &FindRequest,
    ) -> Result<FindPage, ProviderError> {
        request.validate()?;
        self.run(ctx, Operation::Find, Some(store), |provider, ctx, dest| {
            if !request.exact && !dest.is_some_and(|s| s.search) {
                return Err(ProviderError::Unsupported);
            }
            let page = provider.find(ctx, store, request)?;
            page.validate(request, self.descriptor.stable_item_ids)?;
            Ok(page)
        })
    }
    fn create(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        request.validate()?;
        self.run(ctx, Operation::Create, Some(store), |provider, ctx, _| {
            self.remember(&request.value);
            let item = provider.create(ctx, store, request)?;
            item.validate(self.descriptor.stable_item_ids)?;
            Ok(item)
        })
    }
    fn replace(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        self.run(ctx, Operation::Replace, Some(store), |provider, ctx, _| {
            self.remember(&request.value);
            provider.replace(ctx, store, request)
        })
    }
    fn delete(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &DeleteRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        self.run(ctx, Operation::Delete, Some(store), |provider, ctx, _| {
            provider.delete(ctx, store, request)
        })
    }
    fn status(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        request.validate()?;
        self.run(ctx, Operation::Status, Some(store), |provider, ctx, _| {
            let status = provider.status(ctx, store, request)?;
            status.validate(request, self.descriptor.stable_item_ids)?;
            Ok(status)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::Capability;
    use std::time::Instant;

    const MODULE: &str = "test.vault";

    #[derive(Default, Clone)]
    struct Vault {
        ctx: Arc<Mutex<Option<ModuleContext>>>,
        reads: Arc<AtomicUsize>,
        writes: Arc<AtomicUsize>,
        reading: CancelToken,
        resume: CancelToken,
    }

    impl Module for Vault {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static(MODULE), "Vault", "1")
                .with_capability(Capability::Secrets)
                .with_secret_provider(ProviderDescriptor::new(
                    [Operation::Stores, Operation::Read, Operation::Create],
                    false,
                ))
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.ctx) = Some(ctx.clone());
            Ok(())
        }
        fn secret_provider(&self) -> Option<Arc<dyn SecretProvider>> {
            Some(Arc::new(self.clone()))
        }
    }
    impl SecretProvider for Vault {
        fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
            assert_eq!(ctx.interaction, Interaction::NonInteractive);
            Ok(vec![Store {
                id: "work".into(),
                label: "Work".into(),
                operations: [Operation::Read].into(),
                search: false,
                error: None,
            }])
        }
        fn read(
            &self,
            _: &ProviderContext,
            _: &str,
            requests: &[ReadRequest],
        ) -> Result<Vec<ReadResult>, ProviderError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if requests.iter().any(|req| req.reference == "wait") {
                self.reading.cancel();
                assert!(self.resume.wait_timeout(Duration::from_secs(5)));
            }
            Ok(requests
                .iter()
                .map(|req| ReadResult {
                    id: req.id.clone(),
                    result: Ok("dev".into()),
                })
                .collect())
        }
        fn create(
            &self,
            _: &ProviderContext,
            _: &str,
            _: &CreateRequest,
        ) -> Result<Candidate, ProviderError> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            Err(ProviderError::UnknownOutcome)
        }
    }
    fn context() -> ProviderContext {
        ProviderContext::new(CancelToken::new(), Instant::now() + Duration::from_secs(3))
    }
    #[test]
    fn handlers_are_scoped_to_registration_account_and_profile() {
        let temp = tempfile::tempdir().unwrap();
        let vault = Arc::new(Vault::default());
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(temp.path()),
            vec![vault.clone()],
        ));
        let registry = host.secret_providers();
        let service = registry.provider(MODULE).unwrap();
        assert_eq!(registry.providers(), [(MODULE.into(), "Vault".into())]);
        assert_eq!(service.stores(&context()).unwrap().len(), 1);
        assert_eq!(vault.reads.load(Ordering::Relaxed), 0);
        let batch = [ReadRequest {
            id: "one".into(),
            reference: "opaque".into(),
        }];
        assert!(service.read(&context(), "other", &batch).is_err());
        assert_eq!(vault.reads.load(Ordering::Relaxed), 0);
        service.read(&context(), "work", &batch).unwrap();
        assert!(!host.shared.redactors.redact("dev").contains("dev"));
        assert_eq!(host.shared.redactors.redact("development"), "development");
        let write = CreateRequest {
            operation_id: "op".into(),
            item_key: "new".into(),
            label: "One".into(),
            value: "k".into(),
        };
        assert_eq!(
            service.create(&context(), "work", &write),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(vault.writes.load(Ordering::Relaxed), 0);
        let gen_before = registry.generation();
        host.secret_accounts_changed(MODULE);
        assert!(registry.generation() > gen_before);
        assert_eq!(service.stores(&context()), Err(ProviderError::Unavailable));
        let changed = registry.provider(MODULE).unwrap();
        host.set_module_enabled(MODULE, false).unwrap();
        assert!(registry.providers().is_empty());
        host.set_module_enabled(MODULE, true).unwrap();
        assert_eq!(changed.stores(&context()), Err(ProviderError::Unavailable));
        let next = registry.provider(MODULE).unwrap();
        let slot = crate::ModuleHostSlot::running(host.clone());
        slot.begin_start();
        assert!(registry.providers().is_empty());
        assert_eq!(next.stores(&context()), Err(ProviderError::Unavailable));
        host.shutdown();
        assert!(registry.providers().is_empty());
    }

    #[test]
    fn private_login_access_cannot_reenter_the_picker() {
        struct Picks;
        impl PickedSecrets for Picks {
            fn resolve(&self, _: &str) -> Result<Option<secrecy::SecretString>, String> {
                panic!("provider called the picker")
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let module = Arc::new(Vault::default());
        let host = ModuleHost::start(
            ModuleHostConfig::new(temp.path()).with_picked_secrets(Arc::new(Picks)),
            vec![module.clone()],
        );
        let ctx = lock(&module.ctx).clone().unwrap();
        host.set_picked_secret(
            ctx.module_id(),
            SettingsScope::Global,
            "key",
            Some("picked"),
        )
        .unwrap();
        ctx.secrets().set("login", "Login", &"abc".into()).unwrap();
        assert_eq!(ctx.secrets().get("login").unwrap().unwrap().expose(), "abc");
        assert!(ctx.secrets().get_picked("picked").is_err());
        ctx.secrets().delete("login").unwrap();
    }

    #[test]
    fn mismatches_and_reserved_ids_cannot_register() {
        struct Invalid(&'static str);
        impl Module for Invalid {
            fn manifest(&self) -> ModuleManifest {
                let mut declaration = Vault::default().manifest();
                declaration.id = ModuleId::from_static(self.0);
                declaration
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let host = ModuleHost::start_with_keychain(
            ModuleHostConfig::new(temp.path()),
            vec![
                Arc::new(Invalid(MODULE)),
                Arc::new(Invalid(factory_secrets::KEYCHAIN_MODULE)),
            ],
        );
        assert_eq!(host.failures().len(), 2);
        let registry = host.secret_providers();
        assert!(registry.provider(MODULE).is_none());
        assert!(
            registry
                .provider(factory_secrets::KEYCHAIN_MODULE)
                .is_some()
        );
    }

    #[test]
    fn only_a_current_grant_can_release_a_value_from_a_blocked_provider() {
        use factory_secrets::{
            EnvScope, Exposure, SecretBinding, SecretKind, SecretOrigin, SecretRecord,
            SecretResolver, SecretsMetadataSnapshot, Sharing,
        };
        struct Consumer(&'static str);
        impl Module for Consumer {
            fn manifest(&self) -> ModuleManifest {
                ModuleManifest::new(ModuleId::from_static(self.0), "Reader", "1")
                    .with_capability(Capability::Secrets)
            }
        }
        struct Picks(Arc<SecretResolver>);
        impl PickedSecrets for Picks {
            fn resolve(&self, id: &str) -> Result<Option<secrecy::SecretString>, String> {
                self.0
                    .resolve_picked(&id.to_owned(), &CancelToken::new())
                    .map_err(|_| "Not available".into())
            }
        }
        let mut record = SecretRecord::new_keychain(
            "DEPLOY_TOKEN",
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                exposure: Exposure::AgentAndSteps,
            },
            0,
        );
        record.binding = SecretBinding {
            module: MODULE.into(),
            store: "work".into(),
            reference: "wait".into(),
            item_id: Some("service".into()),
            store_label: "Work".into(),
            item_label: "Deployment".into(),
            origin: SecretOrigin::Linked,
        };
        let id = record.id.clone();
        let resolver = Arc::new(SecretResolver::new(
            Arc::new(MemoryStore::new()),
            SecretsMetadataSnapshot {
                db_instance_id: "profile".into(),
                records: vec![record],
                ..Default::default()
            },
        ));
        let temp = tempfile::tempdir().unwrap();
        let vault = Arc::new(Vault::default());
        let host = ModuleHost::start(
            ModuleHostConfig::new(temp.path())
                .with_settings(Arc::new(SqliteSettings::open_in_memory().unwrap()))
                .with_picked_secrets(Arc::new(Picks(resolver.clone()))),
            vec![
                vault.clone(),
                Arc::new(Consumer("first")),
                Arc::new(Consumer("other")),
            ],
        );
        resolver.set_registry(host.secret_providers());
        let first = host.entry("first").unwrap();
        let grant = |value: Option<&str>| {
            host.set_picked_secret(
                &first.manifest.id,
                SettingsScope::Project(7),
                "token",
                value,
            )
            .unwrap()
        };
        grant(Some(&id));
        let scoped = first.ctx.for_project(Some(7));
        assert!(scoped.secrets().get_picked("forged").is_err());
        assert!(first.ctx.secrets().get_picked(&id).is_err());
        assert!(
            first
                .ctx
                .for_project(Some(8))
                .secrets()
                .get_picked(&id)
                .is_err()
        );
        assert!(
            host.entry("other")
                .unwrap()
                .ctx
                .for_project(Some(7))
                .secrets()
                .get_picked(&id)
                .is_err()
        );
        assert_eq!(vault.reads.load(Ordering::Relaxed), 0);
        thread::scope(|scope| {
            let pending = scope.spawn(|| scoped.secrets().get_picked(&id));
            assert!(vault.reading.wait_timeout(Duration::from_secs(5)));
            grant(Some("replacement"));
            vault.resume.cancel();
            assert!(matches!(
                pending.join().unwrap(),
                Err(ModuleError::Denied { .. })
            ));
        });
        assert_eq!(vault.reads.load(Ordering::Relaxed), 1);
        grant(Some(&id));
        assert_eq!(
            scoped.secrets().get_picked(&id).unwrap().unwrap().expose(),
            "dev"
        );
        assert_eq!(host.secret_recipients(&id), ["first"]);
        host.forget_secret(&id).unwrap();
        assert!(scoped.secrets().get_picked(&id).is_err());
        assert_eq!(vault.reads.load(Ordering::Relaxed), 2);
    }
}
