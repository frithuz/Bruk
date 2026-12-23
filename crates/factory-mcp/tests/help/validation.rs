use serde_json::{Value, json};
use std::{collections::BTreeSet, fs};

use super::{client::Sandbox, column, repo, rows, text};

#[test]
#[ignore = "requires a built help executable"]
fn list_builtin_agents() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let agents = || c.call("list_builtin_agents", json!({}))["agents"].take();
    let first = agents();
    assert_eq!(
        column(&first, "id").into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["planner", "implementer", "reviewer", "pr-author"])
    );
    for agent in rows(&first) {
        assert_eq!(agent["origin"], "builtin");
        assert!(agent.get("instructions").is_none());
    }
    let folder = env.root.join(".agents/bruk/agents");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("reviewer.md"), "PRIVATE").unwrap();
    assert_eq!(first, agents());
}

#[test]
#[ignore = "requires a built help executable"]
fn describe_agent() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    for name in ["reviewer", "implementer"] {
        let agent = c.call("describe_agent", json!({"id":name}));
        assert_eq!(
            agent,
            c.call("describe_agent", json!({"id":format!("builtin/{name}")}))
        );
        let source = repo().join(format!(
            "crates/factory-workflows/builtins/agents/{name}.md"
        ));
        let instructions = text(&agent["instructions"]);
        assert!(
            !instructions.is_empty() && fs::read_to_string(source).unwrap().contains(instructions)
        );
    }
    c.rejects("describe_agent", json!({"id":"project/reviewer"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn list_builtin_skills() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let result = c.call("list_builtin_skills", json!({}));
    let ids = column(&result["skills"], "id");
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    assert!(ids.contains(&"minimal-diffs") && ids.contains(&"test-verification"));
    for skill in rows(&result["skills"]) {
        assert_eq!(
            skill["canonical_id"],
            format!("builtin/{}", text(&skill["id"]))
        );
    }
}

#[test]
#[ignore = "requires a built help executable"]
fn validate_agent() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let check = |markdown: &str, fallback: Option<&str>| {
        let mut args = json!({"markdown":markdown});
        if let Some(id) = fallback {
            args["fallback_id"] = json!(id);
        }
        let result = c.call("validate_agent", args);
        assert!(!result.to_string().contains("PRIVATE"));
        result
    };
    assert_eq!(check("PRIVATE", Some("author"))["id"], "author");
    for draft in [
        "---\nid: [\n---",
        "---\nid: ../x\n---",
        "---\nsandbox: bad\n---",
        "---\na: x",
    ] {
        assert_eq!(check(draft, None)["valid"], false, "{draft}");
    }
    assert!(
        check("---\ntools: {other: 1}\n---\nPRIVATE", None)["warnings"]
            .to_string()
            .contains("tools.other")
    );
    assert!(!rows(&check("---\nextends: project/base\n---", None)["warnings"]).is_empty());
    assert!(
        check("---\ninclude_files: [PRIVATE.md]\n---", None)["warnings"]
            .to_string()
            .contains("read from the project")
    );
    assert_eq!(
        check("---\ninclude_files: [../a.md]\n---", None)["valid"],
        false
    );
    assert_eq!(check("PRIVATE", Some("../a"))["valid"], false);
}

#[test]
#[ignore = "requires a built help executable"]
fn validate_theme() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let source = repo().join("examples/native-module/themes/module.json");
    let data = fs::read_to_string(&source).unwrap();
    let mut draft: Value = serde_json::from_str(&data).unwrap();
    let report = c.call("validate_theme", json!({"json":data}));
    assert_eq!(report["valid"], true);
    assert_eq!(report["themes"], json!(["paper", "indigo"]));
    assert_eq!(report["wcag"], "aa");
    assert_eq!(report["warnings"], json!([]));

    let cli = |args: &[&str], stdin: &str, expected: i32| {
        let command = env
            .command()
            .args(["theme", "validate"])
            .args(args.iter().copied());
        let result = super::client::run(command, stdin.as_bytes().to_vec());
        assert_eq!(
            result.status.code(),
            Some(expected),
            "{args:?}: {}",
            result.stderr_text()
        );
        result
    };
    // The packaged server can be sandboxed away from this checkout.
    {
        let directory = tempfile::tempdir_in(&env.root).unwrap();
        let module = directory.path().join("module.json");
        fs::write(&module, &data).unwrap();
        for path in [&*module, directory.path()] {
            let result = cli(&["--format=json", path.to_str().unwrap()], "", 0);
            assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout).unwrap(),
                report
            );
        }
        let file = module.to_str().unwrap();
        let plain = cli(&[file], "", 0);
        assert!(plain.stdout_text().contains("indigo"));
        assert_eq!(cli(&["--format=text", file], "", 0).stdout, plain.stdout);
    }
    let aaa = c.call("validate_theme", json!({"json":data,"wcag":"aaa"}));
    let [selection] = rows(&aaa["warnings"]) else {
        panic!("{aaa}")
    };
    assert_eq!(selection["theme"], "indigo");
    assert_eq!(selection["foreground_color"], "#FFFFFF");
    assert_eq!(selection["background"], "accent");
    assert!((selection["ratio"].as_f64().unwrap() - 6.744776).abs() < 0.0000005);
    let paper = &mut draft["manifest"]["contributions"]["themes"][0];
    paper["dark"]["foreground"] = json!("#949494");
    let data = paper.to_string();
    assert_eq!(
        c.call("validate_theme", json!({"json":data}))["warnings"],
        json!([])
    );
    let enhanced = c.call("validate_theme", json!({"json":data,"wcag":"aaa"}));
    assert_eq!(enhanced["valid"], true);
    assert!(!rows(&enhanced["warnings"]).is_empty());
    for warning in rows(&enhanced["warnings"]) {
        assert_eq!(warning["theme"], "paper");
        assert_eq!(warning["appearance"], "dark");
        assert_eq!(warning["minimum"].as_f64(), Some(7.0));
        assert!(warning["ratio"].as_f64().unwrap() < 7.0);
    }
    let result = cli(&["-", "--wcag", "aaa", "--format=json"], &data, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        enhanced
    );

    paper["dark"]["foreground"] = json!("SENTINEL");
    let data = draft.to_string();
    let invalid = c.call("validate_theme", json!({"json":data}));
    assert_eq!(invalid["valid"], false);
    assert!(invalid["errors"].to_string().contains("dark.foreground"));
    assert!(!invalid.to_string().contains("SENTINEL"));
    assert!(cli(&["-"], &data, 1).stderr_text().contains("#RRGGBB"));
    let result = cli(&["--format=json", "-"], &data, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        invalid
    );
    for option in ["--json", "--format=xml", "--format="] {
        cli(&[option, "-"], &data, 2);
    }
    cli(&["--wcag", "a", "-"], "", 2);
    cli(&["--help"], "", 0);
    assert_eq!(
        c.call("validate_theme", json!({"json":source}))["valid"],
        false
    );
    c.rejects("validate_theme", json!({"path":source}));
    c.rejects("validate_theme", json!({"json":data,"wcag":"a"}));
    c.rejects("validate_theme", json!({"json":" ".repeat(65537)}));
    assert!(env.root.read_dir().unwrap().next().is_none());
}

#[test]
#[ignore = "requires a built help executable"]
fn validate_mcp_config() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let check = |args: Value| {
        let result = c.call("validate_mcp_config", args);
        assert!(!result.to_string().contains("SENTINEL"));
        result
    };
    let mut config = json!({"mcpServers":{
        "local":{"command":"SENTINEL","args":["SENTINEL"],"env":{"KEY":"${TOKEN:-SENTINEL}"}},
        "remote":{"url":"https://SENTINEL","headers":{"Authorization":"SENTINEL"}}
    }});
    let valid = check(json!({"json":config.to_string()}));
    assert_eq!(valid["valid"], true);
    assert_eq!(valid["variable_scope"], "unknown");
    assert_eq!(valid["servers"][0]["variables"][0]["fallback"], true);
    config["mcpServers"]["bruk__x"] = json!({"command":"SENTINEL"});
    config["mcpServers"]["off"] = json!({"url":"SENTINEL","disabled":true});
    config["mcpServers"]["broken"] = json!({"command":"SENTINEL","url":"SENTINEL"});
    let mixed = check(
        json!({"json":config.to_string(),"requested_servers":["off","gone"],"available_variables":[]}),
    );
    assert_eq!(mixed["missing"], json!(["gone"]));
    assert!(
        rows(&mixed["servers"])
            .iter()
            .any(|s| s["reserved"] == true)
    );
    assert_eq!(mixed["valid"], false);
    assert!(!rows(&mixed["invalid"]).is_empty());
    assert_eq!(check(json!({"json":"{SENTINEL"}))["line"], 1);
}

#[test]
#[ignore = "requires a built help executable"]
fn explain_permissions() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let config = json!({"mcpServers":{"docs":{"command":"SENTINEL"},"off":{"url":"SENTINEL","disabled":true}}});
    let explain = |markdown: &str, mut args: Value| {
        args["markdown"] = json!(markdown);
        args["mcp_json"] = json!(config.to_string());
        let result = c.call("explain_permissions", args);
        assert!(!result.to_string().contains("SENTINEL"));
        result
    };
    let result = explain(
        "---\ntools: {allow: [Read, Edit], deny: [Edit]}\n---",
        json!({"tools":["Read","Write","Bash"],"sandbox":"workspace_write"}),
    );
    assert_eq!(
        column(&result["tools"], "decision"),
        ["conditional", "denied", "denied"]
    );
    let result = explain(
        "---\ntools: {allow: [Read, mcp__docs__find]}\n---",
        json!({
            "step_mcp":["docs","off","gone"],"servers":["docs","off","gone"],"tools":["mcp__docs__find","mcp__docs__edit"]
        }),
    );
    assert_eq!(
        column(&result["servers"], "decision"),
        ["selected", "excluded", "excluded"]
    );
    assert_eq!(result["tools"][1]["decision"], "denied");
    let result = explain(
        "---\nextends: builtin/reviewer\n---",
        json!({"servers":["docs"],"tools":["Edit"]}),
    );
    assert_eq!(result["servers"][0]["decision"], "excluded");
    assert_eq!(result["tools"][0]["decision"], "denied");
    assert_eq!(
        explain("", json!({"sandbox":"read_only","servers":["docs"]}))["servers"][0]["decision"],
        "excluded"
    );
}
