//! Keep the manual on the same loading and execution path as project YAML.
//! Bind shipped operations, but never call a provider or run a user's command.
use factory_workflow_runtime::session::Session;
use factory_workflows::{
    catalog::{Catalog, builtins},
    machine::{Event, Status},
    registry::Registry,
};
use serde_json::{Value, json};

fn examples() -> (Catalog, Registry) {
    let mut registry = Registry::default();
    for module in factory_modules::offline_builtin_modules() {
        let manifest = module.manifest();
        for operation in module.step_handlers() {
            registry
                .module(
                    manifest.id.clone(),
                    &operation.descriptor(),
                    &manifest.capabilities,
                )
                .unwrap();
        }
    }
    let mut definitions = builtins();
    let mut ids = vec![];
    for page in [
        include_str!("../../../../man/workflows/statecharts.md"),
        include_str!("../../../../man/workflows/module-steps.md"),
        include_str!("../../../../man/modules/step-types.md"),
        include_str!("../../../../man/projects/definitions.md"),
        include_str!("../../../../man/agents/mcp-servers.md"),
        include_str!("../../../../man/agents/subagents.md"),
    ] {
        for block in page.split("```yaml\n").skip(1) {
            let yaml = block.split_once("```").unwrap().0;
            // Other examples include Markdown front matter and field fragments.
            if !yaml.starts_with("id: ") || !yaml.contains("\nstates:") {
                continue;
            }
            let id = yaml.lines().next().unwrap().trim_start_matches("id: ");
            definitions = definitions.with_workflow(id, yaml);
            ids.push(id);
        }
    }
    assert_eq!(ids.len(), 12);
    let catalog = Catalog::load(None, &definitions, &[], registry.clone());
    assert!(catalog.diagnostics.is_empty(), "{:#?}", catalog.diagnostics);
    for id in ids {
        catalog.freeze(id).unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    (catalog, registry)
}

fn complete(run: &mut Session, name: &str, data: Value) {
    let work = run
        .execution
        .pending()
        .iter()
        .find(|w| w.invoke_id == name)
        .unwrap_or_else(|| panic!("Expected {name}"))
        .id
        .clone();
    run.apply(Event::Completed(work, data)).unwrap();
}

#[test]
fn manual_machines_bind_and_route_actual_outcomes() {
    let (catalog, registry) = examples();
    let start = |id: &str| {
        Session::start(catalog.freeze(id).unwrap(), &registry, id, json!({}), 0).unwrap()
    };

    let mut review = start("revision");
    complete(
        &mut review,
        "frontend_review",
        json!({"choice":"request_changes", "output":"fix it"}),
    );
    assert_eq!(
        review.execution.pending()[0].input["prompt"],
        "Address this review note: fix it"
    );
    complete(&mut review, "revise_ui", json!({"output":"fixed"}));
    complete(
        &mut review,
        "frontend_review",
        json!({"choice":"approve", "output":"ok"}),
    );
    assert_eq!(review.execution.status(), Status::Done);

    let mut plan = start("plan_review");
    for (draft, choice) in [("draft", "request_changes"), ("revision", "approve")] {
        assert_eq!(plan.execution.pending()[0].input["conversation"], true);
        complete(&mut plan, "planner", json!({"output":draft}));
        complete(&mut plan, "reviewer", json!({"output":"critique"}));
        let gate = &plan.execution.pending()[0];
        assert_eq!(gate.input["revise"], "planner");
        let prompt = gate.input["prompt"].as_str().unwrap();
        assert!(prompt.contains(draft) && prompt.contains("critique"));
        complete(
            &mut plan,
            "review",
            json!({"choice":choice, "note":"more detail"}),
        );
    }
    assert_eq!(plan.execution.status(), Status::Done);

    let mut lanes = start("reviews");
    complete(&mut lanes, "backend_review", json!({"output":"second"}));
    complete(&mut lanes, "frontend_review", json!({"output":"first"}));
    assert_eq!(
        lanes.execution.pending()[0].input["prompt"],
        "UI: first / API: second"
    );

    let mut retry = start("retry-check");
    complete(&mut retry, "run_check", json!({"exit_code":1}));
    assert!(retry.execution.pending().is_empty());
    assert!(retry.execution.next_deadline().is_some());
}

/// The page on project definitions shows how an agent pins a version of a model (BRUK-909), in an
/// agent file that keeps its effort.
#[test]
fn the_manual_shows_an_agent_pinned_to_a_model_version() {
    let page = include_str!("../../../../man/projects/definitions.md");
    let pinned = page
        .split("```")
        .skip(1)
        .step_by(2)
        .find(|block| block.lines().any(|line| line == "model: claude-opus-5-5"))
        .expect("an example with `model: claude-opus-5-5`");
    assert!(
        pinned
            .lines()
            .any(|line| line.starts_with("reasoning_effort: ")),
        "{pinned}"
    );
}
