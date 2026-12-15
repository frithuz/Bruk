//! A positive list of v1 fields. Settings, the checkpoint and each recipient
//! use the same field names. An addition to the contract starts withheld.
use super::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeSet;
use workflow::{Data, Declaration, Declarations, FieldType};

const EXECUTION: &[&str] = &[
    "workflow_id",
    "workflow_version",
    "step_id",
    "step_execution_id",
    "step_attempt",
    "composite_path",
    "lane_id",
    "gate_id",
    "outcome",
    "failure",
    "provider",
    "reported_model",
    "agent_sha256",
    "duration_ns",
    "environment",
];
const METADATA: &[&str] = &[
    "workflow.id",
    "workflow.source_sha256",
    "workflow.execution_sha256",
    "composites.id",
    "composites.source_sha256",
    "composites.execution_sha256",
    "frozen_execution_sha256",
    "agents.id",
    "agents.sha256",
    "skills.id",
    "skills.sha256",
    "models.step_id",
    "models.provider",
    "models.model",
    "settings.max_parallel_steps",
    "settings.max_concurrent_subagents",
    "settings.step_timeout_seconds",
    "settings.isolated_worktree",
    "modules.id",
    "modules.version",
    "bruk_version",
    "bruk_build",
    "runtime_version",
    "repository.base_commit",
    "repository.dirty",
    "repository.snapshot_sha256",
    "system.os_name",
    "system.os_version",
    "system.os_build",
    "system.architecture",
    "system.hardware_model",
    "system.cpu_model",
    "system.physical_cores",
    "system.logical_cores",
    "system.performance_cores",
    "system.efficiency_cores",
    "system.gpu_model",
    "system.gpu_cores",
];
const CONDITIONS: &[&str] = &[
    "conditions.installed_bytes",
    "conditions.available_bytes",
    "conditions.memory_pressure",
    "conditions.power_source",
    "conditions.low_power_mode",
    "conditions.thermal_state",
];

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub(in crate::telemetry) struct Scope {
    events: BTreeMap<String, Declaration>,
    workflows: BTreeSet<String>,
    steps: BTreeSet<String>,
    pub(super) execution: BTreeSet<String>,
    pub(super) metadata: BTreeSet<String>,
    trace: bool,
}

fn paths(text: &str, catalog: &[&str]) -> Option<BTreeSet<String>> {
    if text.len() > 4096 {
        return None;
    }
    text.split([',', ' ', '\n', '\t', '\r'])
        .filter(|s| !s.is_empty())
        .map(|s| (catalog.contains(&s) || CONDITIONS.contains(&s)).then(|| s.to_owned()))
        .collect()
}

impl Scope {
    pub(in crate::telemetry) fn parse(
        events: &str,
        execution: &str,
        metadata: &str,
        trace: bool,
    ) -> Option<Self> {
        let mut scope = Self {
            execution: paths(execution, EXECUTION)?,
            metadata: paths(metadata, METADATA)?,
            trace,
            ..Default::default()
        };
        if !events.is_empty() {
            if events.len() > workflow::MAX_BYTES {
                return None;
            }
            let schemas: Vec<Declarations> = if events.starts_with('[') {
                serde_json::from_str(events).ok()?
            } else {
                vec![serde_json::from_str(events).ok()?]
            };
            for schema in schemas {
                schema.validate().ok()?;
                scope.workflows.extend(schema.workflow_id);
                scope.steps.extend(schema.steps.into_values());
                for (name, event) in schema.events {
                    if scope.events.insert(name, event).is_some() {
                        return None;
                    }
                }
            }
            if scope.events.len() > workflow::MAX_EVENTS || scope.steps.len() > workflow::MAX_STEPS
            {
                return None;
            }
        }
        Some(scope)
    }

    pub(in crate::telemetry) fn intersect(mut self, host: &Self) -> Self {
        self.trace &= host.trace;
        self.execution.retain(|key| host.execution.contains(key));
        self.metadata.retain(|key| host.metadata.contains(key));
        self.workflows.retain(|id| host.workflows.contains(id));
        self.steps.retain(|id| host.steps.contains(id));
        self.events.retain(|name, event| {
            let Some(allowed) = host.events.get(name) else {
                return false;
            };
            event.fields.retain(|key, field| {
                let Some(other) = allowed.fields.get(key) else {
                    return false;
                };
                field.values.retain(|v| other.values.contains(v));
                field.kind == other.kind
                    && (field.kind != FieldType::Category || !field.values.is_empty())
            });
            true
        });
        if self.events.is_empty() {
            self.execution.clear();
        }
        self
    }

    pub(super) fn include_context(&mut self, other: &Self) {
        self.execution.extend(other.execution.iter().cloned());
        self.metadata.extend(other.metadata.iter().cloned());
        self.workflows.extend(other.workflows.iter().cloned());
        self.steps.extend(other.steps.iter().cloned());
        self.trace |= other.trace;
    }

    pub(in crate::telemetry) fn allows(&self, name: &str) -> bool {
        if name == workflow::METADATA_EVENT {
            !self.metadata.is_empty()
        } else {
            self.events.contains_key(name)
        }
    }

    pub(in crate::telemetry) fn preview(&self) -> Option<String> {
        if self.events.is_empty() && self.metadata.is_empty() {
            return None;
        }
        let mut lines = vec![
            "Event name, schema version, event and run IDs, occurrence and observation times"
                .to_owned(),
        ];
        if self.trace {
            lines.push("Trace and span IDs when available".into());
        }
        let list = |items: &BTreeSet<String>| items.iter().cloned().collect::<Vec<_>>().join(", ");
        if !self.events.is_empty() {
            lines.push("Kind and provenance".into());
            for (name, decl) in &self.events {
                let mut line = name.clone();
                for (key, field) in &decl.fields {
                    let kind = match field.kind {
                        FieldType::Category => field.values.join(" | "),
                        FieldType::Boolean => "boolean".into(),
                        FieldType::Count => "count".into(),
                        FieldType::Reference => "opaque reference".into(),
                        FieldType::ArtifactVersion => "file version ID".into(),
                    };
                    line.push_str(&format!(" · {key} ({kind})"));
                }
                lines.push(line);
            }
            if !self.execution.is_empty() {
                lines.push(format!("Execution · {}", list(&self.execution)));
            }
        }
        if !self.metadata.is_empty() {
            lines.push(format!("run.metadata · partial, {}", list(&self.metadata)));
        }
        if self
            .execution
            .iter()
            .chain(&self.metadata)
            .any(|k| k.starts_with("conditions."))
        {
            lines.push("Conditions include observed_ns".into());
        }
        for (ids, label, enabled) in [
            (
                &self.workflows,
                "Shared workflow IDs",
                self.execution.contains("workflow_id")
                    || self.metadata.contains("workflow.id")
                    || self.metadata.contains("composites.id"),
            ),
            (
                &self.steps,
                "Shared step IDs",
                self.execution.contains("step_id") || self.metadata.contains("models.step_id"),
            ),
        ] {
            if enabled && !ids.is_empty() {
                lines.push(format!("{label} · {}", list(ids)));
            }
        }
        Some(lines.join("\n"))
    }

    fn identity(&self, path: &str, value: &str) -> bool {
        // Reject hardware UUIDs even if a platform reports one in place
        // of a model string. Do not hash or otherwise persist the value.
        if path.starts_with("system.") && Uuid::try_parse(value).is_ok() {
            return false;
        }
        if valid_id(value, 32) {
            return true;
        }
        match path {
            "workflow.id" | "composites.id" | "workflow_id" => self.workflows.contains(value),
            "models.step_id" | "step_id" => self.steps.contains(value),
            "agents.id" | "skills.id" | "composite_path" => false,
            _ => true,
        }
    }

    // Walk the serialized typed structure so the positive list and preview
    // cannot diverge. Prune empty rows, including their lengths. Rebuild the
    // typed value before handing it to any sink.
    fn retain(&self, value: &mut Value, path: &str, paths: &BTreeSet<String>) -> bool {
        match value {
            Value::Object(map) => {
                map.retain(|key, value| {
                    let child = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    self.retain(value, &child, paths)
                });
                !map.is_empty()
            }
            Value::Array(items) => {
                items.retain_mut(|item| self.retain(item, path, paths));
                !items.is_empty()
            }
            _ => {
                path == "partial"
                    || path == "conditions.observed_ns"
                        && paths.iter().any(|key| key.starts_with("conditions."))
                    || paths.contains(path) && value.as_str().is_none_or(|s| self.identity(path, s))
            }
        }
    }

    fn filter<T: Serialize + DeserializeOwned>(
        &self,
        data: &mut T,
        paths: &BTreeSet<String>,
    ) -> Option<()> {
        let mut value = serde_json::to_value(&*data).ok()?;
        let original = value.clone();
        self.retain(&mut value, "", paths);
        if value != original && value.get("partial").is_some() {
            value["partial"] = Value::Bool(true);
        }
        *data = serde_json::from_value(value).ok()?;
        Some(())
    }

    pub(super) fn execution(&self, data: &mut workflow::Execution) -> Option<()> {
        self.filter(data, &self.execution)
    }

    pub(super) fn narrow(&self, record: &mut workflow::Record) -> Option<()> {
        if !self.trace {
            record.trace = None;
        }
        match &mut record.data {
            Data::Metadata(snapshot) => self.filter(snapshot, &self.metadata)?,
            Data::Event(event) => {
                let declaration = self.events.get(&event.name)?;
                event.fields.retain(|key, value| {
                    declaration
                        .fields
                        .get(key)
                        .is_some_and(|spec| spec.accepts(value))
                });
                self.execution(&mut event.execution)?;
            }
        }
        Some(())
    }
}
