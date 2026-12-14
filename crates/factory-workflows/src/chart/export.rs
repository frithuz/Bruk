//! A full export is the authored JSON tree. An inspection export is built
//! from scratch. Even state keys, event names and guard names can be private.
use super::{Diagnostic, Document};
use crate::{
    projection::{Projection, StateKind},
    registry::sites,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportFormat {
    XState,
    Full,
}

impl Document {
    /// Export one definition. No catalog, compiled bindings or run data are needed.
    pub fn export_json(&self, format: ExportFormat) -> Result<Value, Diagnostic> {
        self.validate()?;
        if format == ExportFormat::Full {
            return Ok(self.authored().clone());
        }

        let graph = Projection::structure(self, &sites(self.machine()));
        let alias = |path| format!("s{}", graph.ordinal(path));
        let state_value = |i: usize| self.machine().pointer(&graph.states[i].pointer).unwrap();
        let mut nodes = Vec::with_capacity(graph.states.len());
        for (index, state) in graph.states.iter().enumerate() {
            let raw = state_value(index);
            let mut node = json!({"id": format!("s{index}")});
            match state.kind {
                StateKind::Parallel => node["type"] = json!("parallel"),
                StateKind::Final => node["type"] = json!("final"),
                StateKind::History => {
                    node["type"] = json!("history");
                    if raw["history"] == "deep" {
                        node["history"] = json!("deep");
                    }
                }
                // Choice alternatives become explicit events, just like guards.
                StateKind::Atomic | StateKind::Compound | StateKind::Choice => {}
            }
            if let Some(path) = &state.initial {
                node["initial"] = json!(alias(path));
            } else if raw.get("initial").is_some() {
                return Err(self.diagnostic(&state.pointer, "Cannot map the initial state"));
            }
            if raw.get("route").is_some() {
                return Err(self.diagnostic(&state.pointer, "Cannot export a dynamic route"));
            }
            nodes.push(node);
        }

        // Give each alternative its own event. A tool can explore every route
        // without installing a provider, evaluating a guard or starting a timer.
        for (i, edge) in graph.transitions.iter().enumerate() {
            let from = graph.ordinal(&edge.from);
            let node = &mut nodes[from];
            let raw = self.machine().pointer(&edge.pointer).unwrap();
            let mut transition = json!({});
            if let Some(target) = raw.get("target") {
                let count = target.as_array().map_or(1, Vec::len);
                if count != edge.to.len() {
                    return Err(self.diagnostic(&edge.pointer, "Cannot map a transition target"));
                }
                let targets = edge
                    .to
                    .iter()
                    .map(|p| format!("#{}", alias(p)))
                    .collect::<Vec<_>>();
                transition["target"] = if target.is_array() {
                    json!(targets)
                } else {
                    json!(targets[0])
                };
            }
            if raw["reenter"] == true {
                transition["reenter"] = json!(true);
            }
            let kind = match edge.trigger.split('/').next().unwrap() {
                "history" => {
                    node["target"] = transition["target"].take();
                    continue;
                }
                // beta.12 accepts invoke.onDone but rejects state.onDone in
                // machineFromJSON. Match the internal event to this parent only.
                "onDone"
                    if edge.invoke_id.is_none()
                        && edge.guard.is_none()
                        && state_value(from)["onDone"]
                            .as_array()
                            .is_none_or(|a| a.len() == 1) =>
                {
                    transition["matches"] = json!({"stateId": alias(&edge.from)});
                    node["on"]["xstate.done.state"] = transition;
                    continue;
                }
                "onDone" => "done",
                "onError" => "error",
                "onTimeout" => "timeout",
                "onSnapshot" => "snapshot",
                "onRejection" => "rejection",
                "after" => "after",
                "always" => "always",
                "choice" => "choice",
                _ => "event",
            };
            node["on"][format!("{kind}_{}", i + 1)] = transition;
        }

        // Children follow parents in source order. Assemble each subtree once
        // and insert siblings in their original order, including parallel lanes.
        for (index, state) in graph.states.iter().enumerate().rev() {
            if let Some(children) = state_value(index)["states"].as_object() {
                for key in children.keys() {
                    let child = graph.ordinal(&state.path.child(key));
                    let value = nodes[child].take();
                    nodes[index]["states"][format!("s{child}")] = value;
                }
            }
        }
        Ok(nodes[0].take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_rebuilds_only_structure_while_full_keeps_authored_data() {
        let source = r##"# note_PRIVATE
id: chart_PRIVATE
description: description_PRIVATE
meta:
  bruk:
    inputs: {input_PRIVATE: {default: default_PRIVATE}}
context: {credential: token_PRIVATE, path: /path_PRIVATE, run: {snapshot: snapshot_PRIVATE, diff: diff_PRIVATE}}
initial: first_PRIVATE
states:
  first_PRIVATE:
    on: {event_PRIVATE: {target: first_PRIVATE, reenter: true}}
    invoke:
      id: call_PRIVATE
      src: bruk.shell
      input: {command: command_PRIVATE, env: {KEY: key_PRIVATE}}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.stdout == 'guard_PRIVATE'"}}
          actions: [{type: bruk.assign, params: {field: field_PRIVATE, value: value_PRIVATE}}]
          target: '#approved_PRIVATE'
        - target: second_PRIVATE
  second_PRIVATE:
    invoke:
      id: agent_PRIVATE
      src: bruk.agent
      input: {agent: role_PRIVATE, prompt: prompt_PRIVATE, $description: note_PRIVATE}
      onDone: {target: finish_PRIVATE}
  finish_PRIVATE: {id: approved_PRIVATE, type: final}
output: {field_PRIVATE: output_PRIVATE}
"##;
        let doc = Document::parse(source).unwrap();
        let full = doc.export_json(ExportFormat::Full).unwrap();
        assert_eq!(&full, doc.authored());
        assert_eq!(
            full["states"]["second_PRIVATE"]["invoke"]["input"]["$description"],
            "note_PRIVATE"
        );
        let diagram = doc.export_json(ExportFormat::XState).unwrap();
        assert_eq!(
            diagram,
            json!({
                "id":"s0", "initial":"s1", "states":{
                    "s1":{"id":"s1","on":{
                        "event_1":{"target":"#s1","reenter":true},
                        "done_2":{"target":"#s3"},
                        "done_3":{"target":"#s2"}
                    }},
                    "s2":{"id":"s2","on":{"done_4":{"target":"#s3"}}},
                    "s3":{"id":"s3","type":"final"}
                }
            })
        );
        let changed = Document::parse(&source.replace("PRIVATE", "OTHER")).unwrap();
        assert_eq!(
            changed
                .export_json(ExportFormat::XState)
                .unwrap()
                .to_string(),
            diagram.to_string()
        );
        assert_eq!(doc.source(), source);
    }

    #[test]
    fn nested_targets_and_parent_completion_use_the_resolved_ids() {
        let doc = Document::parse(
            r#"
id: root
initial: {target: group}
states:
  group:
    initial: wait
    onDone: [{target: end}]
    states:
      wait:
        after: {5s: {target: done}}
        on: {again: {actions: [{type: bruk.reset, params: {field: count}}]}}
      done: {type: final}
  end: {type: final}
"#,
        )
        .unwrap();
        let diagram = doc.export_json(ExportFormat::XState).unwrap();
        let group = &diagram["states"]["s1"];
        assert_eq!(group["initial"], "s2");
        assert_eq!(
            group["on"]["xstate.done.state"],
            json!({"target":"#s4","matches":{"stateId":"s1"}})
        );
        assert_eq!(
            group["states"]["s2"]["on"],
            json!({"event_2":{},"after_3":{"target":"#s3"}})
        );
    }
}
