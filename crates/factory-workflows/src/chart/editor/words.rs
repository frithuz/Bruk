//! Display words belong only to state metadata and route descriptions.
//! Edit the authored tree, because the machine has already shed them.
use super::*;
use crate::chart::child;

impl Editor {
    pub fn part_names(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.projection()
            .states
            .iter()
            .filter(|s| !s.path.is_empty())
            .filter_map(|s| {
                let name = self
                    .document()
                    .authored()
                    .pointer(&format!("{}/meta/bruk/part", s.pointer))?
                    .as_str()?;
                (!name.trim().is_empty() && name.chars().count() <= 60 && seen.insert(name))
                    .then(|| name.to_owned())
            })
            .collect()
    }

    /// Remove empty display-only parents in the same undo step. Stop at
    /// the state even if it has no other properties.
    pub fn set_display_text(&mut self, at: &str, value: &str) -> Result<(), Diagnostic> {
        let doc = self.document();
        let state = [
            "/meta/bruk/story/doing",
            "/meta/bruk/story/done",
            "/meta/bruk/story/next",
            "/meta/bruk/part",
        ]
        .iter()
        .find_map(|suffix| at.strip_suffix(suffix))
        .filter(|owner| {
            !owner.is_empty() && self.projection().states.iter().any(|s| s.pointer == *owner)
        });
        let route = at.strip_suffix("/description").filter(|owner| {
            self.projection()
                .transitions
                .iter()
                .any(|t| t.pointer == *owner)
        });
        if state.is_none() && route.is_none() {
            return Err(doc.diagnostic(at, "Choose a state phrase, part or route note"));
        }
        if !value.is_empty() {
            if let Some(path) = route
                && doc.authored().pointer(path).is_some_and(Value::is_string)
            {
                return self.edit(|d| d.annotate_target(path, value));
            }
            return self.set(at, Value::String(value.to_owned()));
        }
        if doc.authored().pointer(at).is_none() {
            return Ok(());
        }
        let mut remove = at;
        if let Some(owner) = state {
            while let Some((parent, _)) = remove.rsplit_once('/')
                && parent != owner
                && doc
                    .authored()
                    .pointer(parent)
                    .and_then(Value::as_object)
                    .is_some_and(|o| o.len() == 1)
            {
                remove = parent;
            }
        }
        self.delete(remove)
    }

    /// A draft may use a scalar target. If its note was applied first,
    /// the same buffered target edit now belongs to the expanded map.
    pub fn set_route_target(&mut self, path: &str, value: &str) -> Result<(), Diagnostic> {
        if self
            .document()
            .authored()
            .pointer(path)
            .is_some_and(Value::is_string)
        {
            self.set(path, serde_json::json!({"target":value}))
        } else {
            self.set(&child(path, "target"), Value::String(value.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const STATE: &str = "/states/check/meta/bruk";
    const DOING: &str = "/states/check/meta/bruk/story/doing";
    fn editor(s: &str) -> Editor {
        Editor::new(Document::parse_draft(s).unwrap(), &Registry::default())
    }
    #[test]
    fn changing_one_phrase_keeps_the_other_tokens_and_exact_source_history() {
        let s = r#"# title
id: ship
initial: check
states:
  check:
    meta:
      owner: "test"
      bruk:
        name: 'Check'
        story:
          doing: 'running tests' # displayed
          done: "tested it"
          next: run tests
        part: Quality
    invoke:
      id: check
      src: bruk.shell
      input: {command: "echo ok"} # adjacent work
      onDone: {target: ok}
  ok: {type: final}
"#
        .replace('\n', "\r\n");
        let mut e = editor(&s);
        let before = e.document().digest();
        e.set_display_text(DOING, "testing Bob's change").unwrap();
        let expected = s.replace("running tests", "testing Bob''s change");
        assert_eq!(e.source(), expected);
        assert_eq!(e.document().digest(), before);
        e.undo();
        assert_eq!(e.source(), s);
        e.redo();
        assert_eq!(e.source(), expected);
        e.set_display_text(DOING, "").unwrap();
        assert_eq!(
            e.source(),
            s.replace("          doing: 'running tests' # displayed\r\n", "")
        );
        for key in ["story/done", "story/next", "part"] {
            e.set_display_text(&format!("{STATE}/{key}"), "").unwrap();
        }
        assert!(!e.source().contains("story:"));
        assert!(
            e.source()
                .contains("        name: 'Check'\r\n    invoke:\r\n")
        );
        assert_eq!(e.document().digest(), before);
    }
    #[test]
    fn adding_and_clearing_the_only_display_field_preserves_the_machine() {
        for state in [
            "{always: {target: ok}}",
            "\n    always: {target: ok}",
            "{}",
            "{meta: {other: yes}, always: {target: ok}}",
        ] {
            let source = format!(
                "id: ship\ninitial: check\nstates:\n  check: {state} # stay\n  ok: {{type: final}}\n"
            );
            for key in ["story/doing", "story/done", "story/next", "part"] {
                let mut e = editor(&source);
                let at = format!("{STATE}/{key}");
                let before = e.document().digest();
                e.set_display_text(&at, "text, with: punctuation # and more")
                    .unwrap();
                assert_eq!(e.document().digest(), before);
                e.set_display_text(&at, "").unwrap();
                assert_eq!(e.source(), source);
                assert_eq!(e.document().digest(), before);
                e.undo();
                assert!(e.source().contains("punctuation"));
                e.redo();
                assert_eq!(e.source(), source);
            }
        }
    }

    #[test]
    fn only_the_selected_shorthand_becomes_a_mapping() {
        let source="id: ship\ninitial: check\nstates:\n  check:\n    on:\n      accept: 'ok' # only this one\n      other: {target: \"ok\"}\n  ok: {type: final}\n".replace('\n',"\r\n");
        let at = "/states/check/on/accept";
        let note = child(at, "description");
        let mut e = editor(&source);
        e.set_display_text(&note, "You accept").unwrap();
        let expected = source.replace("'ok'", "{target: 'ok', description: You accept}");
        assert_eq!(e.source(), expected);
        let digest = e.document().digest();
        e.set_display_text(&note, "Accept this").unwrap();
        assert_eq!(e.source(), expected.replace("You accept", "Accept this"));
        e.set_display_text(&note, "").unwrap();
        assert_eq!(e.source(), source.replace("'ok'", "{target: 'ok'}"));
        assert_eq!(e.document().digest(), digest);
        for _ in 0..3 {
            e.undo()
        }
        assert_eq!(e.source(), source);
        e.redo();
        e.set_route_target(at, "other").unwrap();
        assert_eq!(e.source(), expected.replace("'ok'", "'other'"));
    }
}
