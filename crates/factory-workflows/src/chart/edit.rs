//! Edits are transactions over the authored tree. Reparse the resulting
//! bytes and compare including key order before replacing the editor draft.

use std::ops::Range;

use granit_parser::ScalarStyle;
use serde_json::Value;

use super::{Diagnostic, Document, Location, child, yaml};

type Edited = Result<Document, Diagnostic>;

// Value equality ignores object order, but state order can determine
// simultaneous dispatch and the order is part of the execution digest.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((k, v), (key, value))| k == key && same(v, value))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        _ => a == b,
    }
}

fn split(pointer: &str) -> Option<(&str, String)> {
    let (parent, field) = pointer.rsplit_once('/')?;
    Some((parent, field.replace("~1", "/").replace("~0", "~")))
}

/// Preserve quote style on existing strings. New fields use plain scalars
/// only where doing so is unambiguous in both block and flow collections.
fn string(text: &str, original: &str) -> String {
    if original.starts_with('\'') && !text.chars().any(char::is_control) {
        return format!("'{}'", text.replace('\'', "''"));
    }
    if !original.starts_with('"')
        && !text.is_empty()
        && text.trim() == text
        && !text.starts_with([
            '-', '?', ':', '.', '@', '#', '%', '!', '&', '*', '|', '>', '\'', '"', '`',
        ])
        && !text.contains([',', '[', ']', '{', '}', '#', ':'])
        && !text.chars().any(char::is_control)
        && matches!(
            yaml::scalar(text, ScalarStyle::plain()),
            Ok(Value::String(_))
        )
    {
        return text.to_owned();
    }
    Value::String(text.to_owned()).to_string()
}

fn inline(value: &Value, original: &str) -> String {
    match value {
        Value::String(text) => string(text, original),
        Value::Object(fields) => {
            let entries = fields
                .iter()
                .map(|(k, v)| format!("{}: {}", string(k, ""), inline(v, "")))
                .collect::<Vec<_>>();
            format!("{{{}}}", entries.join(", "))
        }
        Value::Array(items) => {
            let entries = items.iter().map(|v| inline(v, "")).collect::<Vec<_>>();
            format!("[{}]", entries.join(", "))
        }
        _ => value.to_string(),
    }
}

impl Document {
    fn unsafe_edit(&self, pointer: &str) -> Diagnostic {
        self.diagnostic(pointer, "cannot safely apply this edit to the current YAML")
    }

    fn syntax(&self, pointer: &str) -> Result<&Location, Diagnostic> {
        self.location(pointer)
            .ok_or_else(|| self.unsafe_edit(pointer))
    }

    fn replace_range(
        &self,
        pointer: &str,
        range: Range<usize>,
        replacement: &str,
        expected: &Value,
    ) -> Edited {
        let mut text = self.source.clone();
        if text.get(range.clone()).is_none() {
            return Err(self.unsafe_edit(pointer));
        }
        text.replace_range(range, replacement);
        let new = Self::parse_draft(&text)?;
        if !same(&new.authored, expected) {
            return Err(self.unsafe_edit(pointer));
        }
        Ok(new)
    }

    fn eol(&self) -> &'static str {
        if self.source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn line_start(&self, at: usize) -> usize {
        self.source[..at].rfind('\n').map_or(0, |pos| pos + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        self.source[at..]
            .find('\n')
            .map_or(self.source.len(), |pos| at + pos + 1)
    }

    /// With block syntax an entry owns its leading comments and inline
    /// comments. Blank lines between entries remain in place.
    fn block_entry(&self, pointer: &str) -> Result<Range<usize>, Diagnostic> {
        let item = self.syntax(pointer)?;
        let first = item.key.as_ref().unwrap_or(&item.value).start;
        let mut start = self.line_start(first);
        let prefix = &self.source[start..first];
        let indent = prefix.len() - prefix.trim_start().len();
        if item.key.is_some() && !prefix.trim().is_empty()
            || item.key.is_none() && prefix.trim() != "-"
        {
            return Err(self.unsafe_edit(pointer));
        }
        while start > 0 {
            let above = self.line_start(start - 1);
            let line = &self.source[above..start];
            if line.trim_start().starts_with('#') && line.len() - line.trim_start().len() == indent
            {
                start = above;
            } else {
                break;
            }
        }
        Ok(start..self.line_end(item.value.end))
    }

    /// Change an existing value or insert a missing field. Missing object
    /// ancestors are inserted as one new member of the nearest existing map.
    pub fn set(&self, pointer: &str, value: Value) -> Edited {
        if pointer.is_empty() {
            return Err(self.unsafe_edit(pointer));
        }
        let Some(old) = self.authored.pointer(pointer) else {
            let (parent, key) = split(pointer).ok_or_else(|| self.unsafe_edit(pointer))?;
            if self.authored.pointer(parent).is_none() {
                return self.set(parent, Value::Object([(key, value)].into_iter().collect()));
            }
            return self.insert(parent, Some(&key), value, None);
        };
        if same(old, &value) {
            return Ok(self.clone());
        }
        // Update existing maps field by field so an inspector changing one
        // argument cannot erase notes or reformat the rest of the object.
        if let (Some(before), Some(after)) = (old.as_object(), value.as_object()) {
            let mut doc = self.clone();
            for (key, item) in after {
                doc = doc.set(&child(pointer, key), item.clone())?;
            }
            for key in before.keys().filter(|key| !after.contains_key(*key)) {
                doc = doc.delete(&child(pointer, key))?;
            }
            if !doc
                .authored
                .pointer(pointer)
                .is_some_and(|v| same(v, &value))
            {
                return Err(self.unsafe_edit(pointer));
            }
            return Ok(doc);
        }
        let syntax = self.syntax(pointer)?;
        let range = syntax.value.clone();
        let original = &self.source[range.clone()];
        let mut rendered = if syntax.block_text {
            let text = value.as_str().ok_or_else(|| self.unsafe_edit(pointer))?;
            let indent = &self.source[self.line_start(range.start)..range.start];
            if !indent.trim().is_empty() {
                return Err(self.unsafe_edit(pointer));
            }
            text.strip_suffix('\n')
                .unwrap_or(text)
                .replace('\n', &format!("{}{indent}", self.eol()))
        } else {
            inline(&value, original)
        };
        // An implicit null is reported by the scanner at the colon.
        let mut range = range;
        if range.is_empty() && self.source[range.start..].starts_with(':') {
            range = range.start + 1..range.start + 1;
            rendered.insert(0, ' ');
        }
        let mut expected = self.authored.clone();
        *expected.pointer_mut(pointer).unwrap() = value;
        self.replace_range(pointer, range, &rendered, &expected)
    }

    /// Expand only this draft shorthand. The executable form requires
    /// a target object. Keep the exact scalar token if valid in flow YAML.
    pub(super) fn annotate_target(&self, pointer: &str, note: &str) -> Edited {
        let mut expected = self.authored.clone();
        let target = expected
            .pointer_mut(pointer)
            .ok_or_else(|| self.unsafe_edit(pointer))?;
        let mapping = serde_json::json!({"target":target,"description":note});
        *target = mapping.clone();
        let syntax = self.syntax(pointer)?;
        if !syntax.block_text {
            let raw = &self.source[syntax.value.clone()];
            let text = format!("{{target: {raw}, description: {}}}", string(note, ""));
            if let Ok(doc) = self.replace_range(pointer, syntax.value.clone(), &text, &expected) {
                return Ok(doc);
            }
        }
        self.set(pointer, mapping)
    }

    /// Rename a mapping key in place, for instance `after: {'5s': ...}`.
    /// Callers repair references using the same projection as validation.
    pub fn rename(&self, pointer: &str, new_key: &str) -> Edited {
        let (parent, key) = split(pointer).ok_or_else(|| self.unsafe_edit(pointer))?;
        if new_key == key {
            return Ok(self.clone());
        }
        let mut expected = self.authored.clone();
        let map = expected
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| self.unsafe_edit(pointer))?;
        if map.contains_key(new_key) {
            return Err(self.diagnostic(pointer, "a field with that name already exists"));
        }
        let range = self
            .syntax(pointer)?
            .key
            .clone()
            .ok_or_else(|| self.unsafe_edit(pointer))?;
        let index = map
            .keys()
            .position(|k| *k == key)
            .ok_or_else(|| self.unsafe_edit(pointer))?;
        let value = map.shift_remove(&key).unwrap();
        map.shift_insert(index, new_key.into(), value);
        let replacement = string(new_key, &self.source[range.clone()]);
        self.replace_range(pointer, range, &replacement, &expected)
    }

    pub fn push(&self, pointer: &str, value: Value) -> Edited {
        self.insert(pointer, None, value, None)
    }

    fn insert(&self, parent: &str, key: Option<&str>, value: Value, raw: Option<String>) -> Edited {
        let mut expected = self.authored.clone();
        let syntax = self.syntax(parent)?;
        let (prefix, empty) = match (expected.pointer_mut(parent), key) {
            (Some(Value::Object(map)), Some(key)) if !map.contains_key(key) => {
                let style = map
                    .keys()
                    .next_back()
                    .and_then(|k| self.location(&child(parent, k)))
                    .and_then(|l| l.key.clone())
                    .map_or("", |range| &self.source[range]);
                let prefix = format!("{}: ", string(key, style));
                map.insert(key.into(), value.clone());
                (prefix, map.len() == 1)
            }
            (Some(Value::Array(items)), None) => {
                items.push(value.clone());
                (
                    if syntax.block {
                        "- ".into()
                    } else {
                        String::new()
                    },
                    items.len() == 1,
                )
            }
            _ => return Err(self.unsafe_edit(parent)),
        };
        let entry = raw.unwrap_or_else(|| format!("{prefix}{}", inline(&value, "")));
        let (at, text) = if syntax.block {
            let at = self.line_end(syntax.value.end);
            let eol = self.eol();
            let line = format!("{}{}", " ".repeat(syntax.column - 1), entry);
            let text = if self.source[..at].ends_with('\n') {
                format!("{line}{eol}")
            } else {
                format!("{eol}{line}")
            };
            (at, text)
        } else {
            let at = syntax
                .value
                .end
                .checked_sub(1)
                .ok_or_else(|| self.unsafe_edit(parent))?;
            let trimmed = self.source[..at].trim_end();
            let at = trimmed.len();
            let separator = if empty {
                ""
            } else if trimmed.ends_with(',') {
                " "
            } else {
                ", "
            };
            (at, format!("{separator}{entry}"))
        };
        self.replace_range(parent, at..at, &text, &expected)
    }

    pub fn delete(&self, pointer: &str) -> Edited {
        let (parent, key) = split(pointer).ok_or_else(|| self.unsafe_edit(pointer))?;
        let syntax = self.syntax(parent)?;
        let mut expected = self.authored.clone();
        let empty = match expected.pointer_mut(parent) {
            Some(Value::Object(map)) if map.contains_key(&key) => {
                map.shift_remove(&key);
                map.is_empty()
            }
            Some(Value::Array(items)) => {
                let index = key
                    .parse::<usize>()
                    .ok()
                    .filter(|i| *i < items.len())
                    .ok_or_else(|| self.unsafe_edit(pointer))?;
                items.remove(index);
                items.is_empty()
            }
            _ => return Err(self.unsafe_edit(pointer)),
        };
        let item = self.syntax(pointer)?;
        let mut replacement = String::new();
        let range = if syntax.block
            && item
                .key
                .as_ref()
                .is_some_and(|k| self.source[self.line_start(k.start)..k.start].trim() == "-")
        {
            // In "- guard: …" the dash belongs to this item's enclosing
            // sequence. Delete just the first property, keeping the dash.
            let start = item.key.as_ref().unwrap().start;
            if empty {
                replacement = "{}".into();
                start..item.value.end
            } else {
                let next = expected
                    .pointer(parent)
                    .and_then(Value::as_object)
                    .and_then(|map| map.keys().next())
                    .ok_or_else(|| self.unsafe_edit(pointer))?;
                let next = self
                    .syntax(&child(parent, next))?
                    .key
                    .as_ref()
                    .ok_or_else(|| self.unsafe_edit(pointer))?;
                if self.source[item.value.end..next.start].contains('#') {
                    start..item.value.end
                } else {
                    start..next.start
                }
            }
        } else if syntax.block {
            let range = self.block_entry(pointer)?;
            if empty {
                replacement = format!(
                    "{}{}",
                    " ".repeat(syntax.column - 1),
                    expected.pointer(parent).unwrap()
                );
                if self.source[..range.end].ends_with('\n') {
                    replacement.push_str(self.eol());
                }
            }
            range
        } else {
            let mut range = item.key.as_ref().unwrap_or(&item.value).start..item.value.end;
            let before = self.source[..range.start].trim_end();
            let after = self.source[range.end..].trim_start();
            if let Some(tail) = after.strip_prefix(',') {
                range.end = self.source.len() - tail.trim_start().len();
            } else if before.ends_with(',') {
                range.start = before.len() - 1;
            }
            range
        };
        self.replace_range(pointer, range, &replacement, &expected)
    }

    /// Move a member, including its comments and all descendants, to
    /// another map. No other state's layout or priority is inferred.
    pub fn move_member(&self, pointer: &str, destination: &str) -> Edited {
        let (parent, key) = split(pointer).ok_or_else(|| self.unsafe_edit(pointer))?;
        if parent == destination {
            return Ok(self.clone());
        }
        if destination == pointer || destination.starts_with(&format!("{pointer}/")) {
            return Err(self.unsafe_edit(pointer));
        }
        let item = self.syntax(pointer)?;
        let target = self.syntax(destination)?;
        let start = item
            .key
            .as_ref()
            .ok_or_else(|| self.unsafe_edit(pointer))?
            .start;
        let old_indent = start - self.line_start(start);
        let raw = if self.syntax(parent)?.block {
            let range = self.block_entry(pointer)?;
            let bytes = &self.source[range];
            if target.block {
                let indent = " ".repeat(target.column - 1);
                let old = " ".repeat(old_indent);
                let lines = bytes
                    .lines()
                    .map(|line| line.strip_prefix(&old).unwrap_or(line))
                    .collect::<Vec<_>>();
                lines.join(&format!("{}{indent}", self.eol()))
            } else if !item.block && !bytes.contains('#') {
                self.source[start..item.value.end].to_owned()
            } else {
                return Err(self.unsafe_edit(pointer));
            }
        } else {
            self.source[start..item.value.end].to_owned()
        };
        let value = self.authored.pointer(pointer).unwrap().clone();
        self.delete(pointer)?
            .insert(destination, Some(&key), value, Some(raw))
    }

    /// Reorder a sequence in place without serializing the alternatives.
    pub fn reorder(&self, pointer: &str, from: usize, to: usize) -> Edited {
        let mut expected = self.authored.clone();
        let items = expected
            .pointer_mut(pointer)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| self.unsafe_edit(pointer))?;
        if from >= items.len() || to >= items.len() {
            return Err(self.unsafe_edit(pointer));
        }
        if from == to {
            return Ok(self.clone());
        }
        let item = items.remove(from);
        items.insert(to, item);
        let mut ranges = vec![];
        let block = self.syntax(pointer)?.block;
        for i in from.min(to)..=from.max(to) {
            let path = format!("{pointer}/{i}");
            let mut range = if block {
                self.block_entry(&path)?
            } else {
                self.syntax(&path)?.value.clone()
            };
            if block {
                range.end = self.source[..range.end]
                    .trim_end_matches(['\r', '\n'])
                    .len();
            }
            ranges.push(range);
        }
        let mut order = (0..ranges.len()).collect::<Vec<_>>();
        let item = order.remove(from - from.min(to));
        order.insert(to - from.min(to), item);
        let start = ranges[0].start;
        let mut end = start;
        let mut text = String::new();
        for (slot, index) in ranges.iter().zip(order) {
            text.push_str(
                self.source
                    .get(end..slot.start)
                    .ok_or_else(|| self.unsafe_edit(pointer))?,
            );
            text.push_str(&self.source[ranges[index].clone()]);
            end = slot.end;
        }
        self.replace_range(pointer, start..end, &text, &expected)
    }
}

impl Document {
    /// MachineJSON allows one object or a list. Wrap the original object
    /// without reformatting it when a second invocation or route is added.
    pub fn append_object(&self, pointer: &str, item: Value) -> Result<Self, Diagnostic> {
        match self.authored.pointer(pointer) {
            None => self.set(pointer, item),
            Some(Value::Array(_)) => self.push(pointer, item),
            Some(original @ Value::Object(_)) => {
                let mut expected = self.authored.clone();
                *expected.pointer_mut(pointer).unwrap() =
                    Value::Array(vec![original.clone(), item.clone()]);
                let syntax = self.syntax(pointer)?;
                let range = syntax.value.clone();
                let raw = &self.source[range.clone()];
                let replacement = if syntax.block {
                    let eol = self.eol();
                    let indent = " ".repeat(syntax.column - 1);
                    let nested = raw.replace(eol, &format!("{eol}  "));
                    // Keep an inline comment on the original item's last
                    // field with that field when appending the second entry.
                    let end = self.line_end(range.end);
                    let tail = self.source[range.end..end].trim_end_matches(['\r', '\n']);
                    let text = format!("- {nested}{tail}{eol}{indent}- {}", inline(&item, ""));
                    return self.replace_range(
                        pointer,
                        range.start..range.end + tail.len(),
                        &text,
                        &expected,
                    );
                } else {
                    format!("[{raw}, {}]", inline(&item, ""))
                };
                self.replace_range(pointer, range, &replacement, &expected)
            }
            _ => Err(self.unsafe_edit(pointer)),
        }
    }
}
