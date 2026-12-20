use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{
    client::{Client, Sandbox},
    column, repo, rows, text,
};

fn installation(env: &Sandbox, wal: bool) -> Connection {
    let home = env.root.join("home");
    fs::create_dir(&home).unwrap();
    let db = Connection::open(home.join("bruk.db")).unwrap();
    if wal {
        db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    }
    db.execute_batch(
        "
        PRAGMA user_version=23;
        CREATE TABLE projects(id INTEGER PRIMARY KEY,name TEXT,root_path TEXT);
        CREATE TABLE project_settings(project_id INTEGER PRIMARY KEY,value_json TEXT);
        CREATE TABLE app_settings(key TEXT PRIMARY KEY,value_json TEXT);
        CREATE TABLE module_state(module_id TEXT PRIMARY KEY,enabled INTEGER);
    ",
    )
    .unwrap();
    db
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            files.extend(snapshot(&path));
            files.insert(path, None);
        } else {
            files.insert(path.clone(), Some(fs::read(path).unwrap()));
        }
    }
    files
}

fn settings(db: &Connection, value: Value) {
    db.execute(
        "INSERT INTO project_settings VALUES(1,?)",
        [value.to_string()],
    )
    .unwrap();
}

#[test]
#[ignore = "requires a built help executable"]
fn app_scope() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    for name in [
        "list_projects",
        "describe_project",
        "describe_intakes",
        "explain_run",
        "diagnose_project",
    ] {
        assert!(!c.tools.iter().any(|t| t["name"] == name), "{name}");
        assert!(
            c.response("tools/call", json!({"name":name,"arguments":{}}))
                .get("error")
                .is_some(),
            "{name}"
        );
    }
    let scoped = env.connect(&["--app-data"]);
    scoped.rejects("list_workflows", json!({}));
    scoped.rejects("diagnose_project", json!({}));
    scoped.rejects("list_projects", json!({"root":"/"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn list_projects() {
    let env = Sandbox::new();
    let db = installation(&env, true);
    let c = env.connect(&["--app-data"]);
    let list = || c.call("list_projects", json!({}));
    assert_eq!(list()["projects"], json!([]));
    let tx = db.unchecked_transaction().unwrap();
    for i in 1..=53 {
        tx.execute(
            "INSERT INTO projects VALUES(?,?,'/PRIVATE')",
            params![i, format!("A{i}")],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let before = snapshot(&env.root);
    let first = list();
    assert_eq!(first, list());
    assert!(!first.to_string().contains("PRIVATE"));
    assert_eq!(rows(&first["projects"]).len(), 50);
    let next = c.call("list_projects", json!({"after":first["next_after"]}));
    assert_eq!(rows(&next["projects"]).len(), 3);
    c.rejects("list_projects", json!({"after":-1}));
    assert!(
        snapshot(&env.root) == before,
        "reading projects changed the profile"
    );
    db.execute("UPDATE projects SET name='renamed' WHERE id=1", [])
        .unwrap();
    assert_eq!(list()["projects"][0], json!({"id":1,"name":"renamed"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn describe_project() {
    let env = Sandbox::new();
    let db = installation(&env, true);
    db.execute("INSERT INTO projects VALUES(1,'A','/PRIVATE')", [])
        .unwrap();
    let c = env.connect(&["--app-data"]);
    let describe = || c.call("describe_project", json!({"project_id":1}));
    assert_eq!(describe()["source"], "initial defaults");
    settings(
        &db,
        json!({"default_provider":"codex","sandbox_mode":"read_only","use_isolated_worktrees":true,
        "auto_cleanup_worktrees":false,"max_concurrent_runs":3,"max_parallel_steps":6,
        "step_timeout_minutes":45,"env_vars":["PRIVATE"]}),
    );
    db.execute("INSERT INTO module_state VALUES('bruk.openrouter',0)", [])
        .unwrap();
    let result = describe();
    assert!(!result.to_string().contains("PRIVATE"));
    assert_eq!(
        result["parallel_steps"],
        json!({"effective":6,"override":6})
    );
    assert_eq!(result["subagents"].get("override"), Some(&Value::Null));
    assert!(rows(&result["modules"]).contains(&json!({"id":"bruk.openrouter","enabled":false})));
    c.rejects("describe_project", json!({"project_id":2}));
    db.execute("UPDATE project_settings SET value_json='{}'", [])
        .unwrap();
    c.rejects("describe_project", json!({"project_id":1}));
}

#[test]
#[ignore = "requires a built help executable"]
fn describe_intakes() {
    let env = Sandbox::new();
    let db = installation(&env, true);
    db.execute("INSERT INTO projects VALUES(1,'A','/PRIVATE')", [])
        .unwrap();
    let c = env.connect(&["--app-data"]);
    let read = || c.call("describe_intakes", json!({"project_id":1}))["intakes"].take();
    assert_eq!(read(), json!([]));
    let rules = [
        ("off", None, "issue"),
        ("first", Some("fix-issue"), "issue"),
        ("other", None, "issue"),
        ("reviews", Some("review-pr"), "pull_request"),
    ]
    .map(|(name, workflow, kind)| {
        json!({"name":name,"enabled":name!="off","source_id":"gh","workflow_name":workflow,
            "kind":kind,"filters":[{"value":"PRIVATE"}]})
    });
    settings(
        &db,
        json!({"sources":[{"id":"gh","module_source_id":"github"}],"intakes":rules,
        "auto_start_matching_work":true,"archived":false}),
    );
    let result = read();
    assert!(!result.to_string().contains("PRIVATE"));
    assert_eq!(
        column(&result, "name"),
        ["off", "first", "other", "reviews"]
    );
    let starts = rows(&result)
        .iter()
        .map(|i| i["automatic_start_enabled"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(starts, [false, true, false, true]);
    assert_eq!(result[3]["source"], "GitHub");
    c.rejects("describe_intakes", json!({"project_id":99}));
}

#[test]
#[ignore = "requires a built help executable"]
fn diagnose_project() {
    let env = Sandbox::new();
    let db = installation(&env, true);
    let folder = env.root.join(".agents/bruk/workflows");
    fs::create_dir_all(&folder).unwrap();
    let root = env.root.to_str().unwrap();
    db.execute(
        "INSERT INTO projects VALUES(1,'A',?),(2,'B','/PRIVATE')",
        [root],
    )
    .unwrap();
    let c = env.connect(&["--checkout", root, "--app-data"]);
    let check = || c.call("diagnose_project", json!({"project_id":1}))["findings"].take();
    assert_eq!(check(), json!([]));
    c.rejects("diagnose_project", json!({"project_id":2}));
    let rules = ["fix-issue", "missing"].map(|name| {
        json!({"name":"PRIVATE","source_id":"gh","kind":"pull_request",
        "enabled":true,"workflow_name":name,"filters":[]})
    });
    settings(
        &db,
        json!({"sources":[],"intakes":rules,"archived":false,"auto_start_matching_work":true}),
    );
    db.execute("INSERT INTO module_state VALUES('bruk.openrouter',0)", [])
        .unwrap();
    for (i, src) in ["composite/missing", "module/bruk.openrouter/model_call"]
        .into_iter()
        .enumerate()
    {
        fs::write(
            folder.join(format!("{i}.yaml")),
            format!(
                "id: flow{i}\ninitial: a\nstates:\n  a:\n    invoke: {{id: action, src: {src}}}"
            ),
        )
        .unwrap();
    }
    let result = check().to_string();
    assert!(!result.contains("PRIVATE"));
    for cause in [
        "Missing workflow",
        "cannot fill",
        "composite",
        "disabled module",
    ] {
        assert!(result.contains(cause), "{cause}: {result}");
    }
}

#[test]
#[ignore = "requires a built help executable"]
fn explain_run() {
    let env = Sandbox::new();
    let db = installation(&env, true);
    db.execute_batch("
        INSERT INTO projects VALUES(1,'A','PRIVATE'),(2,'B','PRIVATE');
        CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,project_id INTEGER,status TEXT,hold_json TEXT,view_json TEXT);
        CREATE TABLE workflow_journals(run_id TEXT,project_id INTEGER,terminal INTEGER,state_json TEXT);
        CREATE TABLE run_events(run_id TEXT,project_id INTEGER,seq INTEGER,event_json TEXT);
    ").unwrap();
    let mut secret = json!({});
    for key in [
        "prompt",
        "command",
        "error",
        "inputs",
        "outputs",
        "diffs",
        "credentials",
        "transcript",
        "checkpoint",
    ] {
        secret[key] = json!("PRIVATE");
    }
    let c = env.connect(&["--app-data"]);
    let read = |status: &str| {
        db.execute(
            "INSERT OR REPLACE INTO workflow_runs VALUES('run-42',1,?,?,?)",
            params![
                json!(status).to_string(),
                json!({"resume":secret}).to_string(),
                secret.to_string()
            ],
        )
        .unwrap();
        let result = c.call("explain_run", json!({"project_id":1,"run_id":"run-42"}));
        assert!(!result.to_string().contains("PRIVATE"));
        assert!(text(&result["snapshot"]).contains("may have changed"));
        let uri = text(&result["manual"])
            .strip_prefix("bruk://manual/")
            .unwrap();
        let (page, section) = uri
            .split_once('#')
            .map_or((uri, None), |(p, s)| (p, Some(s)));
        let passage = c.call("read_docs", json!({"page_id":page,"section_id":section}));
        if status == "needs_approval" {
            assert_eq!(
                result["manual"],
                "bruk://manual/workflows/statecharts#approval-and-waiting-cycles"
            );
            assert!(text(&passage["markdown"]).contains("id: revision"));
        }
        result
    };
    c.rejects("explain_run", json!({"project_id":1,"run_id":"missing"}));
    assert_eq!(read("running").get("attempt"), Some(&Value::Null));
    c.rejects("explain_run", json!({"project_id":2,"run_id":"run-42"}));
    for (seq, attempt) in (0..).zip([1, 2, 2]) {
        let mut event = secret.clone();
        event["kind"] = json!("step_started");
        event["step_index"] = json!(3);
        event["attempt"] = json!(attempt);
        db.execute(
            "INSERT INTO run_events VALUES('run-42',1,?,?)",
            params![seq, event.to_string()],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO run_events VALUES('run-42',1,4,'incomplete')",
        [],
    )
    .unwrap();
    let failure = read("failed");
    assert_eq!(failure["last_recorded_step_index"], 3);
    assert_eq!(failure["attempt"], 2);
    assert!(text(&failure["action"]).contains("Retry Step"));
    assert_eq!(read("needs_approval")["reason"], "approval");
    assert_eq!(read("stopped")["reason"], "stopped");
    assert_eq!(read("succeeded")["reason"], "completed");
    let journal = json!({"phase":"Interrupted","issued":[secret],"checkpoint":secret});
    db.execute(
        "INSERT INTO workflow_journals VALUES('run-42',1,0,?)",
        [journal.to_string()],
    )
    .unwrap();
    let recovery = read("interrupted");
    assert_eq!(recovery["outcome_uncertain"], true);
    assert!(text(&recovery["action"]).contains("Recover Run"));
}

#[test]
#[ignore = "requires a built help executable"]
fn locked_store() {
    let env = Sandbox::new();
    let db = installation(&env, false);
    let c = env.connect(&["--app-data"]);
    let before = snapshot(&env.root);
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    c.rejects("list_projects", json!({}));
    db.execute_batch("ROLLBACK").unwrap();
    assert!(snapshot(&env.root) == before, "locked store changed");
    assert_eq!(c.call("list_projects", json!({}))["projects"], json!([]));
}

fn names<'a>(client: &'a Client<'_>) -> BTreeSet<&'a str> {
    client
        .tools
        .iter()
        .map(|tool| text(&tool["name"]))
        .collect()
}

#[test]
#[ignore = "requires a built help executable"]
fn manual_calls_and_access() {
    let plain = Sandbox::new();
    let c = plain.connect(&[]);
    let defaults = names(&c);
    assert_eq!(defaults.len(), 19);
    let env = Sandbox::new();
    let db = installation(&env, true);
    let root = env.root.to_str().unwrap();
    db.execute("INSERT INTO projects VALUES(1,'Demo',?)", [root])
        .unwrap();
    db.execute_batch(r#"
        CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,project_id INTEGER,status TEXT,hold_json TEXT);
        INSERT INTO workflow_runs VALUES('run-42',1,'"succeeded"',NULL);
        CREATE TABLE workflow_journals(run_id TEXT,project_id INTEGER,terminal INTEGER,state_json TEXT);
        CREATE TABLE run_events(run_id TEXT,project_id INTEGER,seq INTEGER,event_json TEXT);
    "#).unwrap();
    drop(db);
    let folder = env.root.join(".agents/bruk/workflows");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("sample.yaml"),
        "id: flow\ninitial: done\nstates: {done: {type: final}}",
    )
    .unwrap();
    let before = snapshot(&env.root);
    let app = BTreeSet::from([
        "list_projects",
        "describe_project",
        "describe_intakes",
        "explain_run",
    ]);
    let checkout = BTreeSet::from(["list_workflows", "export_workflow_json"]);
    let all = &(&app | &checkout) | &BTreeSet::from(["diagnose_project"]);
    let manual = fs::read_to_string(repo().join("man/agents/bruk-help.md")).unwrap();
    {
        let allowed = env.connect(&["--app-data", "--checkout", root]);
        assert_eq!(names(&allowed), &defaults | &all);
        for tool in &allowed.tools {
            let name = text(&tool["name"]);
            assert_eq!(tool["annotations"]["readOnlyHint"], true, "{name}");
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
            assert_eq!(tool["annotations"]["openWorldHint"], false, "{name}");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
            // Find the first JSON example immediately following a mention.
            let marker = format!("`{name}`");
            let example = manual
                .split(&marker)
                .skip(1)
                .find_map(|tail| {
                    let code = tail.split('`').nth(1)?;
                    code.starts_with('{').then_some(code)
                })
                .unwrap_or_else(|| panic!("no example for {name}"));
            let mut args: Value = serde_json::from_str(example).unwrap();
            let result = allowed.call(name, args.clone());
            assert!(
                result.get("valid").is_none_or(|v| v == true),
                "{name}: {result}"
            );
            args["database"] = json!("PRIVATE");
            allowed.rejects(name, args);
        }
    }
    for (flags, included) in [
        (&["--app-data"][..], &app),
        (&["--checkout", root], &checkout),
    ] {
        let scoped = env.connect(flags);
        assert_eq!(names(&scoped), &defaults | included);
        for name in all.difference(included) {
            assert!(
                scoped
                    .response("tools/call", json!({"name":name,"arguments":{}}))
                    .get("error")
                    .is_some(),
                "{name}"
            );
        }
    }
    assert!(
        snapshot(&env.root) == before,
        "help changed the installation"
    );
}
