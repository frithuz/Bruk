//! The built-in provider never accepts an OS account key. Its single destination
//! addresses only Bruk entries under the active database's namespace.
use std::sync::Arc;

use factory_module_api::{Module, ModuleId, ModuleManifest, secret_provider::*};
use secrecy::ExposeSecret;

use crate::{SecretError, SecretStore, StoreStatus, keychain_account_key, valid_id};

pub const KEYCHAIN_MODULE: &str = "bruk.keychain";
pub const KEYCHAIN_STORE: &str = "local";

#[derive(Clone)]
pub struct KeychainModule {
    store: Arc<dyn SecretStore>,
    namespace: String,
}

fn descriptor() -> ProviderDescriptor {
    use Operation::*;
    ProviderDescriptor::new([Stores, Read, Create, Replace, Delete], true)
}

impl Module for KeychainModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(KEYCHAIN_MODULE),
            "Keychain",
            env!("CARGO_PKG_VERSION"),
        )
        .with_secret_provider(descriptor())
    }
    fn secret_provider(&self) -> Option<Arc<dyn SecretProvider>> {
        Some(Arc::new(self.clone()))
    }
}

fn failure(e: SecretError) -> ProviderError {
    if e == SecretError::Locked {
        ProviderError::Locked
    } else {
        ProviderError::Unavailable
    }
}

impl KeychainModule {
    pub fn new(store: Arc<dyn SecretStore>, namespace: String) -> Self {
        Self { store, namespace }
    }
    fn key(&self, store: &str, id: &str) -> Result<String, ProviderError> {
        if store != KEYCHAIN_STORE || !valid_id(id) || !valid_id(&self.namespace) {
            return Err(ProviderError::Denied);
        }
        Ok(keychain_account_key(&self.namespace, id))
    }
    fn put(&self, key: &str, label: &str, value: &str) -> Result<(), ProviderError> {
        self.store
            .set(key, label, &secrecy::SecretString::from(value.to_owned()))
            .map_err(failure)?;
        if !self
            .store
            .get(key)
            .ok()
            .flatten()
            .is_some_and(|s| s.expose_secret() == value)
        {
            return Err(ProviderError::UnknownOutcome);
        }
        Ok(())
    }
}

impl SecretProvider for KeychainModule {
    fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        ctx.check()?;
        Ok(vec![Store {
            id: KEYCHAIN_STORE.into(),
            label: "Keychain".into(),
            search: false,
            operations: descriptor().operations,
            error: match self.store.status() {
                StoreStatus::Available => None,
                StoreStatus::Locked => Some(ProviderError::Locked),
                StoreStatus::Unavailable(_) => Some(ProviderError::Unavailable),
            },
        }])
    }
    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        validate_reads(requests)?;
        requests
            .iter()
            .map(|req| {
                ctx.check()?;
                let key = self.key(store, &req.reference)?;
                let result = self
                    .store
                    .get(&key)
                    .map_err(failure)
                    .and_then(|v| v.ok_or(ProviderError::Missing))
                    .map(|s| s.expose_secret().into());
                Ok(ReadResult {
                    id: req.id.clone(),
                    result,
                })
            })
            .collect()
    }
    fn create(
        &self,
        ctx: &ProviderContext,
        store: &str,
        req: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        ctx.check()?;
        req.validate()?;
        let key = self.key(store, &req.item_key)?;
        if self.store.get(&key).map_err(failure)?.is_some() {
            return Err(ProviderError::Denied);
        }
        self.put(&key, &req.label, req.value.expose())?;
        Ok(Candidate {
            reference: req.item_key.clone(),
            item_id: Some(req.item_key.clone()),
            label: req.label.clone(),
            field: None,
        })
    }
    fn replace(
        &self,
        ctx: &ProviderContext,
        store: &str,
        req: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        ctx.check()?;
        req.validate()?;
        let key = self.key(store, &req.reference)?;
        self.put(&key, "Bruk", req.value.expose())
    }
    fn delete(
        &self,
        ctx: &ProviderContext,
        store: &str,
        req: &DeleteRequest,
    ) -> Result<(), ProviderError> {
        ctx.check()?;
        req.validate()?;
        self.store
            .delete(&self.key(store, &req.item_id)?)
            .map_err(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, MemoryStore, provider_context};
    #[test]
    fn service_is_scoped_to_one_database_and_never_accepts_account_keys() {
        let store = Arc::new(MemoryStore::new());
        let module = KeychainModule::new(store.clone(), "one".into());
        module.manifest().validate().unwrap();
        let provider = module.secret_provider().unwrap();
        let ctx = provider_context(&CancellationToken::new());
        let item = provider
            .create(
                &ctx,
                "local",
                &CreateRequest {
                    operation_id: "new".into(),
                    item_key: "item".into(),
                    label: "Deploy".into(),
                    value: "dev".into(),
                },
            )
            .unwrap();
        assert_eq!(store.label_of("one:item").as_deref(), Some("Deploy"));
        assert_eq!(item.item_id.as_deref(), Some("item"));
        let request = |id: &str| {
            [ReadRequest {
                id: "request".into(),
                reference: id.into(),
            }]
        };
        let other = KeychainModule::new(store.clone(), "two".into());
        assert_eq!(
            other.read(&ctx, "local", &request("item")).unwrap()[0].result,
            Err(ProviderError::Missing)
        );
        for key in ["one:item", "module:sign-in", "audit:key"] {
            assert_eq!(
                provider.read(&ctx, "local", &request(key)),
                Err(ProviderError::Denied)
            );
        }
        provider
            .replace(
                &ctx,
                "local",
                &ReplaceRequest {
                    operation_id: "update".into(),
                    reference: "item".into(),
                    value: "rotated".into(),
                },
            )
            .unwrap();
        assert_eq!(
            provider.read(&ctx, "local", &request("item")).unwrap()[0]
                .result
                .as_ref()
                .unwrap()
                .expose(),
            "rotated"
        );
        store.set_status(StoreStatus::Locked);
        assert_eq!(
            provider.stores(&ctx).unwrap()[0].error,
            Some(ProviderError::Locked)
        );
        store.set_status(StoreStatus::Available);
        provider
            .delete(
                &ctx,
                "local",
                &DeleteRequest {
                    operation_id: "remove".into(),
                    item_id: "item".into(),
                },
            )
            .unwrap();
        assert!(store.is_empty());
    }
}
