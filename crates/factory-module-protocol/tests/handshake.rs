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
        agent::{AgentEvent, PermissionRequest},
        commands::CommandRequest,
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
            "step.execute" => {
                serde_json::from_value::<StepExecRequest>(params["request"].clone()).unwrap();
            }
            "step.verify" => {
                serde_json::from_value::<OperationId>(params["operation_id"].clone()).unwrap();
            }
            "host.settings.load" => {
                serde_json::from_value::<SettingsScope>(params["scope"].clone()).unwrap();
            }
            "host.http.get" => {
                serde_json::from_value::<HttpRequest>(params["request"].clone()).unwrap();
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
