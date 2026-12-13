//! Attach observations to the authored transitions. Only the interpreter
//! decides which guard passed. Reachability here is exclusively for history.
use crate::{
    NodePath,
    projection::{Projection, StateKind, Transition},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn instrument(view: &Projection, chart: &mut Value) {
    let metadata = super::sites(chart)
        .into_iter()
        .filter(|s| s.kind == super::Kind::Invoke)
        .filter_map(|site| {
            let path = site.state.child(site.value["id"].as_str()?);
            Some((
                path,
                (site.title(chart), site.value["src"].as_str()?.to_owned()),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    let mut groups: BTreeMap<_, Vec<&Transition>> = BTreeMap::new();
    let mut links: BTreeMap<&NodePath, Vec<&NodePath>> = BTreeMap::new();
    for s in &view.states {
        let next = links.entry(&s.path).or_default();
        next.extend(s.initial.iter());
        if s.kind == StateKind::Parallel {
            next.extend(view.children(&s.path).map(|child| &child.path));
        }
        if s.kind == StateKind::Final {
            // Completing a compound state can take its onDone edge. It
            // does not enter the parent again or revisit its initial child.
            let mut parent = s.path.clone();
            while parent.pop().is_some() && !parent.is_empty() {
                next.extend(
                    view.transitions
                        .iter()
                        .filter(|edge| {
                            edge.from == parent
                                && edge.trigger == "onDone"
                                && edge.invoke_id.is_none()
                        })
                        .flat_map(|edge| edge.to.iter()),
                );
                let mut outer = parent.clone();
                outer.pop();
                if view
                    .state(&outer)
                    .is_none_or(|s| s.kind != StateKind::Parallel)
                {
                    break;
                }
            }
        }
    }
    for (index, transition) in view.transitions.iter().enumerate() {
        // Choice and history nodes have targets but no action list.
        // Their destination is visible in the resulting configuration.
        if !matches!(transition.trigger.as_str(), "choice" | "history")
            && let Some(edge) = chart.pointer_mut(&transition.pointer)
            && edge.is_object()
        {
            super::scope::with_action(
                &mut edge["actions"],
                &json!({
                    "type":"@xstate.emit","event":{"type":"bruk.transition","edge":index}
                }),
                false,
            );
        }
        links
            .entry(&transition.from)
            .or_default()
            .extend(&transition.to);
        groups
            .entry((&transition.from, &transition.trigger, &transition.invoke_id))
            .or_default()
            .push(transition);
    }
    for ((source, trigger, _), group) in groups {
        if group.len() < 2 || trigger == "choice" || !group.iter().any(|t| t.guard.is_some()) {
            continue;
        }
        let reachable = |edge: &Transition| {
            let mut pending: Vec<_> = edge.to.iter().collect();
            let mut reached = BTreeSet::new();
            while let Some(state) = pending.pop() {
                if state != source
                    && reached.insert(state.clone())
                    && let Some(next) = links.get(state)
                {
                    pending.extend(next);
                }
            }
            reached
        };
        let branches: Vec<_> = group.iter().map(|t| reachable(t)).collect();
        let mut work = Vec::new();
        for path in view.invocations.values() {
            let mut state = path.clone();
            state.pop();
            if branches.iter().any(|r| r.contains(&state)) {
                work.push((state, path));
            }
        }
        work.sort_by_key(|(state, _)| view.states.iter().position(|s| s.path == *state));
        for (edge, states) in group.into_iter().zip(branches) {
            if edge.to.is_empty() {
                continue;
            }
            let Some(target) = chart
                .pointer_mut(&edge.pointer)
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            for (state, path) in &work {
                if !states.contains(state) {
                    let actions = target.entry("actions").or_insert_with(|| json!([]));
                    if let Some(list) = actions.as_array_mut()
                        && let Some((title, src)) = metadata.get(*path)
                    {
                        list.push(json!({"type":"@xstate.emit","event":{
                            "type":"bruk.skipped","path":path,"branch":source,
                            "title":title,"src":src
                        }}));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        chart::Document,
        machine::{Event, Status},
        registry::Registry,
    };
    use serde_json::json;
    const CASES: &str = r#"
id: choose
context: {round: 0}
initial: check
states:
  check:
    entry: [{type: bruk.increment, params: {field: round}}]
    invoke:
      id: check
      src: bruk.shell
      input: {command: check}
      onDone:
        - guard: {type: bruk.when, params: {expr: 'event.output.exit_code == 0 && context.round < 2'}}
          target: one
        - guard: {type: bruk.when, params: {expr: 'event.output.exit_code <= 1'}}
          target: two
        - target: join
  one:
    invoke: {id: a, src: bruk.gate, onDone: {target: join}}
  two:
    invoke: {id: b, src: bruk.gate, onDone: {target: join}}
  join:
    invoke: {id: shared, src: bruk.gate, onDone: {target: check}}
"#;
    #[test]
    fn repeated_choices_skip_only_work_exclusive_to_other_routes() {
        let doc = Document::parse(CASES).unwrap();
        let mut run = Registry::default()
            .compile(&doc)
            .unwrap()
            .start("r", json!({}), 0)
            .unwrap();
        for (code, expected, skips) in [
            (0, "a", vec!["two/b"]),
            (0, "b", vec!["one/a"]),
            (9, "shared", vec!["one/a", "two/b"]),
        ] {
            let events = run
                .apply(Event::Completed(
                    run.pending()[0].id.clone(),
                    json!({"exit_code":code}),
                ))
                .unwrap();
            let paths: Vec<_> = events
                .iter()
                .filter(|e| e["type"] == "bruk.skipped")
                .map(|e| e["path"].as_str().unwrap())
                .collect();
            assert_eq!(paths, skips);
            for event in events.iter().filter(|e| e["type"] == "bruk.skipped") {
                assert_eq!(event["branch"], "check");
                assert_eq!(event["src"], "bruk.gate");
                assert_eq!(
                    event["title"],
                    event["path"].as_str().unwrap().split('/').next().unwrap()
                );
            }
            assert_eq!(run.pending().len(), 1);
            assert_eq!(run.pending()[0].invoke_id, expected);
            if expected != "shared" {
                run.apply(Event::Completed(run.pending()[0].id.clone(), json!({})))
                    .unwrap();
            }
            assert_eq!(run.pending()[0].invoke_id, "shared");
            run.apply(Event::Completed(run.pending()[0].id.clone(), json!({})))
                .unwrap();
        }
    }
    #[test]
    fn guard_errors_do_not_select_an_else() {
        let doc = Document::parse(&CASES.replace(
            "event.output.exit_code == 0 && context.round < 2",
            "event.output.exit_code",
        ))
        .unwrap();
        let mut run = Registry::default()
            .compile(&doc)
            .unwrap()
            .start("r", json!({}), 0)
            .unwrap();
        run.apply(Event::Completed(
            run.pending()[0].id.clone(),
            json!({"exit_code":1}),
        ))
        .unwrap();
        assert_eq!(run.status(), Status::Error);
        assert!(
            run.error()
                .unwrap()
                .to_string()
                .contains("/guard/params/expr")
        );
        assert!(run.pending().is_empty());
    }

    #[test]
    fn no_matching_guard_stays_for_the_authored_external_event() {
        let yaml = CASES
            .replace("        - target: join", "")
            .replace("  check:\n", "  check:\n    on: {resume: {target: join}}\n");
        let doc = Document::parse(&yaml).unwrap();
        let mut run = Registry::default()
            .compile(&doc)
            .unwrap()
            .start("r", json!({}), 0)
            .unwrap();
        run.apply(Event::Completed(
            run.pending()[0].id.clone(),
            json!({"exit_code":20}),
        ))
        .unwrap();
        assert!(run.pending().is_empty());
        assert_eq!(run.status(), Status::Active);
        run.apply(Event::External(json!({"type":"resume"})))
            .unwrap();
        assert_eq!(run.pending()[0].invoke_id, "shared");
    }

    #[test]
    fn reaching_a_final_state_does_not_skip_earlier_work() {
        let doc = Document::parse(
            r#"
id: retry
initial: once
states:
  once:
    invoke: {id: start, src: bruk.gate, onDone: {target: check}}
  check:
    invoke:
      id: check
      src: bruk.shell
      input: {command: test}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          actions: [{type: bruk.assign, params: {field: valid, value: true}}]
          target: done
        - target: failed
  failed:
    invoke: {id: fail, src: bruk.fail, input: {message: failure}}
  done: {type: final}
"#,
        )
        .unwrap();
        let machine = Registry::default().compile(&doc).unwrap();
        for (code, expected) in [(1, vec![]), (0, vec!["failed/fail"])] {
            let mut run = machine.start("r", json!({}), 0).unwrap();
            run.apply(Event::Completed(run.pending()[0].id.clone(), json!({})))
                .unwrap();
            let events = run
                .apply(Event::Completed(
                    run.pending()[0].id.clone(),
                    json!({"exit_code":code}),
                ))
                .unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter_map(|e| e["path"].as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}
