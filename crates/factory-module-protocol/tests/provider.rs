use std::{
    io,
    time::{Duration, Instant},
};

use factory_module_api::{CancelToken, ModuleId, ModuleManifest, secret_provider::*};
use factory_module_protocol::{
    Hello, Offer, PROTOCOL, Peer, Registration, RpcError,
    provider::{FEATURE, RemoteProvider},
};
use serde_json::{Value, json};

fn descriptor() -> ProviderDescriptor {
    use Operation::*;
    ProviderDescriptor::new([Stores, Read, Find, Create, Replace, Delete, Status], true)
}

#[test]
fn both_peers_and_the_live_registration_must_agree() {
    let mut hello = Hello {
        protocol: PROTOCOL,
        features: vec![FEATURE.into()],
        required_features: vec![FEATURE.into()],
        manifest: ModuleManifest::new(ModuleId::from_static("test.vault"), "Vault", "1")
            .with_secret_provider(descriptor()),
    };
    let offer = Offer::default();
    let selected = offer.negotiate(&hello).unwrap();
    let mut reg = Registration::default();
    assert!(reg.check(&hello.manifest, &selected).is_err());
    reg.secret_provider = Some(descriptor());
    reg.check(&hello.manifest, &selected).unwrap();
    let mut no_feature = selected.clone();
    no_feature.features.clear();
    assert!(reg.check(&hello.manifest, &no_feature).is_err());
    assert!(no_feature.negotiate(&hello).is_err());
    let mut raw = json!(hello);
    raw["manifest"]["contributions"]["secret_provider"]["operations"] =
        json!(["stores", "read", "read"]);
    assert!(serde_json::from_value::<Hello>(raw.clone()).is_err());
    assert!(
        serde_json::from_value::<Registration>(raw["manifest"]["contributions"].clone()).is_err()
    );
    raw["manifest"]["contributions"]["secret_provider"]["operations"] =
        json!(["stores", {"read": null}]);
    assert!(serde_json::from_value::<Hello>(raw).is_err());
    let old = hello.clone();
    hello.manifest.contributions.secret_provider = Some(ProviderDescriptor::new(
        [Operation::Stores, Operation::Read],
        false,
    ));
    assert!(offer.verify(&old, &hello).is_err());
    assert!(reg.check(&hello.manifest, &selected).is_err());
    hello.features.clear();
    assert!(offer.negotiate(&hello).is_err());
    hello.features.push(FEATURE.into());
    hello.required_features.clear();
    assert!(offer.negotiate(&hello).is_err());
}

fn remote(reply: Result<Value, RpcError>) -> (RemoteProvider, Peer) {
    let (a_in, b_out) = io::pipe().unwrap();
    let (b_in, a_out) = io::pipe().unwrap();
    let b = Peer::start(b_in, b_out, move |_, _, _, _| reply.clone());
    let a = Peer::start(a_in, a_out, |_, _, _, _| Err(RpcError::unknown()));
    (RemoteProvider::new(a, descriptor()), b)
}

fn context() -> ProviderContext {
    ProviderContext::new(CancelToken::new(), Instant::now() + Duration::from_secs(2))
}

#[test]
fn discovery_accepts_unordered_operations_but_rejects_invalid_wire_shapes() {
    let store = json!({"id":"work","label":"Work","operations":["find","read"],"search":true});
    let valid = json!({"result":{"Ok":[store]}});
    let (provider, _peer) = remote(Ok(valid.clone()));
    assert_eq!(provider.stores(&context()).unwrap().len(), 1);
    for (field, value) in [
        ("operations", json!(["find", "read", "read"])),
        ("operations", json!(["find", {"read":null}])),
        ("error", json!({"locked":null})),
    ] {
        let mut raw = valid.clone();
        raw["result"]["Ok"][0][field] = value;
        let (provider, _peer) = remote(Ok(raw));
        assert_eq!(provider.stores(&context()), Err(ProviderError::Invalid));
    }
    for raw in [
        json!({"store":null,"result":{"Ok":[store]}}),
        json!({"operation":null,"result":{"Ok":[]}}),
        json!({"result":{"Err":{"locked":null}}}),
    ] {
        let (provider, _peer) = remote(Ok(raw));
        assert_eq!(provider.stores(&context()), Err(ProviderError::Invalid));
    }
}

#[test]
fn malformed_duplicate_missing_and_oversized_reads_fail_as_a_batch() {
    let reads = ["a", "b"].map(|id| ReadRequest {
        id: id.into(),
        reference: format!("deploy/{id}"),
    });
    let row = |id: &str| json!({"id":id,"result":{"Ok":"dev"}});
    for results in [
        json!([row("a")]),
        json!([row("b"), row("b")]),
        json!([row("a"), row("c")]),
        json!([row("a"),["b",{"Ok":"dev"}]]),
        json!([row("a"),{"id":"b","result":{"Ok":"x".repeat(MAX_VALUE + 1)}}]),
        json!([row("a"),{"id":"b","result":{"Err":"provider detail dev"}}]),
    ] {
        let (provider, _peer) = remote(Ok(json!({"store":"work","result":{"Ok":results}})));
        assert_eq!(
            provider.read(&context(), "work", &reads),
            Err(ProviderError::Invalid)
        );
    }
    let (provider, _peer) = remote(Ok(
        json!({"store":"other","result":{"Ok":[row("a"),row("b")]}}),
    ));
    assert_eq!(
        provider.read(&context(), "work", &reads),
        Err(ProviderError::Invalid)
    );
}

#[test]
fn status_requires_the_original_store_kind_id_and_proof_of_created_identity() {
    let request = StatusRequest {
        kind: MutationKind::Create,
        operation_id: "original".into(),
    };
    let item =
        json!({"item_id":"parent","reference":"parent/field","label":"Login","field":"Token"});
    let valid = json!({"store":"work","operation":request,"result":{"Ok":{"created":item}}});
    let (provider, _peer) = remote(Ok(valid.clone()));
    assert!(matches!(
        provider.status(&context(), "work", &request),
        Ok(MutationStatus::Created(_))
    ));
    for (path, value) in [
        ("/store", json!("elsewhere")),
        ("/operation/kind", json!("delete")),
        ("/operation/operation_id", json!("next")),
        ("/result/Ok", json!("succeeded")),
        ("/result/Ok/created/item_id", Value::Null),
    ] {
        let mut raw = valid.clone();
        *raw.pointer_mut(path).unwrap() = value;
        let (provider, _peer) = remote(Ok(raw));
        assert_eq!(
            provider.status(&context(), "work", &request),
            Err(ProviderError::Invalid)
        );
    }
    for state in [
        MutationStatus::Pending,
        MutationStatus::Failed,
        MutationStatus::Unknown,
    ] {
        let (provider, _peer) = remote(Ok(
            json!({"store":"work","operation":request,"result":{"Ok":state}}),
        ));
        assert_eq!(provider.status(&context(), "work", &request), Ok(state));
    }
}

#[test]
fn a_malformed_or_lost_mutation_reply_never_implies_failure() {
    let request = CreateRequest {
        operation_id: "op".into(),
        item_key: "key".into(),
        label: "New".into(),
        value: "dev".into(),
    };
    for reply in [
        Err(RpcError::disconnected()),
        Err(RpcError::typed(&"raw dev")),
        Ok(json!({"result":"dev"})),
    ] {
        let (provider, _peer) = remote(reply);
        assert_eq!(
            provider.create(&context(), "work", &request),
            Err(ProviderError::UnknownOutcome)
        );
    }
}
