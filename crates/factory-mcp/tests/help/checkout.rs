use super::{
    client::{Sandbox, run},
    column, repo, rows, text,
};
use factory_types::ChildCommand;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink};

#[test]
#[ignore = "requires a built help executable"]
fn checkout_scope() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    assert!(
        c.response(
            "tools/call",
            json!({"name":"list_workflows","arguments":{}})
        )
        .get("error")
        .is_some()
    );
    let scoped = env.connect(&["--checkout", env.root.to_str().unwrap()]);
    scoped.rejects("list_projects", json!({}));
    scoped.rejects("diagnose_project", json!({}));
    scoped.rejects("list_workflows", json!({"root":"/"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn export_workflow_json() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let root = &env.root;
    let folder = root.join(".agents/bruk/workflows");
    fs::create_dir_all(&folder).unwrap();
    let source = "id: fix-issue
description: PRIVATE
initial: build
states:
  build:
    invoke:
      id: check
      src: bruk.shell
      input: {command: PRIVATE}
      onDone: {target: done}
  done: {type: final}
";
    fs::write(folder.join("override.yaml"), source).unwrap();
    fs::write(folder.join("reviews.yaml"), c.chart("reviews")).unwrap();
    fs::write(folder.join("invalid.yaml"), "id: BAD PRIVATE\nstates: [").unwrap();
    let outside = root.join("outside.yaml");
    fs::write(
        &outside,
        "id: outside\ninitial: end\nstates: {end: {type: final}}",
    )
    .unwrap();
    symlink(outside, folder.join("link.yaml")).unwrap();
    let tool = "export_workflow_json";
    c.rejects(tool, json!({"id":"fix-issue","full":true}));
    let scoped = env.connect(&["--checkout", root.to_str().unwrap()]);
    let full = scoped.call(tool, json!({"id":"fix-issue","full":true}));
    assert_eq!(
        full,
        scoped.call(tool, json!({"id":"project/fix-issue","full":true}))
    );
    assert_eq!(full["description"], "PRIVATE");
    assert_eq!(
        full["states"]["build"]["invoke"]["input"]["command"],
        "PRIVATE"
    );
    assert!(
        !scoped
            .call(tool, json!({"id":"fix-issue"}))
            .to_string()
            .contains("PRIVATE")
    );
    for id in ["invalid", "outside", "../outside.yaml", "missing"] {
        scoped.rejects(tool, json!({"id":id,"full":true}));
    }
    scoped.rejects(tool, json!({"id":"fix-issue","root":root}));

    // Load exported machines with both pinned XState tools. No providers,
    // credentials or expression evaluators are supplied.
    for (id, count) in [("builtin/fix-issue", 10), ("reviews", 5)] {
        let machine = scoped.call(tool, json!({"id":id}));
        // Resolve node on the runner's PATH, including pnpm's managed tools.
        let command = ChildCommand::new("node")
            .arg(repo().join("scripts/xstate-graph.mjs"))
            .arg("-")
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", std::env::var_os("PATH").unwrap());
        let output = run(command, serde_json::to_vec(&machine).unwrap());
        assert!(output.success(), "{id}: {}", output.stderr_text());
        let graph: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows(&graph["nodes"]).len(), count);
        if id == "reviews" {
            assert_eq!(rows(&graph["edges"]).len(), 5);
            assert!(
                rows(&graph["edges"])
                    .iter()
                    .all(|e| text(&e["label"]).starts_with("done_"))
            );
        }
    }
    assert_eq!(
        fs::read_to_string(folder.join("override.yaml")).unwrap(),
        source
    );
}

#[test]
#[ignore = "requires a built help executable"]
fn list_workflows() {
    let env = Sandbox::new();
    let root = &env.root;
    let folder = root.join(".agents/bruk/workflows");
    let team = root.join("team/workflows");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&team).unwrap();
    fs::write(
        folder.parent().unwrap().join("bruk.yaml"),
        "modules: [{name: team, source: {path: team}}, {name: out, source: {path: ../out}}]",
    )
    .unwrap();
    let yaml = "id: fix-issue\ninitial: done\nstates: {done: {type: final}}\n# PRIVATE";
    for path in [
        folder.join("a.yaml"),
        folder.join("b.yml"),
        team.join("a.yaml"),
    ] {
        fs::write(path, yaml).unwrap();
    }
    fs::write(folder.join("bad.yaml"), "PRIVATE: [").unwrap();
    fs::write(
        folder.join("unsafe.yaml"),
        "id: test\nmeta: {bruk: {draft: true, name: /PRIVATE/data}}",
    )
    .unwrap();
    fs::write(
        folder.join("draft.yaml"),
        "id: demo\nmeta: {bruk: {draft: true}}",
    )
    .unwrap();
    let c = env.connect(&["--checkout", root.to_str().unwrap()]);
    let result = c.call("list_workflows", json!({}));
    assert!(!result.to_string().contains("PRIVATE"));
    assert!(!rows(&result["skipped"]).is_empty());
    let workflows = &result["workflows"];
    assert!(column(workflows, "status").contains(&"draft"));
    assert!(
        rows(workflows)
            .iter()
            .any(|w| w["diagnostic"] == "Duplicate definition")
    );
    assert!(
        rows(workflows)
            .iter()
            .any(|w| w["canonical_id"] == "team/fix-issue")
    );
    let effective = rows(workflows)
        .iter()
        .filter(|w| w["effective"] == true && w["id"] == "fix-issue")
        .map(|w| text(&w["origin"]))
        .collect::<Vec<_>>();
    assert_eq!(effective, ["project"]);
    c.rejects("list_workflows", json!({"offset":9999}));
}
