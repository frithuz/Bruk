//! Descriptions belong to configuration objects. In open maps, including
//! provider data and maps indexed by a user-chosen name, `description` is
//! ordinary data. Write `$description` for a note and double the first $
//! of a literal key ending in `description` made up of dollars and that word.
//! This pass runs only over authored YAML, never over evaluated results.

use super::{Document, child};
use serde_json::Value;

#[derive(Clone, Copy)]
enum Role {
    State,
    States,
    Invoke,
    Transition,
    Transitions,
    Metadata,
    Bruk,
    Declarations,
    Config,
    Data,
}

impl Role {
    fn open(self) -> bool {
        matches!(
            self,
            Self::States | Self::Transitions | Self::Metadata | Self::Declarations | Self::Data
        )
    }

    fn field(self, field: &str) -> Role {
        use Role::*;
        match (self, field) {
            (State, "states") => States,
            (States, _) => State,
            (State, "invoke") => Invoke,
            (State, "on" | "after") => Transitions,
            (Transitions, _)
            | (State, "route" | "always" | "choice" | "initial")
            | (State | Invoke, "onDone" | "onError" | "onTimeout" | "onSnapshot" | "onRejection") => {
                Transition
            }
            (State | Transition, "meta") => Metadata,
            (Metadata, "bruk") => Bruk,
            (Bruk, "inputs" | "outputs" | "delays")
            | (State, "actions" | "guards" | "actors" | "delays") => Declarations,
            (Declarations, _)
            | (State, "entry" | "exit" | "options")
            | (Transition, "guard" | "actions")
            | (Config, "when") => Config,
            _ => Data,
        }
    }
}

impl Document {
    pub(super) fn project_notes(&mut self) {
        let mut machine = std::mem::take(&mut self.machine);
        self.project_object(&mut machine, "", Role::State);
        self.machine = machine;
    }

    fn project_object(&mut self, node: &mut Value, pointer: &str, role: Role) {
        if let Value::Array(items) = node {
            for (index, item) in items.iter_mut().enumerate() {
                self.project_object(item, &format!("{pointer}/{index}"), role);
            }
        }
        let Value::Object(fields) = node else { return };
        if matches!(role, Role::State)
            && !pointer.is_empty()
            && let Some(meta) = fields.get_mut("meta").and_then(Value::as_object_mut)
            && let Some(bruk) = meta.get_mut("bruk").and_then(Value::as_object_mut)
        {
            // Only state metadata is presentation. In input, context and
            // transition payloads these names are ordinary application data.
            let base = format!("{pointer}/meta/bruk");
            let mut projected = false;
            if let Some(story) = bruk.shift_remove("story") {
                projected = true;
                self.validate_story(&child(&base, "story"), &story);
            }
            if let Some(part) = bruk.shift_remove("part") {
                projected = true;
                self.validate_phrase(&child(&base, "part"), &part, 60);
            }
            // A first phrase must not add empty objects to the execution digest.
            // Leave pre-existing metadata in place, in its original order.
            if projected && bruk.is_empty() {
                meta.shift_remove("bruk");
                if meta.is_empty() {
                    fields.shift_remove("meta");
                }
            }
        }
        // Rebuild in source order, including escaped keys. Swap-removing a
        // note here would silently change transition or region priority.
        for (mut key, mut value) in std::mem::take(fields) {
            let path = child(pointer, &key);
            let note = if role.open() {
                "$description"
            } else {
                "description"
            };
            if key == note {
                if !value.is_string() {
                    self.diagnostics
                        .push(self.diagnostic(&path, "a description must be a string"));
                }
                self.notes.insert(pointer.into(), path);
                continue;
            }
            if role.open() && key.starts_with("$$") && key.trim_start_matches('$') == "description"
            {
                key.remove(0);
            }
            self.project_object(&mut value, &path, role.field(&key));
            fields.insert(key, value);
        }
        // The runtime otherwise interprets this as an atomic state and
        // ignores its initial target when the child map is empty.
        if matches!(role, Role::State)
            && fields.contains_key("initial")
            && fields
                .get("states")
                .and_then(Value::as_object)
                .is_none_or(|states| states.is_empty())
        {
            self.diagnostics.push(self.diagnostic(
                &child(pointer, "initial"),
                "an initial target needs a child state",
            ));
        }
    }

    fn validate_story(&mut self, path: &str, story: &Value) {
        let Some(words) = story.as_object() else {
            self.diagnostics
                .push(self.diagnostic(path, "story must be a mapping of doing, done and next"));
            return;
        };
        for (key, value) in words {
            let field = child(path, key);
            if matches!(key.as_str(), "doing" | "done" | "next") {
                self.validate_phrase(&field, value, 120);
            } else {
                self.diagnostics.push(self.diagnostic(
                    &field,
                    format!("unknown story field '{key}', expected doing, done or next"),
                ));
            }
        }
    }

    fn validate_phrase(&mut self, path: &str, value: &Value, limit: usize) {
        if !value
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= limit)
        {
            self.diagnostics.push(self.diagnostic(
                path,
                format!("expected nonempty text of at most {limit} characters"),
            ));
        }
    }

    /// Closest named part in the state tree, in authored data only.
    pub(crate) fn part(&self, path: &crate::NodePath) -> Option<&str> {
        let mut node = self.authored();
        let mut part = None;
        for id in path.ids() {
            node = &node["states"][id];
            if let Some(name) = node["meta"]["bruk"]["part"].as_str() {
                part = Some(name);
            }
        }
        part
    }

    /// The author note and its location on the object at `pointer`.
    pub fn description(&self, pointer: &str) -> Option<(&str, &super::Location)> {
        let path = self.notes.get(pointer)?;
        Some((self.authored.pointer(path)?.as_str()?, self.location(path)?))
    }
}
