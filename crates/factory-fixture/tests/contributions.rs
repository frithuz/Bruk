use std::{fs, path::Path, time::Duration};

use factory_types::ChildCommand;
use serde_json::{Value, json};

fn install(folder: &Path, id: &str) -> ChildCommand {
    fs::create_dir_all(folder).unwrap();
    let peer = folder.join("peer");
    fs::copy(env!("CARGO_BIN_EXE_bruk-dev-fixture"), &peer).unwrap();
    fs::write(
        folder.join("module.json"),
        json!({"entrypoint":"peer", "manifest":{"id":id}, "protocol":{"major":1,"minor":0}})
            .to_string(),
    )
    .unwrap();
    ChildCommand::new(peer)
        .current_dir(folder)
        .env_clear()
        .env("PATH", "")
        .timeout(Duration::from_secs(5))
}

#[test]
fn only_a_fixed_installed_peer_can_start() {
    let temp = tempfile::tempdir().unwrap();
    let valid = temp.path().join("modules/external/fixture.parity");
    for command in [
        install(&temp.path().join("download"), "fixture.parity"),
        install(&valid, "fixture.parity").arg("--mode=other"),
    ] {
        assert_eq!(command.run().unwrap().status.code(), Some(1));
    }
    // Avoid rewriting a previously executed, signed inode on macOS.
    let invalid = temp.path().join("other/modules/external/fixture.parity");
    let other = install(&invalid, "another.module");
    assert_eq!(other.run().unwrap().status.code(), Some(1));
    assert!(!temp.path().join("modules/parity.log").exists());
    assert!(!temp.path().join("other/modules/parity.log").exists());
}

#[test]
fn an_installed_stdio_peer_registers_and_records_its_actual_effects() {
    let temp = tempfile::tempdir().unwrap();
    let modules = temp.path().join("modules");
    let command = install(&modules.join("external/fixture.parity"), "fixture.parity");
    let mut input = Vec::new();
    for (index, (method, params)) in [
        ("module.hello", json!({})),
        ("module.init", json!({})),
        ("settings.settings_schema", json!({})),
        ("agent.status", json!({})),
        ("issues.test_and_sync", json!({"project":{"name":"fixture"}})),
        ("command.run_command", json!({"request":{"command":"report","source":"menu"}})),
        ("step.execute", json!({"request":{"project_name":"fixture"}})),
        ("view.render_view", json!({"request":{"view":"step","context":{"project":{"name":"fixture"},"step":{"kind":"shell_command"}}}})),
        ("unknown", json!({})),
        ("module.shutdown", json!({})),
    ].into_iter().enumerate() {
        let request = json!({"jsonrpc":"2.0", "id":index+1, "method":method, "params":params});
        serde_json::to_writer(&mut input, &request).unwrap();
        input.push(b'\n');
    }
    let output = command.stdin_bytes(input).run().unwrap();
    if include_str!("../../../build-channel").trim() == "release" {
        assert_eq!(output.status.code(), Some(1));
        assert!(!modules.join("parity.log").exists());
        return;
    }
    assert!(
        output.success() && output.stderr.is_empty() && !output.output_incomplete,
        "{output:?}"
    );
    let rows: Vec<Value> = output
        .stdout_text()
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["id"], index + 1);
            assert_eq!(row["jsonrpc"], "2.0");
            row
        })
        .collect();
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[0]["result"]["manifest"]["id"], "fixture.parity");
    assert!(rows[0]["result"].get("entrypoint").is_none());
    assert_eq!(
        rows[1]["result"]["definitions"]["workflows"][0]["id"],
        "summary"
    );
    assert_eq!(rows[2]["result"]["sections"][0]["items"][0]["id"], "title");
    assert_eq!(rows[3]["result"]["install"]["version"], "4.2.0");
    assert_eq!(rows[4]["result"]["issues"][0]["number"], 7);
    assert_eq!(rows[5]["result"]["message"], "report from menu");
    assert_eq!(rows[6]["result"]["summary"], "Checked fixture");
    assert_eq!(
        rows[7]["result"]["nodes"][0]["text"],
        "step for fixture on shell_command"
    );
    assert_eq!(rows[8]["error"]["code"], -32601);
    assert_eq!(rows[9].get("result"), Some(&Value::Null));
    let trace = fs::read_to_string(modules.join("parity.log")).unwrap();
    let pid: u32 = trace.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert_eq!(
        trace,
        format!("start {pid}\ninit {pid}\nmenu {pid}\nstep {pid}\nstop {pid}\n")
    );
}
