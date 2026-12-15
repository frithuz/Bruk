//! A workflow or composite is a MachineJSON document, written as YAML.
//! The editor keeps the authored bytes. The adapter reads the execution view.

pub mod diagram;
mod edit;
pub mod editor;
mod export;
mod history;
mod notes;
#[cfg(test)]
mod tests;
mod yaml;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ops::Range;
use thiserror::Error;

use crate::machine;
pub use export::ExportFormat;
pub use history::History;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{pointer} (line {line}, column {column}): {message}")]
pub struct Diagnostic {
    pub pointer: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Source coordinates are one-based. Ranges are half-open UTF-8 byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    pub column: usize,
    pub key: Option<Range<usize>>,
    pub value: Range<usize>,
    block: bool,
    block_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    #[serde(default = "string_type")]
    pub r#type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "explicit_default"
    )]
    pub default: Option<Value>,
    #[serde(default)]
    pub description: String,
}

fn string_type() -> String {
    "string".into()
}

// A default of null is different from having no default.
fn explicit_default<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    pub draft: bool,
    pub inputs: BTreeMap<String, Parameter>,
    pub outputs: BTreeMap<String, Parameter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<crate::artifacts::Artifacts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<crate::events::Declarations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_completion: Option<Value>,
    pub max_concurrent_subagents: Option<u32>,
    pub max_parallel_steps: Option<u32>,
    pub delays: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    source: String,
    locations: BTreeMap<String, Location>,
    notes: BTreeMap<String, String>,
    authored: Value,
    machine: Value,
    metadata: Metadata,
    diagnostics: Vec<Diagnostic>,
}

/// Append a field name to an RFC 6901 JSON Pointer.
pub fn child(pointer: &str, key: &str) -> String {
    format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"))
}

impl Document {
    pub fn parse(source: &str) -> Result<Self, Diagnostic> {
        let doc = Self::parse_draft(source)?;
        doc.validate()?;
        Ok(doc)
    }

    /// Accept a syntactically valid YAML draft so invalid state and target
    /// fields can still be selected, inspected and repaired.
    pub fn parse_draft(source: &str) -> Result<Self, Diagnostic> {
        let (authored, locations) = yaml::decode(source)?;
        let mut doc = Self {
            source: source.into(),
            locations,
            machine: authored.clone(),
            notes: BTreeMap::new(),
            authored,
            metadata: Metadata::default(),
            diagnostics: vec![],
        };
        doc.project_notes();
        doc.check_structure();
        Ok(doc)
    }

    fn check_structure(&mut self) {
        if self.id().trim().is_empty() {
            self.diagnostics
                .push(self.diagnostic("/id", "expected a nonempty machine id"));
        }
        if let Some(metadata) = self.machine.pointer("/meta/bruk") {
            let mut raw = metadata.clone();
            let telemetry = raw
                .as_object_mut()
                .and_then(|m| m.remove("telemetry"))
                .and_then(|v| match crate::events::declarations(self, v) {
                    Ok(schema) => Some(schema),
                    Err(error) => {
                        self.diagnostics.push(error);
                        None
                    }
                });
            match serde_json::from_value::<Metadata>(raw) {
                Ok(mut metadata) => {
                    metadata.telemetry = telemetry;
                    for (path, declarations) in [
                        ("/meta/bruk/inputs", &mut metadata.inputs),
                        ("/meta/bruk/outputs", &mut metadata.outputs),
                    ] {
                        for (name, parameter) in declarations {
                            if let Some((text, _)) = self.description(&child(path, name)) {
                                parameter.description = text.into();
                            }
                        }
                    }
                    if let Some(raw) = self.machine.pointer("/meta/bruk/artifacts") {
                        use crate::artifacts::{Artifacts, Contract};
                        match Artifacts::parse_for(raw, Contract::Interface) {
                            Ok(files) => metadata.artifacts = Some(files),
                            Err(error) => {
                                let (at, message) =
                                    error.split_once(": ").unwrap_or(("/artifacts", &error));
                                self.diagnostics
                                    .push(self.diagnostic(&format!("/meta/bruk{at}"), message));
                            }
                        }
                    }
                    self.metadata = metadata;
                }
                Err(error) => self
                    .diagnostics
                    .push(self.diagnostic("/meta/bruk", error.to_string())),
            }
        }
        if self.metadata.name.trim().is_empty() {
            self.metadata.name = self.id().to_owned();
        }
        if self.metadata.max_concurrent_subagents == Some(0) {
            self.diagnostics.push(self.diagnostic(
                "/meta/bruk/max_concurrent_subagents",
                "expected a positive integer",
            ));
        }
        if self
            .metadata
            .max_parallel_steps
            .is_some_and(|n| !(1..=16).contains(&n))
        {
            self.diagnostics.push(self.diagnostic(
                "/meta/bruk/max_parallel_steps",
                "expected a whole number from 1 to 16",
            ));
        }
        if let Err((pointer, message)) = machine::invocation_paths(&self.machine) {
            self.diagnostics.push(self.diagnostic(&pointer, message));
        }
        if let Err(message) = machine::validate(&self.machine) {
            let mut pointer = String::new();
            if let Some((_, path)) = message.rsplit_once(" at $") {
                for part in path.split(['.', '[']).skip(1) {
                    pointer = child(&pointer, part.trim_end_matches(']'));
                }
            }
            self.diagnostics.push(self.diagnostic(&pointer, message));
        }
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    pub fn validate(&self) -> Result<(), Diagnostic> {
        self.diagnostics.first().map_or(Ok(()), |e| Err(e.clone()))
    }

    pub fn id(&self) -> &str {
        self.machine["id"].as_str().unwrap_or_default()
    }
    pub fn authored(&self) -> &Value {
        &self.authored
    }
    pub fn machine(&self) -> &Value {
        &self.machine
    }
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn location(&self, pointer: &str) -> Option<&Location> {
        self.locations.get(pointer)
    }

    /// A missing field is marked at its closest existing parent.
    pub fn diagnostic(&self, pointer: &str, message: impl Into<String>) -> Diagnostic {
        let mut path = pointer;
        let location = loop {
            if let Some(location) = self.location(path) {
                break location;
            }
            path = path.rsplit_once('/').map_or("", |pair| pair.0);
        };
        Diagnostic {
            pointer: pointer.into(),
            line: location.line,
            column: location.column,
            message: message.into(),
        }
    }

    pub fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.machine.to_string()))
    }
}
