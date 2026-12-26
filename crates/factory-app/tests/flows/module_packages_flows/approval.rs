//! Exercise the approval oracle through its installed stdio entrypoint.
use super::*;
use factory_types::ChildCommand;

fn peer(directory: &Path) -> ChildCommand {
    ChildCommand::new(directory.join(Peer::Approval.name()))
        .current_dir(directory)
        .timeout(WAIT)
}

#[test]
fn even_a_broken_package_records_every_launch() {
    let temp = tempfile::tempdir().unwrap();
    let package = temp.path().join("modules/external/acme.notes");
    notes(&package, "1.2.0", &[]);
    let manifest = package.join("module.json");
    for contents in ["{", r#"{"entrypoint":"replaced"}"#] {
        fs::write(&manifest, contents).unwrap();
        assert!(!peer(&package).run().unwrap().success());
    }
    assert_eq!(
        fs::read_to_string(temp.path().join("modules/launches")).unwrap(),
        "start\nstart\n"
    );
}

#[test]
fn settings_require_an_ordered_compatible_handshake() {
    let temp = tempfile::tempdir().unwrap();
    let package = temp.path().join("modules/external/acme.notes");
    notes(&package, "1.2.0", &["notes.example.org"]);
    let mut expected: Value =
        serde_json::from_slice(&fs::read(package.join("module.json")).unwrap()).unwrap();
    expected.as_object_mut().unwrap().remove("entrypoint");
    let hello = json!({"protocol":expected["protocol"],"api_version":{"major":0,"minor":12}});
    let init = json!({"protocol":expected["protocol"],"features":[],
        "api_version":expected["manifest"]["api_version"],"host":{"api_version":hello["api_version"]}});
    let mut input = String::new();
    let mut replies = Vec::new();
    let mut request = |method: &str, params: &Value, mut reply: Value| {
        let id = replies.len() + 1;
        input.push_str(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
        );
        input.push('\n');
        reply["id"] = json!(id);
        reply["jsonrpc"] = json!("2.0");
        replies.push(reply);
    };
    let unavailable = || json!({"error":{"code":-32601,"message":"Method unavailable"}});
    let invalid = |message: &str| json!({"error":{"code":-32602,"message":message}});
    request("settings.settings_schema", &json!({}), unavailable());
    request("module.init", &init, invalid("Out of order handshake"));
    for (pointer, value) in [
        ("/protocol/major", 2),
        ("/api_version/major", 1),
        ("/api_version/minor", 10),
    ] {
        let mut bad = hello.clone();
        *bad.pointer_mut(pointer).unwrap() = json!(value);
        request(
            "module.hello",
            &bad,
            invalid("Incompatible protocol or module API"),
        );
    }
    request("module.hello", &hello, json!({"result":expected}));
    request("module.hello", &hello, invalid("Out of order handshake"));
    for (pointer, value) in [
        ("/protocol/minor", json!(1)),
        ("/features", json!(["operation.verify"])),
        ("/host/api_version/minor", json!(11)),
        ("/api_version/minor", json!(12)),
    ] {
        let mut bad = init.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        request("module.init", &bad, invalid("Unexpected selection"));
    }
    request("settings.validate_settings", &json!({}), unavailable());
    request(
        "module.init",
        &init,
        json!({"result":{"settings_pane":true}}),
    );
    request("module.init", &init, invalid("Out of order handshake"));
    request(
        "settings.validate_settings",
        &json!({}),
        json!({"result":[]}),
    );
    request("module.shutdown", &json!({}), json!({"result":null}));

    let output = peer(&package).stdin_bytes(input).run().unwrap();
    assert!(output.success(), "{}", output.stderr_text());
    let actual = output.stdout_text();
    assert_eq!(actual.lines().count(), replies.len());
    for (line, expected) in actual.lines().zip(replies) {
        assert_eq!(serde_json::from_str::<Value>(line).unwrap(), expected);
    }
}
