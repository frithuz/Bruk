//! A signed event can identify several files. Give each declared port a
//! bounded ordinal in the existing v1 string map. No port name, path, media
//! type, label, output text or arbitrary workflow field crosses this boundary.
use super::Writer;
use crate::storage::artifacts::valid_id;
use factory_workflow_runtime::execution::Visit;
use factory_workflows::{artifacts::MAX_FILES, machine::Work};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) enum Bindings<'a> {
    Inputs(&'a Visit),
    Result(&'a Visit, Option<&'a Value>),
}

impl Bindings<'_> {
    pub(super) fn add_allowed_fields(
        self,
        writer: &Writer<'_>,
        fields: &mut BTreeMap<String, String>,
    ) {
        let visit = match self {
            Self::Inputs(visit) | Self::Result(visit, _) => visit,
        };
        // A legacy module can have an ordinary JSON port called artifacts.
        let Some(scope) = &visit.artifacts else {
            return;
        };
        let work = &visit.work;
        let declarations = &work.input["artifacts"];
        // Composite calls and failures before dispatch have only a result.
        if matches!(self, Self::Inputs(_)) || !fields.contains_key("operation_id") {
            let role = if work.review_id().is_some() {
                "review"
            } else {
                "input"
            };
            for (i, name) in ports(&declarations["inputs"]).enumerate() {
                // A candidate can name an absent optional file. Only a
                // verified pin supplied to this exact visit counts.
                let version = scope
                    .inputs
                    .as_ref()
                    .and_then(|pins| pins.get(name))
                    .map(String::as_str)
                    .filter(|v| work.input["artifact_versions"][name] == *v);
                fields.insert(
                    format!("artifact_{role}_{}", i + 1),
                    reference(writer, version, None),
                );
            }
        }
        if let Self::Result(_, result) = self {
            for (i, name) in ports(&declarations["outputs"]).enumerate() {
                let version = result.and_then(|result| result["artifacts"][name].as_str());
                fields.insert(
                    format!("artifact_output_{}", i + 1),
                    reference(writer, version, Some((work, name))),
                );
            }
        }
    }
}

fn ports(declared: &Value) -> impl Iterator<Item = &String> {
    let mut names: Vec<_> = declared
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .collect();
    names.sort_unstable();
    names.into_iter().take(MAX_FILES)
}

/// The capture and input reader have already verified the original. Use
/// only that immutable index entry, even after the bytes are retired.
fn reference(writer: &Writer<'_>, version: Option<&str>, output: Option<(&Work, &str)>) -> String {
    let Some(version) = version.filter(|id| valid_id(id)) else {
        return "missing".into();
    };
    let Ok(Some(record)) = writer
        .db
        .artifact_version(writer.project, writer.id, version)
    else {
        return "missing".into();
    };
    if output.is_some_and(|(work, name)| {
        record.attempt != work.id.attempt
            || record.invocation != work.id.path.to_string()
            || record.name != name
    }) || record.sha256.len() != 64
        || !record
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return "missing".into();
    }
    if record.sensitive {
        return "withheld".into();
    }
    format!("original:{version}:sha256:{}", record.sha256)
}
