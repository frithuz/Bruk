use std::collections::BTreeSet;

use super::{client::Sandbox, column, rows, text};
use serde_json::{Value, json};

#[test]
#[ignore = "requires a built help executable"]
fn list_operations() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let ops = c.call("list_operations", json!({}));
    let names = column(&ops["operations"], "src");
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    for name in [
        "bruk.agent",
        "bruk.shell",
        "bruk.gate",
        "composite/fix-until-tests-pass",
        "module/bruk.openrouter/model_call",
    ] {
        assert!(names.contains(&name), "{name}");
    }
    assert_eq!(
        c.call("list_operations", json!({"namespace":"absent"}))["operations"],
        json!([])
    );
    assert!(!rows(&c.call("list_operations", json!({"kind":"module"}))["operations"]).is_empty());
}

#[test]
#[ignore = "requires a built help executable"]
fn describe_operation() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let describe = |src: &str| c.call("describe_operation", json!({"src":src}));
    let shell = describe("bruk.shell");
    assert_eq!(shell["inputs"]["command"]["binding"], "Command");
    assert_eq!(shell["inputs"]["command"]["port"]["required"], true);
    assert_eq!(shell["inputs"]["env"]["binding"], "Expression");
    assert!(describe("bruk.gate")["outputs"].get("choice").is_some());
    assert!(
        describe("composite/fix-until-tests-pass")["inputs"]
            .get("plan")
            .is_some()
    );
    assert!(
        !describe("module/bruk.openrouter/model_call")["inputs"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    c.rejects("describe_operation", json!({"src":"missing"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn list_examples() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let examples = c.call("list_examples", json!({}));
    let entries = &examples["examples"];
    let ids = column(entries, "id");
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    let kinds = column(entries, "kind").into_iter().collect::<BTreeSet<_>>();
    assert_eq!(kinds, BTreeSet::from(["manual", "workflow", "composite"]));
    for kind in kinds {
        let filtered = c.call("list_examples", json!({"kind":kind}));
        let expected = rows(entries)
            .iter()
            .filter(|e| e["kind"] == kind)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(rows(&filtered["examples"]), expected);
    }
    for (prefix, keys) in [
        (
            "manual/workflows/statecharts",
            &["revision", "reviews", "retry-check", "plan_review"][..],
        ),
        (
            "workflow/builtin",
            &["fix-issue", "local-feature", "review-pr"],
        ),
        (
            "composite/builtin",
            &[
                "fix-until-tests-pass",
                "review-and-open-pr",
                "review-local-change",
            ],
        ),
    ] {
        for key in keys {
            assert!(
                ids.contains(&format!("{prefix}/{key}").as_str()),
                "{prefix}/{key}"
            );
        }
    }
    assert!(rows(entries).iter().all(|e| e.get("yaml").is_none()));
    let matches = c.call("list_examples", json!({"topic":"retry-check"}));
    let found = rows(&matches["examples"])
        .iter()
        .filter(|e| e["id"] == "manual/workflows/statecharts/retry-check")
        .collect::<Vec<_>>();
    assert_eq!(found.len(), 1, "{matches}");
    assert_eq!(found[0]["source"]["page_id"], "workflows/statecharts");
    assert_eq!(
        found[0]["source"]["section_id"],
        "failure-and-bounded-retries"
    );
    assert_eq!(
        c.call("list_examples", json!({"topic":"absentxyz"}))["examples"],
        json!([])
    );
}

#[test]
#[ignore = "requires a built help executable"]
fn get_example() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let get = |id: &str| c.call("get_example", json!({"id":id}));
    for name in ["retry-check", "reviews", "plan_review"] {
        let target = format!("manual/workflows/statecharts/{name}");
        let example = get(&target);
        assert_eq!(example["id"], target);
        let src = &example["source"];
        if name == "retry-check" {
            assert_eq!(src["page_id"], "workflows/statecharts");
            assert_eq!(src["section_id"], "failure-and-bounded-retries");
        }
        let passage = c.call(
            "read_docs",
            json!({"page_id":src["page_id"],"section_id":src["section_id"]}),
        );
        assert!(
            text(&passage["markdown"]).contains(&format!("```yaml\n{}```", text(&example["yaml"]))),
            "{name}"
        );
        assert!(!rows(&example["operations"]).is_empty());
    }
    let feature = get("workflow/builtin/local-feature");
    assert_eq!(
        c.call("validate_workflow", json!({"yaml":feature["yaml"]}))["valid"],
        true
    );
    assert!(
        get("composite/builtin/review-local-change")["inputs"]
            .get("phase")
            .is_some()
    );
    assert!(
        get("composite/builtin/fix-until-tests-pass")["inputs"]
            .get("plan")
            .is_some()
    );
    c.rejects("get_example", json!({"id":"../../.env"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn validate_workflow() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let check = |yaml: &str| c.call("validate_workflow", json!({"yaml":yaml}));
    let files = c.chart("local-files");
    assert_eq!(check(&files)["valid"], true);
    for bad in [
        "steps.check.artifacts.plan",
        "steps.check.artifacts.missing",
        "inputs.report",
    ] {
        let report = check(&files.replace("steps.check.artifacts.report", bad));
        assert_eq!(report["valid"], false, "{bad}: {report}");
        assert!(
            text(&report["errors"][0]["pointer"]).ends_with("/inputs/result/from"),
            "{report}"
        );
    }
    let source = c.chart("retry-check");
    let broken = source.replace("bruk.shell", "bruk.shel");
    for draft in [
        "[".into(),
        broken.clone(),
        source.replace("command:", "wrong:"),
        source.replace("target: passed", "target: absent"),
        source.replace("launch_error", "run_check"),
        "id: loop\ninitial: a\nstates: {a: {always: {target: a}}}".into(),
    ] {
        let report = check(&draft);
        assert_eq!(report["valid"], false, "{draft}");
        for key in ["line", "column"] {
            assert!(
                report["errors"][0][key].as_u64().unwrap() > 0,
                "{draft}: {report}"
            );
        }
    }
    let warning = check("id: test\ninitial: a\nstates: {a: {type: final}, b: {type: final}}");
    assert!(!rows(&warning["warnings"]).is_empty());
    // Enforce the UTF-8 byte budget even when there are fewer characters.
    let mut at_limit = format!("{source}\n# ");
    at_limit.push_str(&"x".repeat(128 * 1024 - at_limit.len() - 'é'.len_utf8()));
    at_limit.push('é');
    assert_eq!(check(&at_limit)["valid"], true);
    at_limit.push('x');
    for tool in ["validate_workflow", "explain_workflow"] {
        c.rejects(tool, json!({"yaml":at_limit}));
    }
    assert_eq!(
        check(&broken.replace("bruk.shel", "bruk.shell"))["valid"],
        true
    );
}

#[test]
#[ignore = "requires a built help executable"]
fn explain_workflow() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let graph = |name: &str| c.call("explain_workflow", json!({"yaml":c.chart(name)}));
    let retry = graph("retry-check");
    assert_eq!(retry["partial"], false);
    for trigger in ["onDone", "onError", "onTimeout"] {
        assert!(
            column(&retry["transitions"], "trigger").contains(&trigger),
            "{trigger}"
        );
    }
    assert!(graph("revision").to_string().contains("request_changes"));
    let reviews = graph("reviews");
    assert!(column(&reviews["states"], "kind").contains(&"Parallel"));
    assert!(
        column(&reviews["invocations"], "path")
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
            >= 3
    );
    assert_eq!(
        c.call("explain_workflow", json!({"yaml":"["}))["partial"],
        true
    );
}

#[test]
#[ignore = "requires a built help executable"]
fn evaluate_expression() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let evaluate = |source: &str, mut args: Value| {
        args["source"] = json!(source);
        args["mode"] = json!("expression");
        c.call("evaluate_expression", args)
    };
    assert_eq!(
        evaluate("event.choice", json!({"event":{"choice":"yes"}}))["value"],
        "yes"
    );
    assert_eq!(evaluate("event.choice ?? 4", json!({}))["value"], 4);
    assert_eq!(evaluate("exists(event.choice)", json!({}))["value"], false);
    for expr in ["event.choice", "true + 1"] {
        assert!(evaluate(expr, json!({})).get("diagnostic").is_some());
    }
    for (source, expected) in [
        ("{{ steps.test.exit_code }}", json!(7)),
        ("code {{ steps.test.exit_code }}", json!("code 7")),
    ] {
        let result = c.call(
            "evaluate_expression",
            json!({"source":source,"mode":"template","steps":{"test":{"exit_code":7}}}),
        );
        assert_eq!(result["value"], expected);
    }
    let result = c.call(
        "evaluate_expression",
        json!({"source":"{{ inputs.a }}","mode":"template","inputs":{"a":"{{ inputs.b }}"}}),
    );
    assert_eq!(result["value"], "{{ inputs.b }}");
}

#[test]
#[ignore = "requires a built help executable"]
fn check_intake() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    for kind in ["issue", "pull_request"] {
        let check = |inputs: &str| {
            let yaml = [
                "id: sample\nmeta: {bruk: {inputs: {",
                inputs,
                "}}}\ninitial: end\nstates: {end: {type: final}}",
            ]
            .concat();
            c.call("check_intake", json!({"yaml":yaml,"kind":kind}))["intake"].take()
        };
        let first = format!("a: {{type: {kind}}}");
        assert_eq!(check(&first)["fills"], "a");
        assert_eq!(check("")["compatible"], false);
        for other in ["string", kind] {
            assert_eq!(
                check(&format!("{first}, b: {{type: {other}, required: true}}"))["blocking"],
                "b"
            );
        }
        assert_eq!(
            check(&format!("{first}, b: {{required: true, default: ok}}"))["compatible"],
            true
        );
    }
    c.rejects("check_intake", json!({"yaml":"x","kind":"invalid"}));
}

fn done(id: &str, attempt: u64, output: Value) -> Value {
    json!({"type":"completed","invoke_id":id,"attempt":attempt,"output":output})
}

#[test]
#[ignore = "requires a built help executable"]
fn simulate_workflow() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let simulate = |name: &str, outcomes: Value| {
        c.call(
            "simulate_workflow",
            json!({"yaml":c.chart(name),"outcomes":outcomes}),
        )
    };
    let timer = json!({"type":"timer"});
    let events = json!([
        done("run_check", 1, json!({"exit_code":1})),
        timer,
        done("run_check", 2, json!({"exit_code":1})),
        timer,
        done("run_check", 3, json!({"exit_code":0}))
    ]);
    let result = simulate("retry-check", events.clone());
    assert_eq!(result["status"], "completed");
    assert_eq!(result, simulate("retry-check", events.clone()));
    assert!(!rows(&result["trace"][1]["transitions"]).is_empty());
    let retry = simulate("retry-check", json!([events[0]]));
    assert_eq!(rows(&retry["trace"]).last().unwrap()["timer_ms"], 500);
    let failed = json!([{"type":"failed","invoke_id":"run_check","attempt":1,"error":{"message":"offline"}}]);
    assert_eq!(simulate("retry-check", failed)["status"], "failed");
    let review = simulate(
        "revision",
        json!([
            done(
                "frontend_review",
                1,
                json!({"choice":"request_changes","output":"fix"})
            ),
            done("revise_ui", 1, json!({"output":"fixed"}))
        ]),
    );
    assert_eq!(
        rows(&review["trace"]).last().unwrap()["pending"][0]["attempt"],
        2
    );
    let parallel = simulate(
        "reviews",
        json!([
            done("backend_review", 1, json!({"output":"ok"})),
            done("frontend_review", 1, json!({"output":"ok"}))
        ]),
    );
    assert_eq!(rows(&parallel["trace"][0]["pending"]).len(), 2);
    for event in [events[2].clone(), done("unknown", 1, json!({}))] {
        c.rejects(
            "simulate_workflow",
            json!({"yaml":c.chart("retry-check"),"outcomes":[event]}),
        );
    }
    let source = c
        .chart("retry-check")
        .replace("exit 1", "touch SHOULD_NOT_EXIST");
    assert!(source.contains("touch SHOULD_NOT_EXIST"));
    c.call("simulate_workflow", json!({"yaml":source}));
    assert!(!env.root.join("SHOULD_NOT_EXIST").exists());
    c.rejects(
        "simulate_workflow",
        json!({"yaml":source,"outcomes":vec![timer;65]}),
    );
}

#[test]
#[ignore = "requires a built help executable"]
fn simulate_module_call() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let example = c.call(
        "get_example",
        json!({"id":"manual/modules/step-types/review-summary"}),
    );
    let yaml = &example["yaml"];
    let pending = c.call("simulate_workflow", json!({"yaml":yaml}));
    assert_eq!(pending["status"], "waiting");
    let [job] = rows(&rows(&pending["trace"]).last().unwrap()["pending"]) else {
        panic!("{pending}")
    };
    assert_eq!(job["src"], "module/bruk.openrouter/model_call");
    let answer = done(
        text(&job["invoke_id"]),
        job["attempt"].as_u64().unwrap(),
        json!({"exit_code":0,"output":"synthetic"}),
    );
    assert_eq!(
        c.call(
            "simulate_workflow",
            json!({"yaml":yaml,"outcomes":[answer]})
        )["status"],
        "completed"
    );
    assert!(env.root.read_dir().unwrap().next().is_none());
}
