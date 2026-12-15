//! Restructure a subtree without changing the identity of its work. A
//! copied invocation gets a new ID and leaves existing consumers intact.

use super::{states::parent, *};
use crate::{
    chart::child,
    expressions::{Expression, Template},
    projection::StateKind,
    registry::{Kind, sites},
};
use serde_json::json;

impl Editor {
    pub fn move_state(
        &mut self,
        path: &NodePath,
        destination: &NodePath,
    ) -> Result<(), Diagnostic> {
        let source = self.state_pointer(path)?;
        let dest = self.state_pointer(destination)?;
        let Some(key) = path.id() else {
            return Err(self.document().diagnostic(&source, "Select a child state"));
        };
        if destination == path || destination.is_within(path) {
            return Err(self
                .document()
                .diagnostic(&source, "A state cannot contain itself"));
        }
        if &parent(path) == destination {
            return Ok(());
        }
        if self
            .projection()
            .state(&parent(path))
            .and_then(|s| s.initial.as_ref())
            == Some(path)
        {
            return Err(self.document().diagnostic(
                &source,
                "Set a replacement initial state before moving this state",
            ));
        }
        let next = destination.child(key);
        if self.projection().state(&next).is_some() {
            return Err(self
                .document()
                .diagnostic(&dest, "A child already has this key"));
        }
        let children = child(&dest, "states");
        let mut doc = self.retarget(path, &next)?;
        if doc.authored().pointer(&children).is_none() {
            doc = doc.set(&children, json!({}))?;
        }
        self.edit(|_| doc.move_member(&source, &children))?;
        self.select(&next);
        Ok(())
    }

    pub fn set_parallel(&mut self, path: &NodePath, parallel: bool) -> Result<(), Diagnostic> {
        let ptr = self.state_pointer(path)?;
        let initial = child(&ptr, "initial");
        let kind = child(&ptr, "type");
        self.edit(|doc| {
            if parallel {
                let mut next = doc.set(&kind, json!("parallel"))?;
                if let Some(value) = doc.authored().pointer(&initial) {
                    if !value.is_string() {
                        return Err(doc.diagnostic(
                            &initial,
                            "Move the configured initial transition before converting this group",
                        ));
                    }
                    next = next.delete(&initial)?;
                }
                Ok(next)
            } else if doc.authored().pointer(&kind) == Some(&json!("parallel")) {
                doc.delete(&kind)
            } else {
                Ok(doc.clone())
            }
        })
    }

    pub fn copy_invocation(
        &mut self,
        source: &str,
        dest: &NodePath,
        new_id: &str,
    ) -> Result<(), Diagnostic> {
        let ptr = self.state_pointer(dest)?;
        if self
            .projection()
            .state(dest)
            .is_some_and(|s| s.kind == StateKind::Final)
        {
            return Err(self
                .document()
                .diagnostic(&ptr, "A final state cannot invoke work"));
        }
        let at = child(&ptr, "invoke");
        self.check_id(&at, new_id)?;
        if !sites(self.document().machine())
            .iter()
            .any(|s| s.kind == Kind::Invoke && s.pointer == source)
        {
            return Err(self.document().diagnostic(source, "Select an invocation"));
        }
        let mut copy = self.document().authored().pointer(source).unwrap().clone();
        if !copy.is_object() {
            return Err(self
                .document()
                .diagnostic(source, "Expected an invocation object"));
        }
        copy["id"] = json!(new_id);
        self.edit(|doc| doc.append_object(&at, copy))?;
        self.select(dest);
        Ok(())
    }

    /// References are found in the parsed expression tree. Strings that
    /// only look like result paths are not consumers.
    pub fn consumers(&self, id: &str) -> Vec<String> {
        let mentions = |path: &[String]| matches!(path,[root,step,..] if root=="steps" && step==id);
        let mut found = Vec::new();
        for site in sites(self.document().machine()) {
            let suffix = match site.kind {
                Kind::State => "/meta/bruk/on_completion",
                Kind::Transition { .. } => "/meta/bruk/emit",
                Kind::Invoke => "/input",
                Kind::Action => "/params/value",
                Kind::Output => "",
                Kind::Guard => {
                    if let Some(expr) = site.value["params"]["expr"].as_str()
                        && let Ok(expr) = Expression::parse(expr)
                        && expr.references().iter().any(|path| mentions(path))
                    {
                        found.push(format!("{}/params/expr", site.pointer));
                    }
                    continue;
                }
            };
            if let Some(value) = site.value.pointer(suffix)
                && let Ok(template) = Template::parse(value)
            {
                for (sub, path, _) in template.bindings() {
                    if mentions(&path) {
                        found.push(format!("{}{suffix}{sub}", site.pointer));
                    }
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Attach explicit lane results, picks, or join actions at the site
    /// selected in the inspector. The registry validates policy placement.
    pub fn add_policy_action(&mut self, at: &str, spec: Value) -> Result<(), Diagnostic> {
        self.edit(|doc| {
            if doc.authored().pointer(at).is_some() {
                doc.append_object(at, spec)
            } else {
                doc.set(at, json!([spec]))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = r#"
id: flow
initial: group
states:
  group:
    type: parallel
    states:
      first:
        initial: start
        states:
          start:
            on: {go: {target: review}}
          # take this note
          review:
            description: 'review here'
            invoke:
              id: review
              src: bruk.gate
              input: {prompt: Review}
              onDone: {target: end}
          end: {type: final}
      second:
        initial: start
        states:
          start: {}
          end: {type: final}
  report:
    invoke: {id: display, src: bruk.gate, input: {prompt: "Read {{ steps.review.output }}"}}
"#;

    #[test]
    fn move_repairs_entering_and_leaving_edges_without_reassigning_consumers() {
        let mut editor = Editor::new(Document::parse(SOURCE).unwrap(), &Registry::default());
        let path = NodePath::new()
            .child("group")
            .child("first")
            .child("review");
        let to = NodePath::new();
        editor.move_state(&path, &to).unwrap();
        assert_eq!(editor.selected().to_string(), "review");
        assert!(
            editor
                .source()
                .contains("# take this note\n  review:\n    description: 'review here'")
        );
        assert_eq!(
            editor
                .document()
                .machine()
                .pointer("/states/group/states/first/states/start/on/go/target")
                .unwrap(),
            "#flow.review"
        );
        let invoke = &editor.document().machine()["states"]["review"]["invoke"];
        assert_eq!(invoke["id"], "review");
        assert_eq!(invoke["onDone"]["target"], "#flow.group.first.end");
        assert_eq!(
            editor.consumers("review"),
            ["/states/report/invoke/input/prompt"]
        );
        editor.undo();
        assert_eq!(editor.source(), SOURCE);
        editor.redo();
        assert!(Document::parse(editor.source()).is_ok());
    }

    #[test]
    fn duplicate_work_into_a_parallel_sibling_requires_a_new_id() {
        let mut editor = Editor::new(Document::parse(SOURCE).unwrap(), &Registry::default());
        let from = "/states/group/states/first/states/review/invoke";
        let to = NodePath::new()
            .child("group")
            .child("second")
            .child("start");
        assert!(editor.copy_invocation(from, &to, "review").is_err());
        editor.copy_invocation(from, &to, "second_review").unwrap();
        assert_eq!(editor.consumers("review").len(), 1);
        assert!(editor.consumers("second_review").is_empty());
        let ptr = editor.state_pointer(&to).unwrap();
        assert_eq!(
            editor.document().authored().pointer(&ptr).unwrap()["invoke"]["id"],
            "second_review"
        );
        editor.undo();
        assert_eq!(editor.source(), SOURCE);
    }
}
