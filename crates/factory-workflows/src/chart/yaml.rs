//! Decode a single ordered JSON tree and index its YAML syntax in the same
//! pass. Aliases and merge keys would make an edit affect unrelated nodes.

use std::collections::BTreeMap;
use std::ops::Range;

use granit_parser::{Event, Marker, Parser, ScalarStyle, Span, StrInput, StructureStyle};
use serde_json::{Map, Value};

use super::{Diagnostic, Location, child};

struct Decoder<'a> {
    source: &'a str,
    parser: Parser<'a, StrInput<'a>>,
    locations: BTreeMap<String, Location>,
}

pub(super) fn decode(source: &str) -> Result<(Value, BTreeMap<String, Location>), Diagnostic> {
    let options = granit_parser::options! { emit_comments: false };
    let mut reader = Decoder {
        source,
        parser: Parser::new_from_str_with_options(source, options),
        locations: BTreeMap::new(),
    };
    reader.next("")?; // StreamStart
    let (event, span) = reader.next("")?;
    if !matches!(event, Event::DocumentStart { .. }) {
        return Err(problem("", span.start, "expected a YAML document"));
    }
    let first = reader.next("")?;
    let value = reader.value("", first, None, 0)?;
    let (end, span) = reader.next("")?;
    if !matches!(end, Event::DocumentEnd { .. })
        || !matches!(reader.next("")?.0, Event::StreamEnd { .. })
    {
        return Err(problem("", span.start, "expected one YAML document"));
    }
    Ok((value, reader.locations))
}

fn problem(pointer: &str, marker: Marker, message: &str) -> Diagnostic {
    Diagnostic {
        pointer: pointer.into(),
        line: marker.line(),
        column: marker.col() + 1,
        message: message.into(),
    }
}

fn bytes(span: Span) -> Range<usize> {
    // StrInput always supplies UTF-8 offsets (including for CRLF).
    span.start.byte_offset().unwrap()..span.end.byte_offset().unwrap()
}

impl<'a> Decoder<'a> {
    fn next(&mut self, pointer: &str) -> Result<(Event<'a>, Span), Diagnostic> {
        self.parser
            .next()
            .ok_or_else(|| problem(pointer, Marker::new(0, 1, 0), "unexpected end of file"))?
            .map_err(|e| problem(pointer, *e.marker(), &e.info()))
    }

    fn value(
        &mut self,
        path: &str,
        (event, first): (Event<'a>, Span),
        key: Option<Range<usize>>,
        depth: usize,
    ) -> Result<Value, Diagnostic> {
        if depth > 64 {
            return Err(problem(path, first.start, "YAML nesting exceeds 64 levels"));
        }
        let mut range = bytes(first);
        let mut block = false;
        let mut block_text = false;
        let value = match event {
            Event::Scalar {
                value: text,
                style,
                anchor_id: 0,
                tag: None,
                ..
            } => {
                // A block scalar span can include the indentation of the
                // following sibling. Its trailing line break belongs to the
                // document, never consume the next line in a block edit.
                if style.is_literal() || style.is_folded() {
                    block_text = true;
                    range.end = self.source[..range.end]
                        .trim_end_matches([' ', '\t', '\r', '\n'])
                        .len()
                        .max(range.start);
                }
                scalar(&text, style).map_err(|reason| problem(path, first.start, reason))?
            }
            Event::SequenceStart {
                style,
                anchor_id: 0,
                tag: None,
                ..
            } => {
                block = style == StructureStyle::Block;
                let mut items = vec![];
                loop {
                    let next = self.next(path)?;
                    if matches!(next.0, Event::SequenceEnd { .. }) {
                        if !block {
                            range.end = bytes(next.1).end;
                        }
                        break;
                    }
                    let child = format!("{path}/{}", items.len());
                    items.push(self.value(&child, next, None, depth + 1)?);
                    range.end = self.locations[&child].value.end;
                }
                Value::Array(items)
            }
            Event::MappingStart {
                style,
                anchor_id: 0,
                tag: None,
                ..
            } => {
                block = style == StructureStyle::Block;
                let mut map = Map::new();
                loop {
                    let (event, span) = self.next(path)?;
                    if matches!(event, Event::MappingEnd { .. }) {
                        if !block {
                            range.end = bytes(span).end;
                        }
                        break;
                    }
                    let name = match event {
                        Event::Scalar {
                            value: ref text,
                            style,
                            anchor_id: 0,
                            tag: None,
                            ..
                        } if matches!(scalar(text, style), Ok(Value::String(_)))
                            && !(style.is_plain() && text == "<<") =>
                        {
                            text
                        }
                        _ => {
                            return Err(problem(
                                path,
                                span.start,
                                "expected a string key, without tags or merges",
                            ));
                        }
                    };
                    let child = child(path, name);
                    if map.contains_key(name.as_ref()) {
                        return Err(problem(&child, span.start, "duplicate key"));
                    }
                    let next = self.next(&child)?;
                    let value = self.value(&child, next, Some(bytes(span)), depth + 1)?;
                    range.end = self.locations[&child].value.end;
                    map.insert(name.to_string(), value);
                }
                Value::Object(map)
            }
            _ => {
                return Err(problem(
                    path,
                    first.start,
                    "expected a JSON value, without anchors, aliases or tags",
                ));
            }
        };
        self.locations.insert(
            path.into(),
            Location {
                line: first.start.line(),
                column: first.start.col() + 1,
                key,
                value: range,
                block,
                block_text,
            },
        );
        Ok(value)
    }
}

/// YAML 1.2 booleans and nulls, finite decimal numbers, and strings. Never
/// reinterpret a quoted date, a prompt, or an expression as a scalar type.
pub(super) fn scalar(text: &str, style: ScalarStyle) -> Result<Value, &'static str> {
    if style.is_plain() {
        match text {
            "~" | "null" | "Null" | "NULL" | "" => return Ok(Value::Null),
            "true" | "True" | "TRUE" => return Ok(Value::Bool(true)),
            "false" | "False" | "FALSE" => return Ok(Value::Bool(false)),
            _ => {}
        }
        let unsigned = text.trim_start_matches(['-', '+']);
        if unsigned.eq_ignore_ascii_case(".inf") || unsigned.eq_ignore_ascii_case(".nan") {
            return Err("expected a finite JSON number");
        }
        if unsigned.starts_with("0x") || unsigned.starts_with("0o") {
            return Err("use a decimal number or quote this string");
        }
        if text
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_digit() || b"+-.".contains(c))
            && text.parse::<f64>().is_ok()
        {
            let number = text
                .parse::<serde_json::Number>()
                .map_err(|_| "expected a finite JSON number")?;
            if number.is_f64() && !text.contains(['.', 'E', 'e']) {
                return Err("integer outside the supported JSON range");
            }
            return Ok(Value::Number(number));
        }
    }
    Ok(Value::String(text.into()))
}
