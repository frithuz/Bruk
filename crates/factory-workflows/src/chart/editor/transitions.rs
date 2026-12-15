//! Edges are addressed at their exact authored site, never by target or
//! label. Two transitions may have the same trigger, guard and destination.

use super::*;
use crate::{
    chart::child,
    registry::{Kind, sites},
};
use serde_json::json;

impl Editor {
    /// The trigger uses the same vocabulary as the diagram, such as
    /// `on/submit`, `after/1s`, `always`, or an invocation's `onDone`.
    pub fn add_transition(
        &mut self,
        owner: &str,
        trigger: &str,
        target: &str,
    ) -> Result<(), Diagnostic> {
        let trigger_ptr = match trigger.split_once('/') {
            Some((kind @ ("on" | "after"), key)) if !key.trim().is_empty() => {
                child(&child(owner, kind), key)
            }
            None if matches!(
                trigger,
                "always" | "onDone" | "onError" | "onTimeout" | "choice"
            ) =>
            {
                child(owner, trigger)
            }
            _ => {
                return Err(self
                    .document()
                    .diagnostic(owner, "Specify an event or a delay"));
            }
        };
        if target.trim().is_empty() {
            return Err(self
                .document()
                .diagnostic(&trigger_ptr, "Specify a target state"));
        }
        if !sites(self.document().machine()).iter().any(|s| {
            s.pointer == owner
                && (s.kind == Kind::State
                    || s.kind == Kind::Invoke
                        && matches!(trigger, "onDone" | "onError" | "onTimeout"))
        }) {
            return Err(self
                .document()
                .diagnostic(owner, "Select a state or invocation for this trigger"));
        }
        self.edit(|doc| doc.append_object(&trigger_ptr, json!({"target":target})))
    }

    /// A guard belongs to the transition, so moving it also moves the
    /// actions, description and comments. Never reorder unlike triggers.
    pub fn reorder_transition(&mut self, pointer: &str, to: usize) -> Result<(), Diagnostic> {
        if let Some((group, index)) = pointer.rsplit_once('/')
            && self
                .projection()
                .transitions
                .iter()
                .any(|edge| edge.pointer == pointer)
            && self
                .document()
                .machine()
                .pointer(group)
                .is_some_and(Value::is_array)
            && let Ok(from) = index.parse::<usize>()
        {
            return self.edit(|doc| doc.reorder(group, from, to));
        }
        Err(self
            .document()
            .diagnostic(pointer, "Choose an ordered transition alternative"))
    }

    /// Removing the last item also removes the array. Empty invoke lists
    /// and transitions with no alternatives are invalid MachineJSON.
    pub fn remove_item(&mut self, pointer: &str) -> Result<(), Diagnostic> {
        let at = pointer
            .rsplit_once('/')
            .map(|(parent, _)| parent)
            .filter(|p| {
                self.document()
                    .authored()
                    .pointer(p)
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.len() == 1)
                    && self.document().authored().pointer(pointer).is_some()
            })
            .unwrap_or(pointer);
        self.edit(|doc| {
            let mut next = doc.delete(at)?;
            // A step's shared ID lives at the root and its completion on
            // the owning state. Neither has a canvas control once the
            // invocation is gone. Keep their deletion in this undo step.
            let affected = sites(doc.machine()).into_iter().filter(|site| {
                site.kind == Kind::Invoke
                    && site
                        .pointer
                        .strip_prefix(at)
                        .is_some_and(|s| s.is_empty() || s.starts_with('/'))
            });
            for site in affected {
                let Some(id) = site.value["id"].as_str() else {
                    continue;
                };
                let Some((state, _)) = site.pointer.rsplit_once("/invoke") else {
                    continue;
                };
                for path in [
                    child(
                        "/meta/bruk/telemetry/steps",
                        &site.state.child(id).to_string(),
                    ),
                    child(&format!("{state}/meta/bruk/on_completion"), id),
                ] {
                    if next.authored().pointer(&path).is_some() {
                        next = next.delete(&path)?;
                    }
                }
            }
            Ok(next)
        })
    }

    /// Initialize new counters explicitly and keep any existing initial
    /// value. Incrementing or resetting is still an authored action.
    pub fn add_action(&mut self, at: &str, action: &str, field: &str) -> Result<(), Diagnostic> {
        let mut spec = json!({"type":action,"params":{"field":field}});
        if action == "bruk.assign" {
            spec["params"]["value"] = json!(null);
        }
        crate::registry::helpers::Action::parse(&spec)
            .map_err(|e| self.document().diagnostic(at, e))?;
        self.edit(|doc| {
            let counter = field
                .split('.')
                .fold("/context".to_owned(), |at, key| child(&at, key));
            let doc = if action == "bruk.increment" && doc.machine().pointer(&counter).is_none() {
                doc.set(&counter, json!(0))?
            } else {
                doc.clone()
            };
            if doc.authored().pointer(at).is_none() {
                doc.set(at, json!([spec]))
            } else {
                doc.append_object(at, spec)
            }
        })
    }

    pub fn add_backoff(&mut self, name: &str, field: &str) -> Result<(), Diagnostic> {
        let at = child("/meta/bruk/delays", name);
        if name.trim().is_empty() || self.document().authored().pointer(&at).is_some() {
            return Err(self
                .document()
                .diagnostic(&at, "Specify a unique delay name"));
        }
        let spec =
            json!({"type":"bruk.backoff","params":{"field":field,"base_ms":1000,"max_ms":30000}});
        crate::registry::helpers::Backoff::parse(&spec)
            .map_err(|e| self.document().diagnostic(&at, e))?;
        self.set(&at, spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chart::Document, machine::Event};

    fn open() -> Editor {
        let doc = Document::parse(
            r#"
id: release
initial: task
states:
  task:
    invoke:
      id: build
      src: bruk.shell
      input: {command: build}
  wait: {}
  accept: {type: final}
  reject: {type: final}
"#,
        )
        .unwrap();
        Editor::new(doc, &Registry::default())
    }

    #[test]
    fn reordering_overlapping_guards_changes_the_outcome_after_reopening() {
        let mut e = open();
        let ptr = "/states/task/invoke";
        for target in ["accept", "reject", "accept"] {
            e.add_transition(ptr, "onDone", target).unwrap();
        }
        for (i, expr) in ["event.output.exit_code == 0", "event.output.exit_code < 2"]
            .iter()
            .enumerate()
        {
            e.set(
                &format!("{ptr}/onDone/{i}/guard"),
                json!({"type":"bruk.when","params":{"expr":expr}}),
            )
            .unwrap();
        }
        e.set(&format!("{ptr}/onDone/1/description"), json!("overlaps"))
            .unwrap();
        let evaluate = |e: &Editor| {
            let doc = Document::parse(e.source()).unwrap();
            let mut run = e
                .registry()
                .compile(&doc)
                .unwrap()
                .start("test", json!({}), 0)
                .unwrap();
            run.apply(Event::Completed(
                run.pending()[0].id.clone(),
                json!({"exit_code":0}),
            ))
            .unwrap();
            run.active_states().join(",")
        };
        assert!(evaluate(&e).contains("accept"));
        let before = e.source().to_owned();
        e.reorder_transition(&format!("{ptr}/onDone/1"), 0).unwrap();
        assert!(evaluate(&e).contains("reject"));
        assert_eq!(
            e.document()
                .description(&format!("{ptr}/onDone/0"))
                .unwrap()
                .0,
            "overlaps"
        );
        e.undo();
        assert_eq!(e.source(), before);
        e.redo();
        assert!(evaluate(&e).contains("reject"));
        e.remove_item(&format!("{ptr}/onDone/0")).unwrap();
        assert!(evaluate(&e).contains("accept"));
    }

    #[test]
    fn explicit_attempts_delays_and_timeout_keep_units_and_condition_groups() {
        let mut e = open();
        let ptr = "/states/task/invoke";
        e.add_action("/states/task/entry", "bruk.increment", "attempt")
            .unwrap();
        e.add_transition(ptr, "onDone", "accept").unwrap();
        e.set(&format!("{ptr}/onDone/guard"),json!({"type":"bruk.when","params":{"expr":"(event.output.exit_code == 0 || event.output.exit_code == 2) && context.attempt <= 3"}})).unwrap();
        e.add_transition(ptr, "onDone", "wait").unwrap();
        e.set(
            &format!("{ptr}/onDone/1/guard"),
            json!({"type":"bruk.attempts_left","params":{"field":"attempt","limit":3}}),
        )
        .unwrap();
        e.add_transition(ptr, "onDone", "reject").unwrap();
        e.add_transition(ptr, "onError", "reject").unwrap();
        e.add_transition(ptr, "onTimeout", "reject").unwrap();
        e.set(&format!("{ptr}/timeout"), json!("5s")).unwrap();
        e.add_backoff("pause", "attempt").unwrap();
        e.add_transition("/states/wait", "after/pause", "task")
            .unwrap();
        let doc = Document::parse(e.source()).unwrap();
        let mut run = e
            .registry()
            .compile(&doc)
            .unwrap()
            .start("test", json!({}), 0)
            .unwrap();
        assert_eq!(run.next_deadline(), Some(5000));
        run.apply(Event::Completed(
            run.pending()[0].id.clone(),
            json!({"exit_code":1}),
        ))
        .unwrap();
        assert_eq!(run.next_deadline(), Some(1000));
        run.apply(Event::Time(1000)).unwrap();
        run.apply(Event::Completed(
            run.pending()[0].id.clone(),
            json!({"exit_code":2}),
        ))
        .unwrap();
        assert!(run.active_states().iter().any(|s| s.contains("accept")));
        let before = e.source().to_owned();
        e.set("/meta/bruk/delays/pause/params/base_ms", json!(-1))
            .unwrap();
        assert!(!e.errors().is_empty());
        e.undo();
        assert_eq!(e.source(), before);
    }
}
