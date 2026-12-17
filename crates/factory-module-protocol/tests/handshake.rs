//! The language-independent examples double as a compatibility test for the Rust peers.
use factory_module_protocol::{Hello, Init, Offer};
use serde_json::Value;

#[test]
fn both_peers_compute_the_published_init_selection() {
    let request: Value =
        serde_json::from_str(include_str!("../../../protocol/1.0/examples/hello.json")).unwrap();
    let response: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/hello-result.json"
    ))
    .unwrap();
    let init: Value =
        serde_json::from_str(include_str!("../../../protocol/1.0/examples/init.json")).unwrap();

    assert_eq!(request["id"], response["id"]);
    let host: Offer = serde_json::from_value(request["params"].clone()).unwrap();
    let module: Hello = serde_json::from_value(response["result"].clone()).unwrap();
    let init: Init = serde_json::from_value(init["params"].clone()).unwrap();
    module.manifest.validate().unwrap();
    assert_eq!(host, Offer::default());
    assert_eq!(host.api_version, init.host.api_version);
    assert_eq!(host.negotiate(&module).unwrap(), init.selected);
}

#[test]
fn published_payloads_decode_as_the_corresponding_api_types() {
    use factory_module_api::{
        agent::{
            AgentEvent, InstallRequest, PermissionRequest, PromptRequest, SessionStartRequest,
            SignInRequest,
        },
        commands::CommandRequest,
        issues::{IssueFilterClause, IssueProject, WorkTarget},
        services::{HttpRequest, SettingsScope},
        steps::StepExecRequest,
        verification::OperationId,
    };
    for line in include_str!("../../../protocol/1.0/examples/requests.ndjson").lines() {
        let frame: Value = serde_json::from_str(line).unwrap();
        let params = &frame["params"];
        match frame["method"].as_str().unwrap_or("") {
            "command.run_command" => {
                serde_json::from_value::<CommandRequest>(params["request"].clone()).unwrap();
            }
            "issues.list_pull_requests" | "issues.update_labels" => {
                serde_json::from_value::<IssueProject>(params["project"].clone()).unwrap();
                if let Some(filters) = params.get("filters") {
                    serde_json::from_value::<Vec<IssueFilterClause>>(filters.clone()).unwrap();
                } else {
                    serde_json::from_value::<WorkTarget>(params["target"].clone()).unwrap();
                }
            }
            "step.execute" => {
                serde_json::from_value::<StepExecRequest>(params["request"].clone()).unwrap();
            }
            "step.verify" | "issues.verify" => {
                assert_eq!(params.as_object().unwrap().len(), 2);
                assert!(params["id"].is_string());
                serde_json::from_value::<OperationId>(params["operation_id"].clone()).unwrap();
            }
            "host.settings.load" => {
                serde_json::from_value::<SettingsScope>(params["scope"].clone()).unwrap();
            }
            "host.http.get" => {
                serde_json::from_value::<HttpRequest>(params["request"].clone()).unwrap();
            }
            "agent.install_or_update" => {
                serde_json::from_value::<InstallRequest>(params["request"].clone()).unwrap();
            }
            "agent.sign_in" => {
                serde_json::from_value::<SignInRequest>(params["request"].clone()).unwrap();
            }
            "agent.open_session" => {
                serde_json::from_value::<SessionStartRequest>(params["request"].clone()).unwrap();
            }
            "session.prompt" => {
                serde_json::from_value::<PromptRequest>(params["request"].clone()).unwrap();
            }
            "session.on_event" => {
                serde_json::from_value::<AgentEvent>(params["event"].clone()).unwrap();
            }
            "session.request_permission" => {
                serde_json::from_value::<PermissionRequest>(params["request"].clone()).unwrap();
            }
            _ => {}
        }
    }
}

#[test]
fn the_complete_contribution_map_is_valid_in_the_module_api() {
    let manifest: factory_module_api::ModuleManifest = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/contributions.json"
    ))
    .unwrap();
    manifest.validate().unwrap();
}

#[test]
fn registration_and_typed_errors_round_trip_without_logging_the_payload() {
    use factory_module_api::ModuleError;
    use factory_module_protocol::{Registration, RpcError};
    let frame: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/init-result.json"
    ))
    .unwrap();
    let registration: Registration = serde_json::from_value(frame["result"].clone()).unwrap();
    assert_eq!(serde_json::to_value(registration).unwrap(), frame["result"]);
    let original = ModuleError::other("private diagnostic");
    let wire = RpcError::typed(&original);
    assert_eq!(wire.decode::<ModuleError>().unwrap(), original);
    assert!(!format!("{wire:?} {wire}").contains("private diagnostic"));
}

#[test]
fn a_module_cannot_advertise_unregistered_callbacks_or_extra_handlers() {
    use factory_module_api::StepTypeId;
    use factory_module_protocol::Registration;
    let frame: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/hello-result.json"
    ))
    .unwrap();
    let hello: Hello = serde_json::from_value(frame["result"].clone()).unwrap();
    let selected = Offer::default().negotiate(&hello).unwrap();
    let mut registration = Registration::default();
    assert!(registration.check(&hello.manifest, &selected).is_err());
    registration.settings_pane = true;
    registration.check(&hello.manifest, &selected).unwrap();
    registration.commands = true;
    assert!(registration.check(&hello.manifest, &selected).is_err());
    registration.commands = false;
    registration.step_verifiers = vec![StepTypeId::from_static("undeclared")];
    assert!(registration.check(&hello.manifest, &selected).is_err());
}

#[test]
fn legacy_modules_keep_their_api_and_no_artifact_callbacks() {
    use factory_module_api::ApiVersion;
    use factory_module_protocol::Registration;
    let hello: Hello = serde_json::from_value(serde_json::json!({
        "protocol": {"major":1,"minor":0},
        "manifest": {
            "id":"example.legacy", "name":"Legacy", "version":"1",
            "api_version":{"major":0,"minor":7},
            "contributions":{"settings_pane":true},
            "capabilities":[{"kind":"settings"}]
        }
    }))
    .unwrap();
    hello.manifest.validate().unwrap();
    let selected = Offer::default().negotiate(&hello).unwrap();
    assert_eq!(selected.api_version, ApiVersion::new(0, 7));
    assert!(selected.features.is_empty());
    let registration: Registration = serde_json::from_value(serde_json::json!({
        "settings_pane":true
    }))
    .unwrap();
    registration.check(&hello.manifest, &selected).unwrap();
    assert!(registration.artifact_exporter.is_none());
}

#[test]
fn artifact_registration_requires_its_own_capability_feature_and_version() {
    use factory_module_api::{ApiVersion, Capability, ModuleId, ModuleManifest, artifact::*};
    use factory_module_protocol::{Incompatible, PROTOCOL, Registration};
    let decl = Contribution {
        version: VERSION,
        contents: true,
    };
    let base = ModuleManifest::new(ModuleId::from_static("acme.artifacts"), "Test", "1");
    let manifest = base
        .clone()
        .with_capability(Capability::ArtifactExport)
        .with_artifact_exporter(decl);
    manifest.validate().unwrap();
    for invalid in [
        base.clone().with_artifact_exporter(decl),
        base.with_capability(Capability::ArtifactExport),
        manifest.clone().with_api_version(ApiVersion::new(0, 7)),
        manifest
            .clone()
            .with_artifact_exporter(Contribution { version: 2, ..decl }),
    ] {
        assert!(invalid.validate().is_err());
    }
    let mut hello = Hello {
        protocol: PROTOCOL,
        manifest,
        features: vec![FEATURE.into()],
        required_features: vec![FEATURE.into()],
    };
    let host = Offer::default();
    let selected = host.negotiate(&hello).unwrap();
    let registration = Registration {
        artifact_exporter: Some(decl),
        ..Registration::default()
    };
    registration.check(&hello.manifest, &selected).unwrap();
    assert!(
        Registration::default()
            .check(&hello.manifest, &selected)
            .is_err()
    );
    let mut legacy = selected;
    legacy.features.clear();
    assert!(registration.check(&hello.manifest, &legacy).is_err());
    hello.required_features.clear();
    assert_eq!(host.negotiate(&hello), Err(Incompatible::Feature));
    hello.required_features.push(FEATURE.into());
    hello.features.clear();
    assert_eq!(host.negotiate(&hello), Err(Incompatible::Feature));
    let mut wire = serde_json::to_value(hello).unwrap();
    wire["manifest"]["contributions"]["artifact_exporter"] = serde_json::json!([1, true]);
    assert!(serde_json::from_value::<Hello>(wire.clone()).is_err());
    wire["manifest"]["contributions"] = serde_json::json!([[1, true]]);
    assert!(serde_json::from_value::<Hello>(wire).is_err());

    let example: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/artifact-export.json"
    ))
    .unwrap();
    let mut delivery: Delivery =
        serde_json::from_value(example["params"]["delivery"].clone()).unwrap();
    assert!(delivery.valid());
    delivery.manifest.byte_count = MAX_BYTES + 1;
    assert!(!delivery.valid());
    for invalid in [
        r#"{"status":"retryable","receipt":"anything"}"#,
        r#"{"status":"confirmed","location":"private"}"#,
        r#"{"status":"delivered"}"#,
    ] {
        assert!(serde_json::from_str::<Outcome>(invalid).is_err());
    }
    for value in [
        "/private/path",
        "https://example.test/?credential",
        "\n",
        &"x".repeat(2049),
    ] {
        let receipt = Receipt(value.into());
        assert!(!receipt.valid());
        assert_eq!(format!("{receipt:?}"), "Receipt(..)");
    }
}

/// The SDK examples use ModuleManifest::new, which advertises the current
/// API. A stale package version makes the host refuse their startup reply.
#[test]
fn packaged_sdk_examples_match_the_api_their_executables_advertise() {
    for source in [
        include_str!("../../../examples/native-module/module.json"),
        include_str!("../../../examples/native-module/archive/module.json"),
        include_str!("../../../examples/native-module/greeting/module.json"),
        include_str!("../../../examples/native-module/relay/module.json"),
        include_str!("../../../examples/native-module/themes/module.json"),
        include_str!("../../../examples/native-module/vault/module.json"),
    ] {
        let package: Value = serde_json::from_str(source).unwrap();
        let manifest: factory_module_api::ModuleManifest =
            serde_json::from_value(package["manifest"].clone()).unwrap();
        manifest.validate().unwrap();
        assert_eq!(
            manifest.api_version,
            factory_module_api::API_VERSION,
            "{}",
            manifest.id
        );
    }
}
