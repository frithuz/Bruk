use super::*;
use factory_module_api::secret_provider::*;
use factory_module_protocol::provider::{FEATURE, RemoteProvider};
use std::time::Instant;

#[derive(Clone)]
struct Vault(ProviderDescriptor);

impl Module for Vault {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.vault"), "Vault", "1")
            .with_secret_provider(self.0.clone())
    }
    fn secret_provider(&self) -> Option<Arc<dyn SecretProvider>> {
        Some(Arc::new(self.clone()))
    }
}

impl SecretProvider for Vault {
    fn stores(&self, _: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        Ok(vec![Store {
            id: "shared".into(),
            label: "Shared".into(),
            operations: self.0.operations.clone(),
            search: false,
            error: None,
        }])
    }
    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        assert_eq!(ctx.interaction, Interaction::NonInteractive);
        assert_eq!(store, "shared");
        Ok(requests
            .iter()
            .rev()
            .map(|r| ReadResult {
                id: r.id.clone(),
                result: if r.reference == "token" {
                    Ok("dev".into())
                } else {
                    Err(ProviderError::Missing)
                },
            })
            .collect())
    }
    fn status(
        &self,
        _: &ProviderContext,
        _: &str,
        _: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        Ok(MutationStatus::Pending)
    }
}

#[test]
fn read_only_writable_and_status_without_find_are_independent() {
    use Operation::*;
    for operations in [
        vec![Stores, Read],
        vec![Stores, Read, Create],
        vec![Stores, Read, Create, Status],
    ] {
        let descriptor = ProviderDescriptor::new(operations, false);
        let (peer, registration) = connect_session(
            Session::new(Vault(descriptor.clone()), &[FEATURE], &[FEATURE]),
            Offer::default(),
            |_, _, _, _| panic!(),
        );
        assert_eq!(registration.secret_provider.as_ref(), Some(&descriptor));
        let remote = RemoteProvider::new(peer.clone(), descriptor.clone());
        let ctx = ProviderContext::new(CancelToken::new(), Instant::now() + WAIT);
        assert_eq!(remote.stores(&ctx).unwrap()[0].id, "shared");
        let reads = ["token", "absent"].map(|r| ReadRequest {
            id: r.into(),
            reference: r.into(),
        });
        let rows = remote.read(&ctx, "shared", &reads).unwrap();
        assert_eq!(rows[0].result, Err(ProviderError::Missing));
        assert_eq!(rows[1].result, Ok("dev".into()));
        let req = StatusRequest {
            operation_id: "operation".into(),
            kind: MutationKind::Create,
        };
        assert_eq!(
            remote.status(&ctx, "shared", &req),
            if descriptor.operations.contains(&Status) {
                Ok(MutationStatus::Pending)
            } else {
                Err(ProviderError::Unsupported)
            }
        );
        for (field, value) in [("value", json!("dev")), ("kind", json!({"create":null}))] {
            let mut params = json!({"interaction":"non_interactive","timeout_ms":100,"store":"shared","request":req});
            params["request"][field] = value;
            assert_eq!(
                peer.call("secret.status", params, &ctx.cancel, WAIT),
                Err(RpcError::invalid())
            );
        }
        for interaction in [json!("interactive"), json!({"non_interactive":null})] {
            assert_eq!(
                peer.call(
                    "secret.stores",
                    json!({"interaction":interaction,"timeout_ms":100}),
                    &ctx.cancel,
                    WAIT
                ),
                Err(RpcError::invalid())
            );
        }
    }
}
