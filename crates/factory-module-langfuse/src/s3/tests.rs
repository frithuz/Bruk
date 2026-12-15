use super::*;
use crate::{Connection, MODULE_ID};
use factory_module_api::{
    HostInfo, HostServices, ModuleId,
    artifact::Exporter,
    services::{HttpRequest, SettingsScope},
    settings::SettingsMap,
    testing::{MemorySecretsService, MemorySettingsStore},
};
use serde_json::json;

fn settings() -> SettingsMap {
    serde_json::from_value(json!({
        "s3_endpoint":"https://archive.test/base", "s3_region":"us-east-1",
        "s3_bucket":"reports", "s3_prefix":"team/plans/", "s3_credential":"bucket-key",
        "s3_enabled":true
    }))
    .unwrap()
}

fn bucket(settings: &SettingsMap) -> Bucket {
    Bucket::parse(settings).unwrap().unwrap()
}

#[test]
fn rejects_ambiguous_addresses_and_binds_every_public_routing_field() {
    let config = settings();
    let destination = bucket(&config).destination();
    assert!(destination.valid());
    assert_eq!(
        destination.endpoint.as_deref(),
        Some("https://archive.test/base/reports/team/plans/")
    );
    for (key, value) in [
        ("s3_endpoint", "http://example.test"),
        ("s3_endpoint", "https://example.test?token=private"),
        ("s3_endpoint", "https://user:pw@example.test"),
        ("s3_prefix", "../private"),
        ("s3_prefix", "/"),
        ("s3_prefix", "test%2fother"),
        ("s3_prefix", "reviews#current"),
        ("s3_bucket", "other/reports"),
        ("s3_bucket", "bad..bucket"),
        ("s3_region", "bad/region"),
        ("s3_credential", "key:secret"),
        ("api_key", "bucket-key"),
    ] {
        let mut invalid = config.clone();
        invalid.insert(key.into(), json!(value));
        assert!(Bucket::parse(&invalid).is_err(), "{key}");
    }
    for (key, value) in [
        ("s3_endpoint", "https://other.test"),
        ("s3_bucket", "other"),
        ("s3_region", "us-west-1"),
        ("s3_prefix", "plans"),
    ] {
        let mut other = config.clone();
        other.insert(key.into(), json!(value));
        assert_ne!(destination.id, bucket(&other).destination().id, "{key}");
    }
}

#[test]
fn trace_configuration_never_activates_the_archive_or_sends_an_s3_pair_as_a_token() {
    let settings = Arc::new(MemorySettingsStore::new());
    let secrets = Arc::new(MemorySecretsService::new());
    let ctx = ModuleContext::new(
        ModuleId::from_static(MODULE_ID),
        HostInfo::new("test"),
        HostServices::unavailable()
            .with_settings(settings.clone())
            .with_secrets(secrets.clone()),
    );
    let mut trace = SettingsMap::from([
        ("project".into(), json!("my-project")),
        ("api_key".into(), json!("trace-key")),
    ]);
    settings.set(SettingsScope::Global, trace.clone());
    let project = Connection::saved(&ctx).unwrap().unwrap();
    assert!(Publisher.destination(&ctx).unwrap().is_none());
    secrets.insert_picked("trace-key", "synthetic:wrong-secret");
    assert!(
        project
            .authorize(&ctx, HttpRequest::get("https://example.test"))
            .is_err()
    );

    trace.extend(self::settings());
    settings.set(SettingsScope::Global, trace);
    assert!(Publisher.destination(&ctx).unwrap().is_some());
    assert!(Connection::saved(&ctx).unwrap().as_ref() == Some(&project));
    settings.set_value(SettingsScope::Global, "s3_enabled", false);
    assert!(Publisher.destination(&ctx).unwrap().is_none());
    assert!(Connection::saved(&ctx).unwrap().as_ref() == Some(&project));
}

#[test]
fn only_the_matching_destination_version_digest_and_safe_object_are_restored() {
    let bucket = bucket(&settings());
    let delivery = Delivery {
        version: artifact::VERSION,
        delivery_id: "8a3d0c02-b8f8-4aac-956c-b8b9a1d45b00".into(),
        destination: bucket.destination(),
        manifest: Manifest {
            version_id: "003c8331-119d-4dd2-bb5b-ff2709aac985".into(),
            sha256: "a".repeat(64),
            byte_count: 12,
            media_type: Some("application/json".into()),
            schema_version: None,
            executions: vec![],
        },
    };
    let object = bucket.object(&delivery);
    let receipt = object.receipt();
    assert!(receipt.valid());
    assert_eq!(
        object.key,
        format!("team/plans/objects/{}.json", delivery.manifest.version_id)
    );
    assert!(bucket.confirmed_object(&delivery, &receipt).is_ok());
    for field in ["destination", "version_id", "sha256", "bucket", "key"] {
        let mut wrong = bucket.object(&delivery);
        match field {
            "destination" => wrong.destination.push('x'),
            "version_id" => wrong.version_id.push('x'),
            "sha256" => wrong.sha256.push('x'),
            "bucket" => wrong.bucket.push('x'),
            _ => wrong.key.push_str("?private#unused"),
        }
        assert!(
            bucket
                .confirmed_object(&delivery, &wrong.receipt())
                .is_err()
        );
    }
    let mut link = factory_module_api::exporter::ArtifactLink {
        delivery,
        receipt,
        execution: artifact::Execution {
            run_id: "a".repeat(32),
            step_execution_id: "b".repeat(16),
            role: artifact::Role::Reviewer,
        },
        revoked: CancelToken::new(),
        end_ns: 42,
    };
    assert_eq!(
        bucket.reference(&link),
        Some(format!("s3://reports/{}", object.key))
    );
    let mut changed = settings();
    changed.insert("s3_prefix".into(), json!("new"));
    assert!(
        Bucket::parse(&changed)
            .unwrap()
            .unwrap()
            .reference(&link)
            .is_none()
    );
    link.receipt = Receipt("s3://unapproved/untrusted.json".into());
    assert!(bucket.reference(&link).is_none());
    link.receipt = object.receipt();
    link.revoked.cancel();
    assert!(bucket.reference(&link).is_none());
    assert_eq!(extension(None), "bin");
    assert_eq!(extension(Some("application/private-name.txt")), "bin");
    assert_eq!(extension(Some("text/markdown")), "md");
}
