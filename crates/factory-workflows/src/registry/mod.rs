//! The single vocabulary shared by the palette, compiler and host.
//! A source includes its namespace. Resolving a source is a table lookup
//! and cannot load a provider, run a command, or sample a delay.

mod compile;
mod events;
mod gates;
pub mod helpers;
mod parallel;
mod scope;
mod sites;
mod trace;
pub mod verification;
pub use sites::{Kind, Site, sites};
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use factory_module_api::{
    Capability, ModuleId, StepTypeId,
    steps::{StepPort, StepTypeDescriptor, StepValueType as Type},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    artifacts::{Artifacts, Contract},
    shell_safety::is_valid_env_name,
    validate_identifier,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operation {
    Agent,
    Shell,
    Gate,
    Comment,
    Status,
    Fail,
    Reset,
    Merge,
    AwaitStops,
    VerifyResolution,
    Module(ModuleId, StepTypeId),
    /// The canonical owner and id, even for an unqualified call.
    Composite(String),
}

impl Operation {
    /// The history key must be identical for a future frozen invocation
    /// and for a recorded dispatch of it, including module step names.
    pub fn step_kind<'a>(&self, src: &'a str) -> &'a str {
        match self {
            Operation::Shell => "shell_command",
            Operation::Agent => "agent_task",
            Operation::Gate => "approval_gate",
            Operation::Comment => "comment_on_issue",
            Operation::Status => "set_issue_status",
            Operation::Module(..) => src.trim_start_matches("module/"),
            _ => src,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Binding {
    Literal,
    Expression,
    /// Only literal text and explicitly trusted text inputs may become code.
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Argument {
    pub port: StepPort,
    pub binding: Binding,
    pub default: Option<Value>,
}

impl Argument {
    fn new(port: StepPort) -> Self {
        Self {
            port,
            binding: Binding::Expression,
            default: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor {
    pub src: String,
    pub title: String,
    pub operation: Operation,
    pub inputs: BTreeMap<String, Argument>,
    pub outputs: BTreeMap<String, StepPort>,
    pub writes: bool,
    pub capabilities: Vec<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composite_artifacts: Option<Artifacts>,
}

impl Descriptor {
    pub fn accepts_artifacts(&self) -> bool {
        self.inputs
            .get("artifacts")
            .is_some_and(|arg| arg.binding == Binding::Literal)
    }

    /// Module ports with the same names keep their original meaning.
    fn enable_artifacts(&mut self) -> Result<(), String> {
        if self.inputs.contains_key("artifacts")
            || self.inputs.contains_key("artifact_versions")
            || self.outputs.contains_key("artifacts")
        {
            return Err("Artifact port conflicts with an existing parameter".into());
        }
        self.inputs.insert(
            "artifacts".into(),
            Argument {
                port: StepPort::new("artifacts", "Local files", Type::Json),
                binding: Binding::Literal,
                default: None,
            },
        );
        Ok(())
    }

    pub fn artifacts(&self, input: &Value) -> Result<Option<Artifacts>, String> {
        if !self.accepts_artifacts() {
            return Ok(None);
        }
        let kind = match self.operation {
            Operation::Agent => Contract::Agent,
            Operation::Composite(_) | Operation::Gate => Contract::Call,
            _ => Contract::Files,
        };
        let mut files = input
            .get("artifacts")
            .map(|v| Artifacts::parse_for(v, kind))
            .transpose()?;
        if self.operation == Operation::Gate
            && files.as_ref().is_some_and(|f| !f.outputs.is_empty())
        {
            return Err("/artifacts/outputs: a review gate only accepts inputs".into());
        }
        if let Some(interface) = &self.composite_artifacts {
            let call = files.get_or_insert_with(Artifacts::default);
            if !call.outputs.is_empty() {
                return Err(
                    "/artifacts/outputs: only the child declares published artifacts".into(),
                );
            }
            for (name, spec) in &call.inputs {
                let at = format!("/artifacts/inputs/{name}");
                let port = interface
                    .inputs
                    .get(name)
                    .ok_or_else(|| format!("{at}: undeclared child artifact input"))?;
                port.compatible(spec)
                    .map_err(|error| format!("{at}: {error}"))?;
            }
            for (name, port) in &interface.inputs {
                if port.required && !call.inputs.contains_key(name) {
                    return Err(format!(
                        "/artifacts/inputs/{name}: required by {}",
                        self.src
                    ));
                }
            }
            call.outputs.clone_from(&interface.outputs);
        }
        Ok(files)
    }

    /// All execution errors use the same envelope. Rejected work never
    /// masquerades as an operation that completed with a negative result.
    pub fn error_fields(&self) -> [StepPort; 2] {
        [
            StepPort::text("message", "Execution error").with_required(true),
            StepPort::text("code", "Error code"),
        ]
    }

    pub fn writes_workspace(&self, input: &Value) -> bool {
        (self.writes && !(self.operation == Operation::Shell && input["writes"] == false))
            || (self.operation == Operation::VerifyResolution && input.get("keep").is_some())
    }

    /// Validate a mapping before binding. Delay dynamic type checks until
    /// input has been evaluated, but always check required and unknown keys.
    pub fn validate(&self, input: &Value, trusted: &BTreeSet<String>) -> Result<(), String> {
        self.check(input, Some(trusted))
    }

    /// Called on the final typed data at the host boundary. Never parse a
    /// value supplied by a previous job as a second template.
    pub fn bind(&self, mut input: Value) -> Result<Value, String> {
        let values = input.as_object_mut().ok_or("expected an input object")?;
        for (name, arg) in &self.inputs {
            if !values.contains_key(name)
                && let Some(default) = &arg.default
            {
                values.insert(name.clone(), default.clone());
            }
        }
        // A single expression preserves its type. The process environment
        // has only text values, including for numbers such as an issue ID.
        if self.operation == Operation::Shell
            && let Some(env) = values.get_mut("env").and_then(Value::as_object_mut)
        {
            for value in env.values_mut() {
                if !value.is_string() {
                    *value = Value::String(if value.is_null() {
                        String::new()
                    } else {
                        value.to_string()
                    });
                }
            }
        }
        if self.accepts_artifacts()
            && let Some(group) = values.get_mut("artifacts").and_then(|f| f.get_mut("group"))
            && (group.is_i64() || group.is_u64())
        {
            *group = Value::String(group.to_string());
        }
        self.check(&input, None)?;
        parallel::picker::filter(&self.operation, &mut input)?;
        Ok(input)
    }

    fn check(&self, input: &Value, trusted: Option<&BTreeSet<String>>) -> Result<(), String> {
        let values = input.as_object().ok_or("expected an input object")?;
        for name in values.keys() {
            if !self.inputs.contains_key(name) {
                return Err(format!("/{name}: no such input on {}", self.src));
            }
        }
        for (name, arg) in &self.inputs {
            let Some(value) = values.get(name) else {
                if arg.port.required && arg.default.is_none() {
                    return Err(format!("/{name}: required by {}", self.src));
                }
                continue;
            };
            if trusted.is_some() && arg.binding == Binding::Literal {
                // Only the history label can be templated. In particular paths,
                // source names and saved version selectors remain literals.
                let dynamic = if name == "artifacts"
                    && let Some(files) = value.as_object()
                {
                    files
                        .iter()
                        .any(|(k, v)| k != "group" && v.to_string().contains("{{"))
                } else {
                    value.to_string().contains("{{")
                };
                if dynamic {
                    return Err(format!("/{name}: expected a literal value"));
                }
            }
            if let Some(trusted) = trusted
                && let Some(s) = value.as_str().filter(|s| s.contains("{{"))
            {
                match arg.binding {
                    Binding::Literal => return Err(format!("/{name}: expected a literal value")),
                    Binding::Command => {
                        let key = s
                            .trim()
                            .strip_prefix("{{")
                            .and_then(|s| s.strip_suffix("}}"))
                            .and_then(|s| s.trim().strip_prefix("inputs."));
                        if !key.is_some_and(|key| {
                            trusted.contains(key) && validate_identifier(key).is_ok()
                        }) {
                            return Err("/command: put untrusted text in env and quote the variable in the command".into());
                        }
                    }
                    Binding::Expression
                        if s.trim().starts_with("{{") && s.trim().ends_with("}}") =>
                    {
                        continue;
                    }
                    _ => {}
                }
            }
            if !arg.port.value_type.accepts(value)
                || (arg.port.required
                    && (value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty())))
            {
                return Err(format!(
                    "/{name}: expected {}",
                    arg.port.value_type.describe()
                ));
            }
        }
        self.artifacts(input)?;
        match &self.operation {
            Operation::Shell => {
                if let Some(env) = values.get("env") {
                    for (name, value) in env.as_object().ok_or("/env: expected an object")? {
                        if !is_valid_env_name(name) || !value.is_string() {
                            return Err(format!(
                                "/env/{name}: expected a valid shell variable name and text"
                            ));
                        }
                    }
                }
            }
            Operation::Gate => {
                if let Some(target) = values.get("revise") {
                    if validate_identifier(target.as_str().unwrap_or_default()).is_err() {
                        return Err("/revise: expected an agent invocation ID".into());
                    }
                    if values.contains_key("choices") {
                        return Err("/revise: revision requires Approve and Request Changes".into());
                    }
                }
                if values.contains_key("lanes") && input["choices"] != "lanes" {
                    return Err("/choices: expected lanes when supplying lane options".into());
                }
                if let Some(choices) = values.get("choices")
                    && choices != "lanes"
                {
                    let mut seen = BTreeSet::new();
                    let choices = choices
                        .as_array()
                        .filter(|c| !c.is_empty())
                        .ok_or("/choices: expected lanes or a nonempty list")?;
                    for (index, choice) in choices.iter().enumerate() {
                        let id = choice["id"].as_str().unwrap_or_default();
                        if validate_identifier(id).is_err()
                            || !seen.insert(id)
                            || choice["label"].as_str().is_none_or(|s| s.trim().is_empty())
                            || choice.as_object().is_none_or(|m| m.len() != 2)
                        {
                            return Err(format!(
                                "/choices/{index}: expected a unique id and nonempty label"
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A simulation can observe selected edges without recording payloads or
/// installing a process-wide logger. The same observer follows composites.
pub trait SimulationObserver: std::fmt::Debug + Send + Sync {
    fn transition(&self, parent: &crate::NodePath, edge: &crate::projection::Transition);
}

#[derive(Clone, Debug)]
pub struct Registry {
    policy: Option<std::sync::Arc<dyn crate::events::BindingPolicy>>,
    observer: Option<std::sync::Arc<dyn SimulationObserver>>,
    entries: BTreeMap<String, Descriptor>,
}

impl Registry {
    /// Sample delays at their midpoint and collect only this session's edges.
    pub fn for_simulation(mut self, observer: std::sync::Arc<dyn SimulationObserver>) -> Self {
        self.policy = None;
        self.observer = Some(observer);
        self
    }

    /// Opt in for a local run. Offline checks and simulations never need a
    /// policy. Bindings alone cannot send data to any recipient.
    pub fn with_event_bindings(
        mut self,
        policy: std::sync::Arc<dyn crate::events::BindingPolicy>,
    ) -> Self {
        self.policy = Some(policy);
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = &Descriptor> {
        self.entries.values()
    }

    pub fn resolve(&self, src: &str) -> Result<&Descriptor, String> {
        self.entries
            .get(src)
            .ok_or_else(|| format!("Unknown or unavailable invocation source '{src}'"))
    }

    fn insert(&mut self, descriptor: Descriptor) -> Result<(), String> {
        if self.entries.contains_key(&descriptor.src) {
            return Err(format!("Duplicate invocation source '{}'", descriptor.src));
        }
        self.entries.insert(descriptor.src.clone(), descriptor);
        Ok(())
    }

    /// Called only for enabled modules. Derive the fully qualified name
    /// here, so a module cannot register in another namespace.
    pub fn module(
        &mut self,
        module: ModuleId,
        step: &StepTypeDescriptor,
        capabilities: &[Capability],
    ) -> Result<(), String> {
        step.validate().map_err(|e| e.to_string())?;
        let mut outputs = common_outputs();
        outputs.extend(step.outputs.iter().map(|p| (p.id.clone(), p.clone())));
        let mut descriptor = Descriptor {
            composite_artifacts: None,
            src: format!("module/{module}/{}", step.id),
            title: step.title.clone(),
            operation: Operation::Module(module, step.id.clone()),
            inputs: step
                .inputs
                .iter()
                .map(|p| (p.id.clone(), Argument::new(p.clone())))
                .collect(),
            outputs,
            writes: step.writes,
            capabilities: capabilities.to_vec(),
        };
        if capabilities.contains(&Capability::AgentEnvironment) {
            // A collision disables this extension for the operation. Its
            // original ports remain available exactly as registered.
            let _ = descriptor.enable_artifacts();
        }
        self.insert(descriptor)
    }
}

fn common_outputs() -> BTreeMap<String, StepPort> {
    use Type::*;
    ports(&[("output", Text), ("exit_code", Integer), ("status", Text)])
}

fn ports(fields: &[(&str, Type)]) -> BTreeMap<String, StepPort> {
    fields
        .iter()
        .map(|&(id, ty)| (id.to_string(), StepPort::new(id, id, ty)))
        .collect()
}

impl Default for Registry {
    fn default() -> Self {
        use Binding::*;
        use Operation::*;
        use Type::*;
        let mut registry = Self {
            observer: None,
            policy: None,
            entries: BTreeMap::new(),
        };
        let mut add = |id: &str,
                       title: &str,
                       operation: Operation,
                       writes: bool,
                       args: &[(&str, Type, bool, Binding)],
                       result: &[(&str, Type)]| {
            let inputs = args
                .iter()
                .map(|&(name, ty, required, binding)| {
                    let port = StepPort::new(name, name, ty).with_required(required);
                    (
                        name.to_owned(),
                        Argument {
                            port,
                            binding,
                            default: None,
                        },
                    )
                })
                .collect();
            let mut outputs = common_outputs();
            outputs.extend(ports(result));
            let capabilities = match operation {
                Shell => vec![Capability::process()],
                Agent => vec![Capability::AgentEnvironment],
                Comment | Status => vec![Capability::network(Vec::<String>::new())],
                _ => vec![],
            };
            registry
                .insert(Descriptor {
                    composite_artifacts: None,
                    src: format!("bruk.{id}"),
                    title: title.into(),
                    operation,
                    inputs,
                    outputs,
                    writes,
                    capabilities,
                })
                .expect("distinct built-ins");
        };
        add(
            "agent",
            "Agent task",
            Agent,
            true,
            &[
                ("prompt", Text, true, Expression),
                ("agent", Text, false, Literal),
                ("conversation", Bool, false, Literal),
                ("provider", Text, false, Literal),
                ("model", Text, false, Literal),
                ("skills", StringList, false, Literal),
                ("mcp", StringList, false, Literal),
                ("inputs", Json, false, Expression),
                ("outputs", StringList, false, Literal),
                ("lanes", Json, false, Expression),
                ("artifacts", Json, false, Literal),
            ],
            &[("final_message", Text), ("artifacts", Json)],
        );
        add(
            "shell",
            "Shell command",
            Shell,
            true,
            &[
                ("command", Text, true, Command),
                ("env", Json, false, Expression),
                ("writes", Bool, false, Literal),
                ("artifacts", Json, false, Literal),
            ],
            &[("stdout", Text), ("stderr", Text), ("artifacts", Json)],
        );
        add(
            "gate",
            "Approval gate",
            Gate,
            false,
            &[
                ("prompt", Text, false, Expression),
                ("choices", Json, false, Literal),
                ("revise", Text, false, Literal),
                ("lanes", Json, false, Expression),
                ("artifacts", Json, false, Literal),
            ],
            &[("choice", Text), ("note", Text), ("review_id", Text)],
        );
        add(
            "comment",
            "Comment on issue",
            Comment,
            false,
            &[("body", Text, true, Expression)],
            &[],
        );
        add(
            "status",
            "Update issue",
            Status,
            false,
            &[
                ("status", Text, false, Expression),
                ("add_labels", StringList, false, Expression),
                ("remove_labels", StringList, false, Expression),
            ],
            &[],
        );
        add(
            "fail",
            "Fail",
            Fail,
            false,
            &[("message", Text, true, Expression)],
            &[],
        );
        add("reset", "Discard changes", Reset, true, &[], &[]);
        add(
            "await_stops",
            "Wait for canceled lanes",
            AwaitStops,
            false,
            &[("block", Text, true, Literal)],
            &[],
        );
        add(
            "merge",
            "Merge lanes",
            Merge,
            true,
            &[
                ("block", Text, false, Literal),
                ("lanes", Json, true, Expression),
            ],
            &[
                ("conflicts", Json),
                ("files", StringList),
                ("changes", Json),
            ],
        );
        add(
            "verify_resolution",
            "Check resolution",
            VerifyResolution,
            false,
            &[
                ("block", Text, false, Literal),
                ("conflicts", Json, true, Expression),
                ("keep", Text, false, Expression),
            ],
            &[("resolved", Bool), ("conflicts", Json)],
        );
        registry
    }
}

/// Input declarations use the same value types as contributed operations.
/// Issue and pull-request objects receive additional validation at launch.
pub fn parameter_port(name: &str, parameter: &crate::chart::Parameter) -> Result<StepPort, String> {
    let ty = match parameter.r#type.as_str() {
        "string" => Type::Text,
        "integer" => Type::Integer,
        "number" => Type::Number,
        "boolean" => Type::Bool,
        "string_list" => Type::StringList,
        "json" | "issue" | "pull_request" => Type::Json,
        ty => return Err(format!("{name}: unknown parameter type '{ty}'")),
    };
    if parameter.default.as_ref().is_some_and(|v| !ty.accepts(v)) {
        return Err(format!("{name}: default must be {}", ty.describe()));
    }
    Ok(StepPort::new(name, name, ty)
        .with_required(parameter.required)
        .with_description(parameter.description.clone()))
}

impl Registry {
    /// The catalog resolves shadowing before registration. The qualified
    /// implementation remains part of the descriptor even for short names.
    pub fn composite(
        &mut self,
        reference: &str,
        canonical: &str,
        doc: &crate::chart::Document,
    ) -> Result<(), String> {
        let metadata = doc.metadata();
        if (reference != doc.id() && reference != canonical)
            || canonical
                .split_once('/')
                .is_none_or(|(ns, id)| ns.is_empty() || id != doc.id())
        {
            return Err(format!(
                "Invalid composite registration '{reference}' for '{canonical}'"
            ));
        }
        let mut descriptor = Descriptor {
            composite_artifacts: metadata.artifacts.clone(),
            src: format!("composite/{reference}"),
            title: metadata.name.clone(),
            operation: Operation::Composite(canonical.into()),
            inputs: BTreeMap::new(),
            outputs: BTreeMap::new(),
            writes: true,
            capabilities: vec![],
        };
        for (name, param) in &metadata.inputs {
            let mut arg = Argument::new(parameter_port(name, param)?);
            arg.default = param.default.clone();
            descriptor.inputs.insert(name.clone(), arg);
        }
        for (name, param) in &metadata.outputs {
            descriptor
                .outputs
                .insert(name.clone(), parameter_port(name, param)?);
        }
        if descriptor.composite_artifacts.is_some() {
            descriptor.enable_artifacts()?;
        }
        self.insert(descriptor)
    }
}

impl Registry {
    pub(crate) fn without_composites(&self) -> Self {
        let mut result = self.clone();
        result
            .entries
            .retain(|_, d| !matches!(d.operation, Operation::Composite(_)));
        result
    }
}
