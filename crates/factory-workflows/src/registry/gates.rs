//! A gate is a pending invocation. Only the machine handles its result.
//! Stop and operational holds have no representation as an answer.
use crate::{
    GateAnswer,
    machine::{Event, Work},
};
use serde_json::json;

impl Work {
    /// A local join key for the decision and its files. A gate without a
    /// file declaration retains its original output shape.
    pub fn review_id(&self) -> Option<&str> {
        (self.src == "bruk.gate" && self.input.get("artifacts").is_some())
            .then_some(self.id.attempt.as_str())
    }

    pub fn gate_id(&self) -> Option<String> {
        (self.src == "bruk.gate").then(|| format!("{}:gate:{}", self.id.run_id, self.id.attempt))
    }

    /// Local feature asks the operator to edit the checkout *while*
    /// the polish gate waits. Its sole action runs a new inspection,
    /// verification and review. Match the shipped execution definition,
    /// never a project title, prompt, or a choice ID alone.
    pub fn checkout_policy(
        &self,
        frozen: &crate::frozen::Frozen,
    ) -> crate::changes::CheckoutPolicy {
        use crate::changes::CheckoutPolicy;
        static LOCAL_FEATURE: std::sync::LazyLock<Option<String>> =
            std::sync::LazyLock::new(|| {
                crate::chart::Document::parse(include_str!(
                    "../../builtins/charts/local-feature.yaml"
                ))
                .ok()
                .map(|doc| doc.digest())
            });
        if self.src == "bruk.gate"
            && self.id.path.ids() == ["polish", "polish"]
            && self.review_id().is_none()
            && matches!(self.input["choices"].as_array().map(Vec::as_slice), Some([only]) if only["id"] == "resume")
            && frozen.workflow.canonical_id == "builtin/local-feature"
            && LOCAL_FEATURE.as_ref() == Some(&frozen.workflow.execution_digest)
        {
            CheckoutPolicy::RecheckEdits
        } else {
            CheckoutPolicy::Unchanged
        }
    }

    /// A live or restored occurrence accepts exactly the same choices.
    /// Lane choices come from the settled results of a completed join.
    pub fn answer_gate(
        &self,
        gate_id: &str,
        answer: &GateAnswer,
        eligible_lanes: &[String],
    ) -> Result<Event, String> {
        if self.gate_id().as_deref() != Some(gate_id) {
            return Err("Gate is not waiting for this answer".into());
        }
        let choices = &self.input["choices"];
        let (id, note) = match answer {
            GateAnswer::Approve { note } if choices.is_null() => ("approve", note),
            GateAnswer::RequestChanges { note } if choices.is_null() => ("request_changes", note),
            GateAnswer::Choice { id, note }
                if choices
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["id"] == *id))
                    || (choices == "lanes"
                        && self.input["lanes"].as_array().map_or_else(
                            || eligible_lanes.contains(id),
                            |options| {
                                options
                                    .iter()
                                    .any(|lane| lane["id"] == *id && lane["status"] == "ok")
                            },
                        )) =>
            {
                (id.as_str(), note)
            }
            _ => return Err("This gate did not offer that choice".into()),
        };
        let note = note.as_deref().unwrap_or_default();
        let mut result = json!({
            "choice":id,"output":note,"note":note,"exit_code":0,"status":"completed"
        });
        if let Some(reference) = self.review_id() {
            result["review_id"] = json!(reference);
        }
        Ok(Event::Completed(self.id.clone(), result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chart::Document,
        machine::{Machine, Status},
        registry::Registry,
    };
    use serde_json::Value;
    fn machine(revision: &str) -> Machine {
        let yaml = r#"
id: test
initial: gate
states:
  gate:
    invoke:
      id: review
      src: bruk.gate
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: REVISION
        - target: approved
      onError: {target: unavailable}
  revise:
    invoke:
      id: polish
      src: bruk.agent
      input: {prompt: "{{ event.output.note }}"}
      onDone: {target: gate}
  approved: {type: final}
  declined: {type: final}
  unavailable: {type: final}
"#
        .replace("REVISION", revision);
        Registry::default()
            .compile(&Document::parse(&yaml).unwrap())
            .unwrap()
    }
    #[test]
    fn the_same_answer_can_revise_or_end_without_a_post() {
        for revision in ["revise", "declined"] {
            let machine = machine(revision);
            let start = machine.start("id", Value::Null, 0).unwrap();
            let gate = &start.pending()[0];
            let key = gate.gate_id().unwrap();
            let decision = gate
                .answer_gate(
                    &key,
                    &GateAnswer::RequestChanges {
                        note: Some("Use smaller steps".into()),
                    },
                    &[],
                )
                .unwrap();
            let mut run = machine.restore(&start.checkpoint()).unwrap();
            assert_eq!(run.pending()[0].gate_id().unwrap(), key);
            run.apply(decision.clone()).unwrap();
            assert_eq!(run.value(), revision);
            if revision == "revise" {
                let work = &run.pending()[0];
                assert_eq!(work.input["prompt"], "Use smaller steps");
                run.apply(Event::Completed(work.id.clone(), json!({})))
                    .unwrap();
                assert!(run.apply(decision).is_err());
                let current = &run.pending()[0];
                assert_ne!(current.gate_id(), Some(key));
                let answer = current
                    .answer_gate(
                        &current.gate_id().unwrap(),
                        &GateAnswer::Approve { note: None },
                        &[],
                    )
                    .unwrap();
                run.apply(answer).unwrap();
                assert_eq!(run.value(), "approved");
            }
            assert_eq!(run.status(), Status::Done);
            let mut unavailable = machine.restore(&start.checkpoint()).unwrap();
            unavailable
                .apply(Event::Failed(
                    gate.id.clone(),
                    json!({"message":"cannot open"}),
                ))
                .unwrap();
            assert_eq!(unavailable.value(), "unavailable");
        }
    }

    #[test]
    fn concurrent_gates_cannot_answer_each_other() {
        let doc = Document::parse(
            r#"
id: pair
type: parallel
states:
  left:
    invoke: {id: left, src: bruk.gate}
  right:
    invoke:
      id: right
      src: bruk.gate
      input: {choices: [{id: ship, label: Ship}]}
"#,
        )
        .unwrap();
        let mut run = Registry::default()
            .compile(&doc)
            .unwrap()
            .start("pair", Value::Null, 0)
            .unwrap();
        let a = run.pending()[0].clone();
        let b = run.pending()[1].clone();
        let choice = GateAnswer::Choice {
            id: "ship".into(),
            note: Some("today".into()),
        };
        assert!(b.answer_gate(&a.gate_id().unwrap(), &choice, &[]).is_err());
        assert!(a.answer_gate(&a.gate_id().unwrap(), &choice, &[]).is_err());
        let event = b.answer_gate(&b.gate_id().unwrap(), &choice, &[]).unwrap();
        run.apply(event.clone()).unwrap();
        assert!(run.apply(event).is_err());
        assert_eq!(run.pending(), [a]);
    }
}
