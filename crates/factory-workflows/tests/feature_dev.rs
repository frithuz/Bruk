//! Exercise the built-in local feature chart without a project workflow or remote.
use factory_workflows::{
    catalog::{Catalog, builtins},
    machine::{Event, Machine, Run},
    registry::Registry,
};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn machine() -> Machine {
    let catalog = Catalog::load(None, &builtins(), &[], Registry::default());
    assert!(catalog.diagnostics.is_empty(), "{:?}", catalog.diagnostics);
    let entry = catalog.workflow("builtin/local-feature").unwrap();
    assert_eq!(entry.document.metadata().name, "Local feature development");
    assert!(!entry.document.source().contains("python"));
    catalog.registry.compile(&entry.document).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn prepare(machine: &Machine, dir: &Path, branch: &str, inputs: Value) -> Run {
    let mut run = machine.start("feature", inputs.clone(), 0).unwrap();
    let work = &run.pending()[0];
    assert_eq!(work.src, "bruk.shell");
    let files = tempfile::tempdir().unwrap();
    let output = Command::new("/bin/sh")
        .current_dir(dir)
        .arg("-c")
        .arg(work.input["command"].as_str().unwrap())
        .envs(
            work.input["env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key, value.as_str().unwrap())),
        )
        .env("BRUK_RUN_BRANCH", branch)
        .env("BRUK_OUTPUT_DIR", files.path())
        .output()
        .unwrap();
    let mut result = json!({
        "exit_code": output.status.code().unwrap(),
        "stdout": String::from_utf8(output.stdout).unwrap(),
        "stderr": String::from_utf8(output.stderr).unwrap(),
    });
    let path = files.path().join("brief.json");
    if output.status.success() {
        let brief: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let expected = if let Some(issue) = inputs.get("issue") {
            let mut expected = issue.clone();
            expected["body"] = serde_json::from_str(issue["body"].as_str().unwrap()).unwrap();
            expected
        } else {
            json!({"feature": inputs["feature"]})
        };
        assert_eq!(brief, expected);
        result["artifacts"] = json!({"brief":"v1"});
    } else {
        assert!(!path.exists());
    }
    run.apply(Event::Completed(work.id.clone(), result))
        .unwrap();
    run
}

#[test]
fn preparation_requires_a_brief_and_this_runs_worktree() {
    let machine = machine();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("source");
    let tree = temp.path().join("run");
    git(temp.path(), &["init", "-b", "main", "source"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Dev",
            "-c",
            "user.email=dev@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    git(&repo, &["worktree", "add", "-b", "run", "../run"]);
    let local = json!({"feature":"Rename $(touch unexpected)"});
    for (dir, branch, input) in [
        (&repo, "", local.clone()),
        (&repo, "main", local.clone()),
        (&tree, "", local.clone()),
        (&tree, "other", local.clone()),
        (&tree, "run", json!({})),
        (&tree, "run", json!({"feature":" \t "})),
        (
            &tree,
            "run",
            json!({"issue":{"key":"#1","title":"","body":"\"\""}}),
        ),
        (
            &tree,
            "run",
            json!({"feature":"A", "issue":{"key":"#1","title":"B"}}),
        ),
    ] {
        let run = prepare(&machine, dir, branch, input);
        assert_eq!(run.pending()[0].src, "bruk.fail");
    }
    let issue = json!({"issue":{"key":"#1","title":"Fix", "body":r#""Keep\u000apunctuation""#}});
    for (input, text) in [
        (local, "Rename $(touch unexpected)"),
        (issue, "#1 Fix\n\"Keep\\u000apunctuation\""),
    ] {
        let run = prepare(&machine, &tree, "run", input);
        let gate = &run.pending()[0];
        assert_eq!(gate.src, "bruk.gate", "{gate:?}");
        let prompt = gate.input["prompt"].as_str().unwrap();
        assert!(prompt.contains(text));
        assert!(prompt.contains(tree.canonicalize().unwrap().to_str().unwrap()));
    }
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(git(&tree, &["status", "--porcelain"]), "");
}

#[test]
fn preparation_leads_to_a_conversation_with_a_required_intent_reply() {
    use factory_workflows::{GateAnswer, artifacts::FileSpec};
    let machine = machine();
    let mut run = machine
        .start("feature", json!({"feature":"Rename"}), 0)
        .unwrap();
    run.apply(Event::Completed(
        run.pending()[0].id.clone(),
        json!({"exit_code":0,"stdout":"Rename","artifacts":{"brief":"v1"}}),
    ))
    .unwrap();
    let gate = &run.pending()[0];
    let start = gate
        .answer_gate(
            &gate.gate_id().unwrap(),
            &GateAnswer::Approve { note: None },
            &[],
        )
        .unwrap();
    run.apply(start).unwrap();
    let interview = &run.pending()[0];
    assert_eq!(interview.src, "bruk.agent");
    assert_eq!(interview.input["conversation"], true);
    assert!(interview.gate_id().is_none());
    let files = &interview.input["artifacts"];
    assert_eq!(
        files["inputs"]["brief"]["from"],
        "steps.prepare.artifacts.brief"
    );
    let intent: FileSpec = serde_json::from_value(files["outputs"]["intent"].clone()).unwrap();
    assert!(intent.is_reply() && intent.required);
    let mut reply = json!({
        "user":"Author", "problem":"No rename", "outcome":"Rename in place",
        "success_signal":"Same ID and new title", "scope":["Rename"], "non_goals":["Delete"],
        "delegated":["Wording"], "reserved":["Scope"], "decisions":["Preserve ID"],
        "evidence":["models.rs"]
    });
    intent
        .validate_bytes(&serde_json::to_vec(&reply).unwrap())
        .unwrap();
    reply.as_object_mut().unwrap().remove("delegated");
    assert!(
        intent
            .validate_bytes(&serde_json::to_vec(&reply).unwrap())
            .is_err()
    );
}

fn finish(run: &mut Run, name: &str, result: Value) {
    let work = &run.pending()[0];
    assert_eq!(work.invoke_id, name);
    run.apply(Event::Completed(work.id.clone(), result))
        .unwrap();
}

fn draft() -> Run {
    let mut run = machine()
        .start("feature", json!({"feature":"Rename"}), 0)
        .unwrap();
    finish(
        &mut run,
        "prepare",
        json!({"exit_code":0,"stdout":"Rename","artifacts":{"brief":"brief"}}),
    );
    finish(&mut run, "preparation", json!({"choice":"approve"}));
    finish(
        &mut run,
        "interview",
        json!({"artifacts":{"intent":"intent"}}),
    );
    finish(&mut run, "groom", json!({"artifacts":{"reply":"raw"}}));
    run
}

#[test]
fn a_bad_ticket_gets_one_correction_and_a_missing_tool_gets_none() {
    for (code, retry) in [(65, true), (127, false)] {
        let mut run = draft();
        let failure = json!({"exit_code":code,"stderr":"invalid criteria"});
        finish(&mut run, "grooming", failure.clone());
        if retry {
            assert!(
                run.pending()[0].input["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("invalid criteria")
            );
            finish(&mut run, "groom", json!({"artifacts":{"reply":"retry"}}));
            finish(&mut run, "grooming", failure);
        }
        assert_eq!(run.pending()[0].src, "bruk.fail");
    }
}

fn implementation() -> Run {
    let mut run = draft();
    for (id, artifact) in [("grooming", "ticket"), ("planning", "plan")] {
        finish(
            &mut run,
            id,
            json!({"exit_code":0,"artifacts":{(artifact):artifact}}),
        );
        finish(
            &mut run,
            &format!("review_{artifact}"),
            json!({"artifacts":{"findings":"findings"}}),
        );
        finish(
            &mut run,
            &format!("inspect_{artifact}_review"),
            json!({"exit_code":0,"stdout":"clean"}),
        );
        finish(
            &mut run,
            &format!("{artifact}_approval"),
            json!({"choice":"approve","review_id":format!("approved-{artifact}")}),
        );
        if artifact == "ticket" {
            finish(
                &mut run,
                "checks",
                json!({"exit_code":0,"stdout":"base","artifacts":{"checks":"checks"}}),
            );
            finish(&mut run, "plan", json!({"artifacts":{"reply":"reply"}}));
        }
    }
    run
}

fn review(run: &mut Run, phase: &str, decision: &str) {
    assert_eq!(run.context()["context"]["phase"], phase);
    let pins = &run.pending()[0].input["artifact_versions"];
    assert_eq!(pins["ticket"], "ticket");
    assert_eq!(pins["plan"], "plan");
    finish(run, "edit", json!({"artifacts":{"reply":"reply"}}));
    finish(
        run,
        "inspect",
        json!({"exit_code":0,"artifacts":{"candidate":phase,"working":"working","diff":"diff"}}),
    );
    finish(
        run,
        "verify",
        json!({"exit_code":0,"artifacts":{"processes":"checks"}}),
    );
    let call = &run.pending()[0];
    assert_eq!(call.src, "composite/builtin/review-local-change");
    assert_eq!(call.input["artifact_versions"]["change"], phase);
    finish(
        run,
        "reviewers",
        json!({"artifacts":{"design":"design","tests":"tests"}}),
    );
    finish(
        run,
        "reviews",
        json!({"exit_code":0,"stdout":decision,"artifacts":{"reviews":"reviews"}}),
    );
}

#[test]
fn both_reviewers_receive_the_same_checked_change_before_either_replies() {
    let catalog = Catalog::load(None, &builtins(), &[], Registry::default());
    let review = catalog.composite("builtin/review-local-change").unwrap();
    let machine = catalog.registry.compile(&review.document).unwrap();
    let inputs = json!({
        "phase":"red",
        "artifacts":{
            "ticket":"v1", "plan":"v2", "checks":"v3", "working":"v4",
            "change":"v5", "diff":"v6", "processes":"v7"
        }
    });
    let run = machine.start("review", inputs.clone(), 0).unwrap();
    assert_eq!(run.pending().len(), 2);
    for id in ["review_design", "review_tests"] {
        let work = run.pending().iter().find(|w| w.invoke_id == id).unwrap();
        assert_eq!(work.input["agent"], "builtin/reviewer");
        for name in ["ticket", "plan", "change", "diff", "processes"] {
            assert_eq!(
                work.input["artifact_versions"][name],
                inputs["artifacts"][name]
            );
        }
    }
}

#[test]
fn review_fixes_and_manual_polish_must_pass_checks_before_committing() {
    let mut run = implementation();
    review(&mut run, "infrastructure", "findings");
    assert_eq!(
        run.pending()[0].input["artifact_versions"]["findings"],
        "reviews"
    );
    review(&mut run, "infrastructure", "hold");
    let saved = run.checkpoint();
    let mut restored = machine().restore(&saved).unwrap();
    assert_eq!(restored.pending(), run.pending());
    use factory_workflows::changes::CheckoutPolicy::{RecheckEdits, Unchanged};
    let mut frozen = Catalog::load(None, &builtins(), &[], Registry::default())
        .freeze("builtin/local-feature")
        .unwrap();
    assert_eq!(restored.pending()[0].checkout_policy(&frozen), Unchanged);
    finish(&mut restored, "hold", json!({"choice":"polish"}));
    let polish = &restored.pending()[0];
    assert_eq!(polish.checkout_policy(&frozen), RecheckEdits);
    frozen.workflow.canonical_id = "project/local-feature".into();
    assert_eq!(polish.checkout_policy(&frozen), Unchanged);
    frozen.workflow.canonical_id = "builtin/local-feature".into();
    frozen.workflow.execution_digest.clear();
    assert_eq!(polish.checkout_policy(&frozen), Unchanged);
    finish(&mut restored, "polish", json!({"choice":"resume"}));
    assert_eq!(restored.pending()[0].input["env"]["MANUAL"], "true");
    finish(
        &mut restored,
        "inspect",
        json!({"exit_code":0,"artifacts":{"candidate":"manual","diff":"fresh","working":"working"}}),
    );
    finish(
        &mut restored,
        "verify",
        json!({"exit_code":65,"stderr":"Build failed","artifacts":{"processes":"failed"}}),
    );
    assert_eq!(restored.pending()[0].invoke_id, "edit");
    assert!(
        restored.pending()[0].input["prompt"]
            .as_str()
            .unwrap()
            .contains("Build failed")
    );
    finish(
        &mut restored,
        "edit",
        json!({"artifacts":{"reply":"retry"}}),
    );
    finish(
        &mut restored,
        "inspect",
        json!({"exit_code":65,"stderr":"wrong files"}),
    );
    assert_eq!(restored.pending()[0].src, "bruk.fail");
}

#[test]
fn targeted_revision_requires_a_regression_and_stale_approval_needs_another_decision() {
    let mut run = implementation();
    for phase in ["infrastructure", "red", "green", "refactor", "integration"] {
        review(&mut run, phase, "clean");
        finish(
            &mut run,
            "checkpoint",
            json!({"exit_code":0,"stdout":phase,"artifacts":{"implementation":phase,"working":"working"}}),
        );
        match phase {
            "infrastructure" => finish(
                &mut run,
                "slice_start",
                json!({"exit_code":0,"artifacts":{"active":"slice"}}),
            ),
            "refactor" => finish(
                &mut run,
                "remaining",
                json!({"exit_code":0,"stdout":"integrate"}),
            ),
            _ => {}
        }
    }
    finish(
        &mut run,
        "review_bundle",
        json!({"exit_code":0,"artifacts":{"summary":"summary","diff":"diff"}}),
    );
    finish(
        &mut run,
        "implementation_review",
        json!({"choice":"approve","review_id":"one"}),
    );
    assert_eq!(run.pending()[0].input["env"]["REVIEW"], "one");
    finish(
        &mut run,
        "approve_local",
        json!({"exit_code":75,"stderr":"checkout changed"}),
    );
    assert!(
        run.pending()[0].input["prompt"]
            .as_str()
            .unwrap()
            .contains("checkout changed")
    );
    finish(
        &mut run,
        "implementation_review",
        json!({"choice":"targeted"}),
    );
    assert_eq!(run.pending()[0].input["revise"], "edit");
    finish(
        &mut run,
        "targeted_review",
        json!({"choice":"request_changes","note":"Check whitespace"}),
    );
    assert_eq!(run.context()["context"]["phase"], "targeted");
    finish(&mut run, "edit", json!({"artifacts":{"reply":"new-test"}}));
    finish(
        &mut run,
        "inspect",
        json!({"exit_code":0,"artifacts":{"candidate":"regression","diff":"test","working":"working"}}),
    );
    finish(
        &mut run,
        "verify",
        json!({"exit_code":0,"artifacts":{"processes":"red"}}),
    );
    assert_eq!(run.pending()[0].invoke_id, "edit");
    assert_eq!(
        run.pending()[0].input["artifact_versions"]["regression"],
        "regression"
    );
    assert_eq!(run.context()["context"]["phase"], "integration");
}
