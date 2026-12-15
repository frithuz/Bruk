//! File contracts are literals in a frozen chart. A source selects one
//! visible version ID. File bytes never enter the expression evaluator.
use crate::{chart::child, expressions::Expression};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_FILES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Artifacts {
    /// Local history label evaluated once, alongside the pinned inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub inputs: BTreeMap<String, FileSpec>,
    pub outputs: BTreeMap<String, FileSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub media_type: String,
    #[serde(default = "default_limit")]
    pub max_bytes: u64,
    #[serde(default = "required")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Schema>,
}

fn default_limit() -> u64 {
    MAX_BYTES
}

fn required() -> bool {
    true
}

/// A versioned JSON object contract. Only local property types and
/// required fields are supported. No external schema resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub version: u32,
    pub properties: BTreeMap<String, Property>,
    #[serde(default)]
    pub required: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Property {
    pub r#type: JsonType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JsonType {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    Array,
    Null,
}

impl Schema {
    fn valid(&self) -> bool {
        let mut names = BTreeSet::new();
        self.version > 0
            && !self.properties.is_empty()
            && self
                .required
                .iter()
                .all(|key| names.insert(key) && self.properties.contains_key(key))
    }

    fn accepts(&self, value: &Value) -> bool {
        let Some(fields) = value.as_object() else {
            return false;
        };
        self.required.iter().all(|key| fields.contains_key(key))
            && self.properties.iter().all(|(key, property)| {
                fields.get(key).is_none_or(|value| match property.r#type {
                    JsonType::String => value.is_string(),
                    JsonType::Integer => value.is_i64() || value.is_u64(),
                    JsonType::Number => value.is_number(),
                    JsonType::Boolean => value.is_boolean(),
                    JsonType::Object => value.is_object(),
                    JsonType::Array => value.is_array(),
                    JsonType::Null => value.is_null(),
                })
            })
    }
}

impl FileSpec {
    pub fn source(&self) -> Option<(String, String)> {
        Expression::parse(self.from.as_deref()?)
            .ok()?
            .artifact_source()
    }

    pub fn input_source(&self) -> Option<String> {
        Expression::parse(self.from.as_deref()?)
            .ok()?
            .artifact_input()
    }

    pub fn is_reply(&self) -> bool {
        self.from.as_deref() == Some("reply")
    }

    /// Only a literal context key can refine a declared step source.
    /// The runtime checks the candidate ID against actual producing visits.
    pub fn select<'a>(&self, scope: &'a Value) -> Option<&'a str> {
        if let Some(version) = &self.version {
            return scope["context"][version.strip_prefix("context.")?].as_str();
        }
        if let Some(name) = self.input_source() {
            return scope["inputs"]["artifacts"][name].as_str();
        }
        let (id, name) = self.source()?;
        scope["steps"][id]["artifacts"][name].as_str()
    }

    pub fn compatible(&self, source: &Self) -> Result<(), &'static str> {
        if !self.media_type.eq_ignore_ascii_case(&source.media_type) {
            return Err("Incompatible artifact media types");
        }
        if let (Some(a), Some(b)) = (&self.schema, &source.schema)
            && a != b
        {
            return Err("Incompatible artifact schemas or versions");
        }
        Ok(())
    }

    fn json(&self) -> bool {
        let media = self.media_type.to_ascii_lowercase();
        media == "application/json" || media.ends_with("+json")
    }

    pub fn validate_bytes(&self, bytes: &[u8]) -> Result<(), &'static str> {
        if bytes.len() as u64 > self.max_bytes {
            return Err("Artifact exceeds its size limit");
        }
        if self.json() {
            let value =
                serde_json::from_slice::<Value>(bytes).map_err(|_| "Invalid JSON artifact")?;
            if self.schema.as_ref().is_some_and(|s| !s.accepts(&value)) {
                return Err("Artifact does not match its JSON schema");
            }
        } else if self.media_type.to_ascii_lowercase().starts_with("text/") {
            std::str::from_utf8(bytes).map_err(|_| "Invalid UTF-8 text artifact")?;
        }
        Ok(())
    }

    fn validate(&self, at: &str, input: bool, kind: Contract) -> Result<(), String> {
        let mapping = input != (kind == Contract::Interface);
        let reply = kind == Contract::Agent && !input && self.is_reply();
        if mapping && self.source().is_none() && self.input_source().is_none() {
            return Err(format!(
                "{at}/from: expected steps.<invocation>.artifacts.<name> or inputs.artifacts.<name>"
            ));
        }
        if !mapping && !reply && self.from.is_some() {
            return Err(format!("{at}/from: invalid artifact source"));
        }
        if let Some(version) = &self.version
            && (!mapping
                || kind == Contract::Interface
                || self.source().is_none()
                || !version
                    .strip_prefix("context.")
                    .is_some_and(|key| crate::validate_identifier(key).is_ok()))
        {
            return Err(format!(
                "{at}/version: expected context.<saved_id> with a declared step source"
            ));
        }
        if reply || matches!(kind, Contract::Interface | Contract::Call) {
            if !self.path.is_empty() {
                return Err(format!(
                    "{at}/path: a reply, review or composite mapping has no local path"
                ));
            }
        } else if self.path.trim().is_empty()
            || self.path.len() > 255
            || matches!(self.path.as_str(), "." | "..")
            || self.path.contains(['/', '\\', ':'])
            || self.path.chars().any(char::is_control)
        {
            return Err(format!("{at}/path: expected a single file name"));
        }
        let token = |s: &str| {
            !s.is_empty()
                && s.len() <= 127
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        };
        if !self
            .media_type
            .split_once('/')
            .is_some_and(|(a, b)| token(a) && token(b))
        {
            return Err(format!(
                "{at}/media_type: expected a media type such as application/xml"
            ));
        }
        if !(1..=MAX_BYTES).contains(&self.max_bytes) {
            return Err(format!(
                "{at}/max_bytes: expected an integer between 1 and {MAX_BYTES}"
            ));
        }
        if self
            .schema
            .as_ref()
            .is_some_and(|s| !self.json() || !s.valid())
        {
            return Err(format!(
                "{at}/schema: expected a positive JSON schema version, typed properties and distinct required property names"
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Contract {
    Files,
    Agent,
    Interface,
    Call,
}

impl Artifacts {
    pub fn parse(value: &Value) -> Result<Self, String> {
        Self::parse_for(value, Contract::Files)
    }

    pub(crate) fn parse_for(value: &Value, kind: Contract) -> Result<Self, String> {
        // Serde also accepts positional sequences for structs. The editor and
        // source diagnostics address named fields, so require mappings here.
        if !value.is_object() {
            return Err("/artifacts: expected named input and output mappings".into());
        }
        let mut spec = serde_json::from_value::<Self>(value.clone()).map_err(|_| {
            for group in ["inputs", "outputs"] {
                if let Some(entries) = value[group].as_object() {
                    for (name, file) in entries {
                        if serde_json::from_value::<FileSpec>(file.clone()).is_err() {
                            let at = child(&format!("/artifacts/{group}"), name);
                            return format!("{at}: expected a file with path, media_type and valid optional fields");
                        }
                    }
                }
            }
            "/artifacts: expected named input and output mappings".into()
        })?;
        if let Some(group) = &spec.group
            && (kind == Contract::Interface
                || group.trim().is_empty()
                || group.len() > 128
                || group.chars().any(char::is_control))
        {
            return Err("/artifacts/group: expected a short, nonempty invocation label".into());
        }
        for (group, files) in [("inputs", &mut spec.inputs), ("outputs", &mut spec.outputs)] {
            let base = format!("/artifacts/{group}");
            if files.len() > MAX_FILES {
                return Err(format!("{base}: too many artifacts (maximum {MAX_FILES})"));
            }
            let mut paths = BTreeSet::new();
            for (name, file) in files {
                let at = child(&base, name);
                let raw = &value[group][name];
                if !raw.is_object() {
                    return Err(format!("{at}: expected a file mapping"));
                }
                if name.len() > 128 || crate::validate_identifier(name).is_err() {
                    return Err(format!("{at}: invalid artifact name"));
                }
                file.validate(&at, group == "inputs", kind)?;
                if let Some(schema) = &mut file.schema {
                    if !raw["schema"]["properties"]
                        .as_object()
                        .is_some_and(|props| props.values().all(Value::is_object))
                    {
                        return Err(format!("{at}/schema: expected named property mappings"));
                    }
                    // Required properties form a set when comparing contracts.
                    schema.required.sort_unstable();
                }
                if !file.path.is_empty() && !paths.insert(file.path.to_lowercase()) {
                    return Err(format!("{at}/path: duplicate artifact path"));
                }
            }
        }
        if spec
            .outputs
            .values()
            .filter(|output| output.is_reply())
            .count()
            > 1
        {
            return Err("/artifacts/outputs: only one output can capture the reply".into());
        }
        Ok(spec)
    }
}
