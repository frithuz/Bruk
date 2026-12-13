use super::*;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflows::{catalog::Catalog, frozen::Frozen, machine::Event, registry::Registry};
use serde_json::{Value, json};

fn freeze(source: &str) -> Frozen {
    load(DefinitionBundle::new().with_workflow("flow", source))
}

fn load(bundle: DefinitionBundle) -> Frozen {
    Catalog::load(None, &bundle, &[], Registry::default())
        .freeze("flow")
        .unwrap()
}

fn start(frozen: &Frozen) -> Execution {
    Execution::start(frozen.clone(), &Registry::default(), "r", json!({}), 0).unwrap()
}

fn agents(work: Vec<PlannedWork>) -> Vec<String> {
    work.into_iter()
        .filter(|w| w.src == "bruk.agent")
        .map(|w| w.path.to_string())
        .collect()
}

fn answer(run: &mut Execution, value: Value) {
    let id = run.pending()[0].id.clone();
    run.apply(Event::Completed(id, value)).unwrap();
}

const CHOICE: &str = r#"
id: flow
initial: choose
states:
  choose:
    invoke:
      id: select
      src: bruk.gate
      input:
        choices: [{id: docs, label: Documentation}, {id: code, label: Code}]
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'docs'"}}
          target: writing
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'code'"}}
          target: editing
        - target: invalid
      onError: {target: rescue}
  writing:
    invoke:
      id: document
      src: bruk.agent
      input: {prompt: Document, provider: docs}
      onDone: {target: review}
  editing:
    invoke:
      id: implement
      src: bruk.agent
      input: {prompt: Code, provider: code}
      onDone: {target: review}
  review:
    invoke:
      id: summarize
      src: bruk.agent
      input: {prompt: Review, provider: review}
      onDone: {target: done}
  done: {type: final}
  invalid: {type: final}
  rescue:
    invoke: {id: recover, src: bruk.agent, input: {prompt: Recover, provider: rescue}}
"#;

#[test]
fn check_shared_successors_then_check_only_selected_case_with_live_availability() {
    let frozen = freeze(CHOICE);
    let mut run = start(&frozen);
    let check = |available: &'static str| {
        move |work: &PlannedWork| {
            if work.input["provider"] == available || work.input["provider"] == "review" {
                Ok(())
            } else {
                Err(work.path.to_string())
            }
        }
    };
    let initial = frozen.planned_work(&Registry::default(), &[]).unwrap();
    assert_eq!(agents(initial), ["review/summarize"]);
    assert_eq!(agents(run.planned_work().unwrap()), ["review/summarize"]);
    run.preflight_agents(check("none")).unwrap();
    assert_eq!(
        run.preflight_agents(|job| Err(job.path.to_string())),
        Err("review/summarize".into())
    );
    answer(&mut run, json!({"choice":"docs"}));
    assert_eq!(
        run.preflight_agents(check("code")),
        Err("writing/document".into())
    );
    let reopened = Execution::resume(frozen, &Registry::default(), &run.snapshot()).unwrap();
    reopened.preflight_agents(check("docs")).unwrap();
    assert_eq!(
        agents(reopened.planned_work().unwrap()),
        ["writing/document", "review/summarize"]
    );
}

#[test]
fn handler_work_counts_only_after_failure() {
    let mut run = start(&freeze(CHOICE));
    run.apply(Event::Failed(run.pending()[0].id.clone(), json!("failed")))
        .unwrap();
    assert_eq!(agents(run.planned_work().unwrap()), ["rescue/recover"]);
}

#[test]
fn default_approval_and_passing_command_skip_optional_revisions_and_failure() {
    let frozen = freeze(
        r#"
id: flow
initial: test
states:
  test:
    invoke:
      id: check
      src: bruk.shell
      input: {command: check}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code != 0}}
          target: revise
        - target: gate
  gate:
    invoke:
      id: answer
      src: bruk.gate
      onDone:
        - guard: {type: bruk.when, params: {expr: "steps.answer.choice == 'approve' && event.output.status == 'completed'"}}
          target: submit
        - target: revise
  revise:
    invoke: {id: revise_work, src: bruk.agent, input: {prompt: Edit}, onDone: {target: test}}
  submit:
    invoke: {id: publish, src: bruk.agent, input: {prompt: Submit}, onDone: {target: done}}
  done: {type: final}
"#,
    );
    let mut run = start(&frozen);
    assert_eq!(agents(run.planned_work().unwrap()), ["submit/publish"]);
    answer(&mut run, json!({"exit_code":1}));
    assert_eq!(
        agents(run.planned_work().unwrap()),
        ["revise/revise_work", "submit/publish"]
    );
    answer(&mut run, json!({}));
    assert_eq!(agents(run.planned_work().unwrap()), ["submit/publish"]);
}

#[test]
fn active_composite_frames_and_parallel_completion_use_frozen_definitions() {
    let source = r#"
id: flow
initial: workers
states:
  workers:
    type: parallel
    states:
      left:
        initial: call
        states:
          call: {invoke: {id: nested, src: composite/team, onDone: {target: done}}}
          done: {type: final}
      right:
        initial: call
        states:
          call: {invoke: {id: other, src: bruk.agent, input: {prompt: Another}, onDone: {target: done}}}
          done: {type: final}
    onDone: {target: wrap}
  wrap: {invoke: {id: close, src: bruk.agent, input: {prompt: Wrap}}}
"#;
    let child = r#"
id: team
initial: first
states:
  first: {invoke: {id: write, src: bruk.agent, input: {prompt: Write}, onDone: {target: second}}}
  second: {invoke: {id: edit, src: bruk.agent, input: {prompt: Edit}, onDone: {target: done}}}
  done: {type: final}
"#;
    let frozen = load(
        DefinitionBundle::new()
            .with_workflow("flow", source)
            .with_composite("team", child),
    );
    let mut run = start(&frozen);
    let before = agents(run.planned_work().unwrap());
    assert_eq!(before.len(), 4, "{before:?}");
    for id in ["write", "other"] {
        let job = run.pending().iter().find(|w| w.invoke_id == id).unwrap();
        run.apply(Event::Completed(job.id.clone(), json!({})))
            .unwrap();
    }
    let mut changed = Registry::default();
    let edited =
        factory_workflows::chart::Document::parse(&child.replace("edit,", "rewritten,")).unwrap();
    changed.composite("team", "builtin/team", &edited).unwrap();
    let run = Execution::resume(frozen, &changed, &run.snapshot()).unwrap();
    let mut planned = agents(run.planned_work().unwrap());
    planned.sort();
    assert_eq!(
        planned,
        ["workers/left/call/nested/second/edit", "wrap/close"]
    );
}

#[test]
fn endless_yielding_cycles_have_a_finite_forced_prefix() {
    let run = start(&freeze(
        r#"
id: flow
initial: gate
states:
  gate: {invoke: {id: again, src: bruk.gate, onDone: {target: work}}}
  work: {invoke: {id: review, src: bruk.agent, input: {prompt: Ask}, onDone: {target: gate}}}
"#,
    ));
    assert_eq!(agents(run.planned_work().unwrap()), ["work/review"]);
}
