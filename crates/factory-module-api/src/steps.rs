//! Workflow step types (`step.type`): steps a module adds to Bruk's workflow library.
//!
//! A module that contributes a step type returns a [`WorkflowStepHandler`] from
//! [`Module::step_handlers`](crate::Module::step_handlers), and its manifest lists the type's id
//! ([`ModuleManifest::with_step_type`](crate::ModuleManifest::with_step_type)). The step type then
//! appears in the editor with its [`StepTypeDescriptor`]. Use the module's
//! registered source directly in the chart.
//!
//! ```yaml
//! id: notify-team
//! initial: notify
//! states:
//!   notify:
//!     invoke:
//!       id: send
//!       src: module/acme.chat/post
//!       input: {channel: "#builds", message: Plan ready}
//!       onDone: {target: done}
//!   done: {type: final}
//! ```
//!
//! # Inputs and outputs
//!
//! A step type declares its inputs and outputs in its descriptor ([`StepPort`]s, each with a
//! [`StepValueType`]). Inputs are the keys a step's `invoke.input` may set. The step inspector edits
//! them with a form Bruk draws from the [`SettingsSchema`] the handler returns
//! ([`WorkflowStepHandler::settings_schema`]); each of its fields is one of the inputs. By
//! default the form is [`StepTypeDescriptor::default_schema`], a field per input.
//!
//! Before Bruk calls [`WorkflowStepHandler::execute`], it renders the `{{ }}` expressions in the
//! `invoke.input` values, reads text written for a number or a switch as one, fills in the schema's
//! defaults, and checks every value against the form's field and the input's type
//! ([`StepTypeDescriptor::prepare_inputs`]); a step whose inputs don't fit fails without reaching
//! the module.
//!
//! What the step returns ([`StepExecOutcome`]) becomes its outputs for the steps after it: the
//! summary is `steps.<invocation id>.output`, each declared output is `steps.<invocation id>.<output>`, and
//! `steps.<invocation id>.exit_code` is `0` when it succeeded and `1` when it failed. The chart evaluates
//! these results on `invoke.onDone`. An execution error takes `invoke.onError`.
//!
//! # Usage and cost
//!
//! A step that pays for what it does, such as a model call, says what it used with
//! [`StepExecOutcome::with_usage`]: tokens by kind and, when the service reports it, the cost.
//! Bruk adds it to the run's tokens and cost and shows it on the step, as it does for an agent
//! step. Bruk keeps no price list, so a cost the service doesn't report stays unknown: the tokens
//! count, and the run's cost says it covers only the steps that reported one.
//!
//! # Running
//!
//! Bruk calls [`WorkflowStepHandler::execute`] from the run's thread, while the module is on and
//! counts as busy. The step's environment (the project's variables and its "Agent and steps"
//! secrets) comes as a [`SessionEnvToken`]: pass it to
//! [`ProcessEnvMode::Session`](crate::services::ProcessEnvMode::Session) for a process, or read it
//! with [`EnvironmentService`](crate::services::EnvironmentService). The token is good only for
//! that call. Bruk removes the run's secrets from every log line, the summary, the outputs and the
//! error before anyone sees them.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    CancelToken, ModuleContext, ModuleError, ModuleId, StepTypeId,
    agent::UsageReport,
    services::SessionEnvToken,
    settings::{Field, FieldKind, FieldProblem, SettingsMap, SettingsSchema, SettingsSection},
    verification::{OperationId, OperationVerifier},
};

/// Result fields reserved by the chart adapter and host.
pub const RESERVED_OUTPUTS: [&str; 5] = ["output", "exit_code", "status", "stdout", "stderr"];

/// The longest port id allowed, in bytes.
pub const MAX_PORT_ID_LEN: usize = 64;

/// The host key for a module step, such as `acme.chat/post`. A workflow
/// addresses that step with `invoke.src: module/acme.chat/post`.
pub fn step_type_uses(module: &ModuleId, step: &StepTypeId) -> String {
    format!("{module}/{step}")
}

/// Split a host key of the form `<module id>/<step type id>`, checking both ids.
pub fn split_step_type_uses(uses: &str) -> Option<(ModuleId, StepTypeId)> {
    let (module, step) = uses.trim().split_once('/')?;
    Some((ModuleId::new(module).ok()?, StepTypeId::new(step).ok()?))
}

/// An [inspector panel](crate::views::InspectorPanelContribution) selects steps by
/// their host kind. Use the module's host key for contributed step types. Since API 0.3.
///
/// It is written as text ([`StepKind::parse`]): `"agent_task"`, `"shell_command"`,
/// `"approval_gate"`, `"composite"`, `"loop"`, `"comment_on_issue"`, `"set_issue_status"`,
/// `"fail"`, `"branch"`, `"parallel"`, or `"<module id>/<step type id>"`
/// (`"acme.chat/post"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[non_exhaustive]
pub enum StepKind {
    /// An agent works on a prompt.
    AgentTask,
    /// A shell command.
    ShellCommand,
    /// Waits for someone to approve the run going on.
    ApprovalGate,
    /// A composite that couldn't be opened into its own steps.
    Composite,
    /// Repeats the steps inside it.
    Loop,
    /// Comments on the run's issue.
    CommentOnIssue,
    /// Labels the run's issue, or moves it to a state.
    SetIssueStatus,
    /// Fails on purpose, with its message.
    Fail,
    /// Runs the steps of the first of its cases that holds, or of its `else:`.
    Branch,
    /// Runs its lanes of steps at once.
    Parallel,
    /// A step of a type a module contributes (`step.type`).
    Module {
        module: ModuleId,
        step_type: StepTypeId,
    },
}

impl StepKind {
    /// The kinds of step Bruk runs itself, in the order its docs list them.
    pub const BUILTIN: [StepKind; 10] = [
        StepKind::AgentTask,
        StepKind::ShellCommand,
        StepKind::ApprovalGate,
        StepKind::Composite,
        StepKind::Loop,
        StepKind::CommentOnIssue,
        StepKind::SetIssueStatus,
        StepKind::Fail,
        StepKind::Branch,
        StepKind::Parallel,
    ];

    /// The step type `step_type` of module `module`.
    pub fn module(module: ModuleId, step_type: StepTypeId) -> Self {
        Self::Module { module, step_type }
    }

    /// Reads a kind as it is written: one of Bruk's (`"agent_task"`), or a module's step type as
    /// `<module id>/<step type id>`.
    pub fn parse(text: &str) -> Result<Self, StepKindError> {
        let text = text.trim();
        if let Some(kind) = Self::BUILTIN
            .iter()
            .find(|kind| kind.builtin_name() == Some(text))
        {
            return Ok(kind.clone());
        }
        if text.contains('/') {
            return split_step_type_uses(text)
                .map(|(module, step_type)| Self::Module { module, step_type })
                .ok_or_else(|| StepKindError {
                    kind: text.to_owned(),
                    reason: "a module's step type is `<module id>/<step type id>`, both ids"
                        .to_owned(),
                });
        }
        Err(StepKindError {
            kind: text.to_owned(),
            reason: format!(
                "it is none of Bruk's ({}) and not a module's `<module id>/<step type id>`",
                Self::BUILTIN
                    .iter()
                    .filter_map(StepKind::builtin_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })
    }

    /// The name of one of Bruk's own kinds (`"agent_task"`); `None` for a module's step type.
    pub fn builtin_name(&self) -> Option<&'static str> {
        Some(match self {
            Self::AgentTask => "agent_task",
            Self::ShellCommand => "shell_command",
            Self::ApprovalGate => "approval_gate",
            Self::Composite => "composite",
            Self::Loop => "loop",
            Self::CommentOnIssue => "comment_on_issue",
            Self::SetIssueStatus => "set_issue_status",
            Self::Fail => "fail",
            Self::Branch => "branch",
            Self::Parallel => "parallel",
            Self::Module { .. } => return None,
        })
    }

    /// Whether it is a step type a module contributes.
    pub fn is_module(&self) -> bool {
        matches!(self, Self::Module { .. })
    }
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Module { module, step_type } => {
                write!(f, "{}", step_type_uses(module, step_type))
            }
            builtin => f.write_str(builtin.builtin_name().unwrap_or_default()),
        }
    }
}

impl std::str::FromStr for StepKind {
    type Err = StepKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for StepKind {
    type Error = StepKindError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for StepKind {
    type Error = StepKindError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<StepKind> for String {
    fn from(kind: StepKind) -> Self {
        kind.to_string()
    }
}

/// Why a text isn't a [`StepKind`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("`{kind}` isn't a kind of step Bruk knows: {reason}")]
pub struct StepKindError {
    pub kind: String,
    pub reason: String,
}

/// Whether `id` can name an input or an output: 1 to [`MAX_PORT_ID_LEN`] bytes of lowercase
/// ASCII letters, digits, `_` and `-`, starting with a letter, so it reads well in a
/// `invoke.input` and in `{{ steps.<invocation id>.<output> }}`.
pub fn is_port_id(id: &str) -> bool {
    id.len() <= MAX_PORT_ID_LEN
        && id.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// What an input or output of a step type holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepValueType {
    #[default]
    Text,
    /// A whole number.
    Integer,
    Number,
    /// `true` or `false`.
    Bool,
    /// A list of text.
    StringList,
    /// Any JSON value.
    Json,
}

impl StepValueType {
    /// The type's name, for messages (`"text"`, `"a whole number"`).
    pub fn describe(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Integer => "a whole number",
            Self::Number => "a number",
            Self::Bool => "on or off",
            Self::StringList => "a list of text",
            Self::Json => "any JSON value",
        }
    }

    /// Whether `value` is of this type.
    pub fn accepts(self, value: &Value) -> bool {
        match self {
            Self::Text => value.is_string(),
            Self::Integer => value.as_i64().is_some(),
            Self::Number => value.is_number(),
            Self::Bool => value.is_boolean(),
            Self::StringList => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
            Self::Json => true,
        }
    }

    /// Whether a form field of `kind` gives values of this type.
    pub fn accepts_field(self, kind: &FieldKind) -> bool {
        match self {
            Self::Text => matches!(
                kind,
                FieldKind::Text { .. }
                    | FieldKind::Choice { .. }
                    | FieldKind::Path { .. }
                    | FieldKind::SecretPicker { .. }
            ),
            Self::Integer => matches!(kind, FieldKind::Integer { .. }),
            Self::Number => matches!(kind, FieldKind::Number { .. } | FieldKind::Integer { .. }),
            Self::Bool => matches!(kind, FieldKind::Bool),
            Self::StringList => matches!(kind, FieldKind::StringList),
            Self::Json => true,
        }
    }

    /// `value` as this type, when it's text written for one (`"3"` for a whole number, `"true"`
    /// for a switch), as a rendered `{{ }}` expression is; otherwise `value` as it is.
    pub fn coerce(self, value: Value) -> Value {
        let Value::String(text) = &value else {
            return value;
        };
        let trimmed = text.trim();
        match self {
            Self::Integer => trimmed.parse::<i64>().map(Value::from).unwrap_or(value),
            Self::Number => trimmed
                .parse::<f64>()
                .ok()
                .and_then(|number| serde_json::Number::from_f64(number).map(Value::Number))
                .unwrap_or(value),
            Self::Bool => match trimmed {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => value,
            },
            Self::Text | Self::StringList | Self::Json => value,
        }
    }

    /// A form field for a value of this type, as [`StepTypeDescriptor::default_schema`] draws it.
    pub fn default_field_kind(self) -> FieldKind {
        match self {
            Self::Text => FieldKind::text(),
            Self::Integer => FieldKind::integer(None, None),
            Self::Number => FieldKind::Number {
                min: None,
                max: None,
            },
            Self::Bool => FieldKind::Bool,
            Self::StringList => FieldKind::StringList,
            Self::Json => FieldKind::Json {
                expect_array: false,
            },
        }
    }
}

/// One input or output of a step type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepPort {
    /// The key in a step's `invoke.input` (an input), or the name in `steps.<invocation id>.<id>` (an
    /// output). See [`is_port_id`].
    pub id: String,
    /// Shown to people (`"Channel"`).
    pub label: String,
    #[serde(default)]
    pub value_type: StepValueType,
    #[serde(default)]
    pub description: String,
    /// An input the step needs or an output it must return, even for a negative result.
    #[serde(default)]
    pub required: bool,
}

impl StepPort {
    pub fn new(id: impl Into<String>, label: impl Into<String>, value_type: StepValueType) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value_type,
            description: String::new(),
            required: false,
        }
    }

    /// A text port.
    pub fn text(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new(id, label, StepValueType::Text)
    }
}

setters!(StepPort {
    with_description(description): into String;
    with_required(required): exact bool;
});

/// What a step type is, as the Workflow Editor's palette and step inspector show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepTypeDescriptor {
    /// Unique within the module; a workflow names the type as `<module id>/<id>`.
    pub id: StepTypeId,
    /// Shown to people, and the name a new step gets (`"Post update"`).
    pub title: String,
    /// One line under the title in the palette (`"Posts a message to a chat channel"`).
    #[serde(default)]
    pub subtitle: String,
    /// One or two letters for the type's badge (`"PU"`).
    pub monogram: String,
    /// The keys a step's `invoke.input` may set, in the order the default form shows them.
    #[serde(default)]
    pub inputs: Vec<StepPort>,
    /// What the step gives the steps after it, besides its summary (`steps.<invocation id>.<output>`).
    #[serde(default)]
    pub outputs: Vec<StepPort>,
    /// Whether a step of the type changes the run's files (BRUK-175). One that does can't run in
    /// a parallel block's lane until lanes that write have copies of their own: a workflow with
    /// one there doesn't run. A type that doesn't say writes.
    #[serde(default = "writes_by_default")]
    pub writes: bool,
}

/// What [`StepTypeDescriptor::writes`] is for a type that doesn't say: it writes.
fn writes_by_default() -> bool {
    true
}

impl StepTypeDescriptor {
    pub fn new(id: StepTypeId, title: impl Into<String>, monogram: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            subtitle: String::new(),
            monogram: monogram.into(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            writes: true,
        }
    }

    /// The input `id`.
    pub fn input(&self, id: &str) -> Option<&StepPort> {
        self.inputs.iter().find(|port| port.id == id)
    }

    /// The output `id`.
    pub fn output(&self, id: &str) -> Option<&StepPort> {
        self.outputs.iter().find(|port| port.id == id)
    }

    /// Checks the descriptor itself: it has a title and a badge of one or two letters, and its
    /// inputs and outputs have ids ([`is_port_id`]), each once, with no output Bruk records
    /// itself ([`RESERVED_OUTPUTS`]).
    pub fn validate(&self) -> Result<(), StepTypeError> {
        let step_type = self.id.clone();
        if self.title.trim().is_empty() {
            return Err(StepTypeError::MissingTitle { step_type });
        }
        let letters = self.monogram.trim().chars().count();
        if !(1..=2).contains(&letters) {
            return Err(StepTypeError::BadMonogram {
                step_type,
                monogram: self.monogram.clone(),
            });
        }
        for (ports, output) in [(&self.inputs, false), (&self.outputs, true)] {
            let mut seen = std::collections::BTreeSet::new();
            for port in ports {
                if !is_port_id(&port.id) {
                    return Err(StepTypeError::BadPortId {
                        step_type,
                        id: port.id.clone(),
                    });
                }
                if !seen.insert(port.id.as_str()) {
                    return Err(StepTypeError::DuplicatePort {
                        step_type,
                        id: port.id.clone(),
                    });
                }
                if output && RESERVED_OUTPUTS.contains(&port.id.as_str()) {
                    return Err(StepTypeError::ReservedOutput {
                        step_type,
                        id: port.id.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Checks a step inspector form for this type: every field is one of the inputs, of a kind
    /// that gives values of the input's type.
    pub fn check_schema(&self, schema: &SettingsSchema) -> Result<(), StepTypeError> {
        for field in schema.fields() {
            let Some(input) = self.input(&field.id) else {
                return Err(StepTypeError::UnknownField {
                    step_type: self.id.clone(),
                    field: field.id.clone(),
                });
            };
            if !input.value_type.accepts_field(&field.kind) {
                return Err(StepTypeError::FieldTypeMismatch {
                    step_type: self.id.clone(),
                    field: field.id.clone(),
                    expected: input.value_type,
                });
            }
        }
        Ok(())
    }

    /// The form [`WorkflowStepHandler::settings_schema`] gives unless a handler says otherwise:
    /// one section with a field per input, in order, required when the input is.
    pub fn default_schema(&self) -> SettingsSchema {
        if self.inputs.is_empty() {
            return SettingsSchema::new();
        }
        let mut section = SettingsSection::new("inputs", "Inputs");
        for input in &self.inputs {
            let mut field = Field::new(
                input.id.clone(),
                input.label.clone(),
                input.value_type.default_field_kind(),
            )
            .with_required(input.required);
            if !input.description.is_empty() {
                field = field.with_description(input.description.clone());
            }
            section = section.with_item(field);
        }
        SettingsSchema::new().with_section(section)
    }

    /// `values` with text written for a number or a switch read as one, for the inputs of those
    /// types (a rendered `{{ }}` expression is always text).
    pub fn coerce_inputs(&self, values: &SettingsMap) -> SettingsMap {
        values
            .iter()
            .map(|(id, value)| {
                let value = match self.input(id) {
                    Some(input) => input.value_type.coerce(value.clone()),
                    None => value.clone(),
                };
                (id.clone(), value)
            })
            .collect()
    }

    /// What Bruk does with a step's `invoke.input`, its `{{ }}` expressions rendered, before the step
    /// runs: reads text written for a number or a switch as one ([`Self::coerce_inputs`]), fills
    /// in `schema`'s defaults, and checks every value against its field and its input
    /// ([`Self::check_inputs`]). The inputs the step gets, or what's wrong with them.
    pub fn prepare_inputs(
        &self,
        schema: &SettingsSchema,
        with: &SettingsMap,
    ) -> Result<SettingsMap, Vec<FieldProblem>> {
        let inputs = schema.resolve(&self.coerce_inputs(with));
        let mut problems = schema.check_values(&inputs);
        for problem in self.check_inputs(&inputs) {
            if !problems.iter().any(|known| known.field == problem.field) {
                problems.push(problem);
            }
        }
        if problems.is_empty() {
            Ok(inputs)
        } else {
            Err(problems)
        }
    }

    /// Problems with a step's input values: a key that isn't an input, a required input without a
    /// value (or with blank text), and a value of the wrong type.
    pub fn check_inputs(&self, values: &SettingsMap) -> Vec<FieldProblem> {
        let mut problems = Vec::new();
        for id in values.keys() {
            if self.input(id).is_none() {
                problems.push(FieldProblem::new(
                    id.clone(),
                    format!("isn't an input of {}", self.title),
                ));
            }
        }
        for input in &self.inputs {
            match values.get(&input.id).filter(|value| !value.is_null()) {
                None if input.required => {
                    problems.push(FieldProblem::new(input.id.clone(), "is required"));
                }
                None => {}
                Some(value) if !input.value_type.accepts(value) => {
                    problems.push(FieldProblem::new(
                        input.id.clone(),
                        format!("has to be {}", input.value_type.describe()),
                    ));
                }
                Some(value)
                    if input.required && value.as_str().is_some_and(|s| s.trim().is_empty()) =>
                {
                    problems.push(FieldProblem::new(input.id.clone(), "is required"));
                }
                Some(_) => {}
            }
        }
        problems
    }
}

setters!(StepTypeDescriptor {
    with_subtitle(subtitle): into String;
    with_input(inputs): push StepPort;
    with_output(outputs): push StepPort;
    with_writes(writes): exact bool;
});

/// A problem with a [`StepTypeDescriptor`], or with its form.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepTypeError {
    #[error("step type `{step_type}` has no title")]
    MissingTitle { step_type: StepTypeId },
    #[error("step type `{step_type}` has the badge `{monogram}`; a badge is one or two letters")]
    BadMonogram {
        step_type: StepTypeId,
        monogram: String,
    },
    #[error(
        "step type `{step_type}` has the input or output `{id}`, which isn't an id (lowercase letters, digits, '_' and '-', starting with a letter)"
    )]
    BadPortId { step_type: StepTypeId, id: String },
    #[error("step type `{step_type}` lists the input or output `{id}` more than once")]
    DuplicatePort { step_type: StepTypeId, id: String },
    #[error(
        "step type `{step_type}` declares the output `{id}`, which Bruk records for every step itself"
    )]
    ReservedOutput { step_type: StepTypeId, id: String },
    #[error(
        "the form of step type `{step_type}` has the field `{field}`, which isn't one of its inputs"
    )]
    UnknownField {
        step_type: StepTypeId,
        field: String,
    },
    #[error(
        "the form of step type `{step_type}` has the field `{field}`, whose values aren't {}",
        expected.describe()
    )]
    FieldTypeMismatch {
        step_type: StepTypeId,
        field: String,
        expected: StepValueType,
    },
}

/// One step a run asks a step type to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepExecRequest {
    /// Recorded before dispatch. Keep this with the receipt for an exact lookup on recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    /// The run's id.
    #[serde(default)]
    pub run_id: String,
    /// The step's id in the workflow (`notify`); its outputs are `steps.<step_id>.<output>`.
    pub step_id: String,
    /// The step's name, as the run shows it.
    #[serde(default)]
    pub step_name: String,
    /// The step's inputs: its `invoke.input`, with `{{ }}` expressions rendered and the form's defaults
    /// filled in, each checked against its input's type.
    #[serde(default)]
    pub inputs: SettingsMap,
    /// The run's working directory: its worktree, or the project's own checkout.
    #[serde(default)]
    pub working_dir: PathBuf,
    /// Bruk's id for the project, as in
    /// [`SettingsScope::Project`](crate::services::SettingsScope::Project).
    #[serde(default)]
    pub project_id: Option<u64>,
    #[serde(default)]
    pub project_name: String,
    /// The issue the run is for, when it's for one.
    #[serde(default)]
    pub issue_number: Option<u32>,
    /// One-based visit to this invocation path when available. Use `operation_id` for correlation.
    #[serde(default)]
    pub attempt: Option<u32>,
    /// The step's environment: the project's variables and "Agent and steps" secrets. Good only
    /// during this call.
    pub env_token: SessionEnvToken,
}

impl StepExecRequest {
    pub fn new(step_id: impl Into<String>, env_token: SessionEnvToken) -> Self {
        Self {
            operation_id: None,
            run_id: String::new(),
            step_id: step_id.into(),
            step_name: String::new(),
            inputs: SettingsMap::new(),
            working_dir: PathBuf::new(),
            project_id: None,
            project_name: String::new(),
            issue_number: None,
            attempt: None,
            env_token,
        }
    }

    /// The text input `id`, trimmed; `None` when it isn't set or is blank.
    pub fn text_input(&self, id: &str) -> Option<&str> {
        self.inputs
            .get(id)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    /// The switch input `id`; `None` when it isn't set.
    pub fn bool_input(&self, id: &str) -> Option<bool> {
        self.inputs.get(id).and_then(Value::as_bool)
    }

    /// The whole-number input `id`; `None` when it isn't set.
    pub fn integer_input(&self, id: &str) -> Option<i64> {
        self.inputs.get(id).and_then(Value::as_i64)
    }
}

setters!(StepExecRequest {
    with_operation_id(operation_id): some_exact OperationId;
    with_run_id(run_id): into String;
    with_step_name(step_name): into String;
    with_inputs(inputs): exact SettingsMap;
    with_working_dir(working_dir): into PathBuf;
    with_project_id(project_id): some_exact u64;
    with_project_name(project_name): into String;
    with_issue_number(issue_number): some_exact u32;
    with_attempt(attempt): some_exact u32;
});

/// Whether a step did what it was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepStatus {
    #[default]
    Succeeded,
    /// It ran, and what it was for didn't happen (a check found problems, a service said no),
    /// as a command that exits with a non-zero status.
    Failed,
}

/// What a step did.
///
/// Return `Err` from [`WorkflowStepHandler::execute`] for an execution error (`invoke.onError`).
/// When the service answers negatively, a [`StepStatus::Failed`] outcome delivers that result
/// to `invoke.onDone` with exit code 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepExecOutcome {
    #[serde(default)]
    pub status: StepStatus,
    /// What the step did, in a line or a paragraph (`"Posted to #builds"`): the step's preview,
    /// and `steps.<invocation id>.output`.
    #[serde(default)]
    pub summary: String,
    /// The step's declared outputs, as text: `steps.<invocation id>.<output>`. Bruk leaves out any it
    /// doesn't declare.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    /// What the step used of a paid service, such as a model call's tokens and cost. Bruk adds
    /// it to the run's tokens and cost and shows it on the step. Count each token once, as an
    /// agent's [`UsageReport`] does (cached tokens apart from the input, reasoning apart from the
    /// output), and fill in [`UsageReport::cost_micros`] only with what the service reports it
    /// cost. Leave it `None` when the service doesn't say: Bruk has no price list to work it
    /// out from, so the step's tokens count, its cost stays unknown, and the run's cost says it
    /// covers only the steps that reported one. The report's `scope` and context window mean
    /// nothing here. Since API 0.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageReport>,
}

impl StepExecOutcome {
    /// A step that did what it was asked.
    pub fn succeeded(summary: impl Into<String>) -> Self {
        Self {
            status: StepStatus::Succeeded,
            summary: summary.into(),
            outputs: BTreeMap::new(),
            usage: None,
        }
    }

    /// A step that ran, and whose work failed.
    pub fn failed(summary: impl Into<String>) -> Self {
        Self {
            status: StepStatus::Failed,
            summary: summary.into(),
            outputs: BTreeMap::new(),
            usage: None,
        }
    }

    /// Sets the output `id`.
    #[must_use]
    pub fn with_output(mut self, id: impl Into<String>, value: impl Into<String>) -> Self {
        self.outputs.insert(id.into(), value.into());
        self
    }

    /// Says what the step used: its tokens and, when the service reports it, its cost. See
    /// [`StepExecOutcome::usage`].
    #[must_use]
    pub fn with_usage(mut self, usage: UsageReport) -> Self {
        self.usage = Some(usage);
        self
    }

    pub fn is_success(&self) -> bool {
        self.status == StepStatus::Succeeded
    }
}

/// How a [`StepLogEntry`] is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepLogLevel {
    #[default]
    Info,
    Warning,
    Error,
}

/// One line of a step's log, shown in the run's transcript as the step runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepLogEntry {
    #[serde(default)]
    pub level: StepLogLevel,
    pub message: String,
}

impl StepLogEntry {
    pub fn new(level: StepLogLevel, message: impl Into<String>) -> Self {
        Self {
            level,
            message: message.into(),
        }
    }

    pub fn info(message: impl Into<String>) -> Self {
        Self::new(StepLogLevel::Info, message)
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self::new(StepLogLevel::Warning, message)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::new(StepLogLevel::Error, message)
    }
}

/// An in-process measurement scoped to one step execution. The host owns
/// the parent, clock and export policy. Complete the HTTP operation as soon
/// as the transport returns and the generation before validating step output.
pub trait ModelRequest {
    fn response(&mut self, status: Option<u16>, outcome: crate::telemetry::Outcome);
    fn finish(
        self: Box<Self>,
        outcome: crate::telemetry::Outcome,
        reported_model: Option<&str>,
        usage: Option<UsageReport>,
        incomplete: bool,
    );
}

/// Where a running step's log lines go. Bruk redacts each line on its own, so don't split a
/// value across lines. Closures `Fn(StepLogEntry)` are sinks too.
pub trait StepLogSink: Send + Sync {
    /// Start only for an actual model invocation. Ordinary log sinks and
    /// calls without an approved operation context remain uninstrumented.
    fn model_request(&self, _requested_model: &str) -> Option<Box<dyn ModelRequest + '_>> {
        None
    }

    fn log(&self, entry: StepLogEntry);

    fn info(&self, message: &str) {
        self.log(StepLogEntry::info(message));
    }

    fn warning(&self, message: &str) {
        self.log(StepLogEntry::warning(message));
    }

    fn error(&self, message: &str) {
        self.log(StepLogEntry::error(message));
    }
}

impl<F> StepLogSink for F
where
    F: Fn(StepLogEntry) + Send + Sync,
{
    fn log(&self, entry: StepLogEntry) {
        self(entry);
    }
}

/// A workflow step type (`step.type`). See [the module docs](self).
///
/// Bruk calls these only while the module is on: [`WorkflowStepHandler::descriptor`] and
/// [`WorkflowStepHandler::settings_schema`] once, when the module is turned on, and
/// [`WorkflowStepHandler::execute`] from a run's thread for each step of the type.
pub trait WorkflowStepHandler: Send + Sync {
    /// Only offer a verifier when the provider can prove the outcome for the exact request.
    fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
        None
    }

    /// What the step type is. Keep it constant.
    fn descriptor(&self) -> StepTypeDescriptor;

    /// The step inspector's form for a step of this type, whose values are the step's `invoke.input`.
    /// Every field has to be one of the descriptor's inputs
    /// ([`StepTypeDescriptor::check_schema`]); Bruk refuses the module otherwise. A secret
    /// picker field keeps the picked secret's reference in the workflow; read the secret with
    /// [`SecretsService::get_picked`](crate::services::SecretsService::get_picked). Asked for
    /// once, when the module is turned on; keep it constant.
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(self.descriptor().default_schema())
    }

    /// Runs one step: `request.inputs` holds its checked inputs, `log` takes the lines its
    /// transcript shows as it runs. Stop and return [`ModuleError::Cancelled`] once `cancel`
    /// fires (the run was stopped).
    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError>;
}

impl fmt::Debug for dyn WorkflowStepHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WorkflowStepHandler")
            .field(&self.descriptor().id)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn post() -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_subtitle("Posts a message to a chat channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message"))
            .with_input(StepPort::new("retries", "Retries", StepValueType::Integer))
            .with_input(StepPort::new("silent", "Silent", StepValueType::Bool))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    #[test]
    fn uses_names_a_module_and_one_of_its_step_types() {
        let uses = step_type_uses(
            &ModuleId::from_static("acme.chat"),
            &StepTypeId::from_static("post"),
        );
        assert_eq!(uses, "acme.chat/post");
        let (module, step) = split_step_type_uses(&uses).unwrap();
        assert_eq!(module, "acme.chat");
        assert_eq!(step, "post");
        for bad in [
            "acme.chat",
            "/post",
            "acme.chat/",
            "Acme/post",
            "a/b/c",
            "a/Post",
        ] {
            assert!(split_step_type_uses(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn step_kinds_are_written_as_a_workflow_names_them() {
        for kind in StepKind::BUILTIN {
            let written = kind.to_string();
            assert_eq!(StepKind::parse(&written).unwrap(), kind, "{written}");
            assert!(!kind.is_module());
        }
        assert_eq!(StepKind::AgentTask.to_string(), "agent_task");
        assert_eq!(
            StepKind::parse(" shell_command ").unwrap(),
            StepKind::ShellCommand
        );
        assert!(StepKind::parse("open_pull_request").is_err());
        let post = StepKind::parse("acme.chat/post").unwrap();
        assert_eq!(
            post,
            StepKind::module(
                ModuleId::from_static("acme.chat"),
                StepTypeId::from_static("post")
            )
        );
        assert!(post.is_module());
        assert_eq!(post.builtin_name(), None);
        assert_eq!(
            serde_json::to_value(&post).unwrap(),
            json!("acme.chat/post")
        );
        assert_eq!(
            serde_json::from_value::<StepKind>(json!("shell_command")).unwrap(),
            StepKind::ShellCommand
        );

        let unknown = StepKind::parse("agent").unwrap_err();
        assert!(
            unknown
                .to_string()
                .starts_with("`agent` isn't a kind of step Bruk knows")
        );
        assert!(unknown.reason.contains("agent_task"), "{unknown}");
        assert!(StepKind::parse("Acme/post").is_err());
        assert!(StepKind::parse("module_step").is_err());
        assert!(serde_json::from_value::<StepKind>(json!("a/b/c")).is_err());
    }

    #[test]
    fn descriptors_check_their_badge_and_ports() {
        post().validate().unwrap();
        let id = || StepTypeId::from_static("x");
        assert!(matches!(
            StepTypeDescriptor::new(id(), " ", "X").validate(),
            Err(StepTypeError::MissingTitle { .. })
        ));
        assert!(matches!(
            StepTypeDescriptor::new(id(), "X", "XYZ").validate(),
            Err(StepTypeError::BadMonogram { .. })
        ));
        assert!(matches!(
            StepTypeDescriptor::new(id(), "X", "X")
                .with_input(StepPort::text("Bad Id", "Bad"))
                .validate(),
            Err(StepTypeError::BadPortId { .. })
        ));
        assert!(matches!(
            StepTypeDescriptor::new(id(), "X", "X")
                .with_output(StepPort::text("a", "A"))
                .with_output(StepPort::text("a", "A"))
                .validate(),
            Err(StepTypeError::DuplicatePort { .. })
        ));
        let reserved = StepTypeDescriptor::new(id(), "X", "X")
            .with_output(StepPort::text("exit_code", "Exit"))
            .validate()
            .unwrap_err();
        assert_eq!(
            reserved.to_string(),
            "step type `x` declares the output `exit_code`, which Bruk records for every step itself"
        );
        assert!(matches!(
            StepTypeDescriptor::new(id(), "X", "X")
                .with_output(StepPort::new("status", "Status", StepValueType::Bool))
                .validate(),
            Err(StepTypeError::ReservedOutput { .. })
        ));
        // An input and an output may share a name.
        StepTypeDescriptor::new(id(), "X", "X")
            .with_input(StepPort::text("url", "URL"))
            .with_output(StepPort::text("url", "URL"))
            .validate()
            .unwrap();
    }

    #[test]
    fn the_default_form_has_a_field_per_input_and_fits_the_descriptor() {
        let descriptor = post();
        let schema = descriptor.default_schema();
        schema.validate().unwrap();
        descriptor.check_schema(&schema).unwrap();
        let ids: Vec<&str> = schema.fields().map(|field| field.id.as_str()).collect();
        assert_eq!(ids, ["channel", "message", "retries", "silent"]);
        assert!(schema.field("channel").unwrap().required);
        assert_eq!(schema.field("silent").unwrap().kind, FieldKind::Bool);
        assert!(
            StepTypeDescriptor::new(StepTypeId::from_static("x"), "X", "X")
                .default_schema()
                .is_empty()
        );
    }

    #[test]
    fn a_form_may_only_edit_inputs_with_fields_of_their_type() {
        let descriptor = post();
        let stray = SettingsSchema::new().with_section(
            SettingsSection::new("s", "S").with_item(Field::new(
                "colour",
                "Colour",
                FieldKind::text(),
            )),
        );
        assert!(matches!(
            descriptor.check_schema(&stray),
            Err(StepTypeError::UnknownField { .. })
        ));
        let wrong = SettingsSchema::new().with_section(
            SettingsSection::new("s", "S").with_item(Field::new(
                "retries",
                "Retries",
                FieldKind::Bool,
            )),
        );
        assert_eq!(
            descriptor.check_schema(&wrong).unwrap_err().to_string(),
            "the form of step type `post` has the field `retries`, whose values aren't a whole number"
        );
        let picker = SettingsSchema::new().with_section(
            SettingsSection::new("s", "S").with_item(Field::new(
                "channel",
                "Channel",
                FieldKind::secret_picker(),
            )),
        );
        descriptor.check_schema(&picker).unwrap();
    }

    #[test]
    fn inputs_are_coerced_from_rendered_text_and_checked() {
        let descriptor = post();
        let values: SettingsMap = [
            ("channel".to_owned(), json!("#builds")),
            ("retries".to_owned(), json!(" 3 ")),
            ("silent".to_owned(), json!("true")),
        ]
        .into_iter()
        .collect();
        let coerced = descriptor.coerce_inputs(&values);
        assert_eq!(coerced["retries"], json!(3));
        assert_eq!(coerced["silent"], json!(true));
        assert!(descriptor.check_inputs(&coerced).is_empty());

        let bad: SettingsMap = [
            ("channel".to_owned(), json!("  ")),
            ("retries".to_owned(), json!("many")),
            ("colour".to_owned(), json!("red")),
        ]
        .into_iter()
        .collect();
        let problems: Vec<String> = descriptor
            .check_inputs(&descriptor.coerce_inputs(&bad))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            problems,
            [
                "colour isn't an input of Post update",
                "channel is required",
                "retries has to be a whole number",
            ]
        );
        assert_eq!(
            descriptor.check_inputs(&SettingsMap::new())[0].to_string(),
            "channel is required"
        );
    }

    #[test]
    fn requests_and_outcomes_cross_the_boundary_as_json() {
        let request = StepExecRequest::new("notify", SessionEnvToken::new("session-1"))
            .with_run_id("run-7")
            .with_inputs(
                [("channel".to_owned(), json!("#builds"))]
                    .into_iter()
                    .collect(),
            )
            .with_issue_number(42);
        assert_eq!(request.text_input("channel"), Some("#builds"));
        assert_eq!(request.text_input("message"), None);
        let back: StepExecRequest =
            serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
        assert_eq!(back, request);

        let outcome = StepExecOutcome::succeeded("Posted").with_output("message_id", "m-1");
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(
            json,
            json!({ "status": "succeeded", "summary": "Posted", "outputs": { "message_id": "m-1" } })
        );
        assert!(StepExecOutcome::failed("No").status == StepStatus::Failed);
        let minimal: StepExecOutcome = serde_json::from_value(json!({})).unwrap();
        assert!(minimal.is_success());
        assert_eq!(minimal.usage, None);

        let paid = StepExecOutcome::succeeded("Answered").with_usage(
            UsageReport::default()
                .with_input_tokens(120)
                .with_output_tokens(30)
                .with_cost_micros(450)
                .with_model("acme/small"),
        );
        let json = serde_json::to_value(&paid).unwrap();
        assert_eq!(json["usage"]["input_tokens"], 120);
        assert_eq!(json["usage"]["cost_micros"], 450);
        let back: StepExecOutcome = serde_json::from_value(json).unwrap();
        assert_eq!(back, paid);
        assert_eq!(back.usage.unwrap().total_tokens(), 150);

        let descriptor: StepTypeDescriptor = serde_json::from_value(json!({
            "id": "post", "title": "Post update", "monogram": "PU",
            "inputs": [{ "id": "channel", "label": "Channel" }]
        }))
        .unwrap();
        assert_eq!(descriptor.inputs[0].value_type, StepValueType::Text);
        assert!(!descriptor.inputs[0].required);
    }

    #[test]
    fn closures_are_log_sinks() {
        let lines = std::sync::Mutex::new(Vec::new());
        let sink = |entry: StepLogEntry| lines.lock().unwrap().push(entry);
        let sink: &dyn StepLogSink = &sink;
        sink.info("one");
        sink.warning("two");
        assert_eq!(
            *lines.lock().unwrap(),
            [StepLogEntry::info("one"), StepLogEntry::warning("two")]
        );
    }
}
