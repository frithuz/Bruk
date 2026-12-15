//! Literal shell output declarations. The path is a file name inside an
//! empty directory provided by the runner for just this invocation.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifacts {
    pub outputs: BTreeMap<String, FileOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileOutput {
    pub path: String,
    pub media_type: String,
    #[serde(default = "default_limit")]
    pub max_bytes: u64,
}

fn default_limit() -> u64 {
    MAX_BYTES
}

impl Artifacts {
    pub fn output(&self) -> Result<(&str, &FileOutput), &'static str> {
        let mut entries = self.outputs.iter();
        let (Some((name, output)), None) = (entries.next(), entries.next()) else {
            return Err("expected exactly one named file output");
        };
        if name.len() > 128 || crate::validate_identifier(name).is_err() {
            return Err("invalid artifact name");
        }
        if output.path.is_empty()
            || output.path.len() > 255
            || matches!(output.path.as_str(), "." | "..")
            || output.path.contains(['/', '\\', ':'])
            || output.path.chars().any(char::is_control)
        {
            return Err("expected a single file name within the output directory");
        }
        let token = |s: &str| {
            !s.is_empty()
                && s.len() <= 127
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        };
        if !output
            .media_type
            .split_once('/')
            .is_some_and(|(a, b)| token(a) && token(b))
        {
            return Err("expected a media type such as application/xml");
        }
        if !(1..=MAX_BYTES).contains(&output.max_bytes) {
            return Err("expected max_bytes between 1 and 8388608");
        }
        Ok((name, output))
    }
}
