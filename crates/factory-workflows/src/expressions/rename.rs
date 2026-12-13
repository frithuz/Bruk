//! Edit only references found by the expression parser. A quoted string or
//! the literal part of a template may contain the very same spelling.

use super::{Expression, Key, Node, Part, Template};

impl Expression {
    pub(crate) fn rename_step(
        &self,
        text: &mut String,
        offset: usize,
        old: &str,
        new: &str,
    ) -> Result<(), String> {
        match &self.node {
            Node::Binary(_, left, right) => {
                right.rename_step(text, offset, old, new)?;
                left.rename_step(text, offset, old, new)?;
            }
            Node::Unary(_, expr) => expr.rename_step(text, offset, old, new)?,
            Node::Path(keys) if matches!(keys.as_slice(),[Key::Field(root),Key::Field(id),..] if root=="steps" && id==old) =>
            {
                let start = offset + self.at + "steps".len();
                let selector = text[start..].trim_start();
                let (rest, replacement) = if let Some(after_dot) = selector.strip_prefix('.') {
                    let rest = after_dot
                        .trim_start()
                        .strip_prefix(old)
                        .ok_or("cannot update step name")?;
                    let replacement = if new.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        format!(".{new}")
                    } else {
                        format!("[{}]", serde_json::Value::String(new.into()))
                    };
                    (rest, replacement)
                } else {
                    let literal = selector
                        .strip_prefix('[')
                        .ok_or("expected a step selector")?
                        .trim_start();
                    let quote = literal.chars().next().ok_or("empty selector")?;
                    let rest = literal
                        .strip_prefix(quote)
                        .and_then(|s| s.strip_prefix(old))
                        .and_then(|s| s.strip_prefix(quote))
                        .and_then(|s| s.trim_start().strip_prefix(']'))
                        .ok_or(
                            "update the escaped step reference before renaming this invocation",
                        )?;
                    let escaped = new
                        .replace('\\', "\\\\")
                        .replace(quote, &format!("\\{quote}"));
                    (rest, format!("[{quote}{escaped}{quote}]"))
                };
                let end = text.len() - rest.len();
                text.replace_range(start..end, &replacement);
            }
            _ => {}
        }
        Ok(())
    }
}

impl Template {
    pub(crate) fn rename_step(
        &self,
        old: &str,
        new: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let mut edits = vec![];
        for (pointer, parts) in &self.fields {
            let raw = self
                .original
                .pointer(pointer)
                .and_then(|v| v.as_str())
                .ok_or("missing template")?;
            let mut edited = raw.to_owned();
            // The byte offsets of earlier expressions survive later edits.
            for part in parts.iter().rev() {
                if let Part::Expression(offset, expression) = part {
                    expression.rename_step(&mut edited, *offset, old, new)?;
                }
            }
            if raw != edited {
                edits.push((pointer.clone(), edited));
            }
        }
        Ok(edits)
    }
}
