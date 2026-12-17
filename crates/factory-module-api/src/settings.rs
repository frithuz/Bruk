//! Settings pages the host draws from a declarative schema, so modules never depend on Bruk's UI.
//!
//! A module describes its settings as a [`SettingsSchema`]: sections of typed [`Field`]s,
//! read-only [`InfoRow`]s, [`Notice`] callouts and [`SettingAction`] buttons. Bruk renders it
//! with its own controls (themes, fonts, VoiceOver and UI tests come for free), stores what people
//! enter through [`SettingsStore`](crate::services::SettingsStore), and calls the module back when
//! someone presses an action button.
//!
//! The same schema serves an agent's settings page
//! ([`AgentProvider::settings_schema`](crate::agent::AgentProvider::settings_schema)) and a
//! module's settings pane in Settings › Modules
//! ([`ModuleSettingsHandler`](crate::ModuleSettingsHandler)).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Setting values by field id.
pub type SettingsMap = BTreeMap<String, Value>;

/// A whole settings page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SettingsSchema {
    pub sections: Vec<SettingsSection>,
}

impl SettingsSchema {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.sections.iter().all(|section| section.items.is_empty())
    }

    /// Every item of every section, in order.
    pub fn items(&self) -> impl Iterator<Item = &SettingsItem> {
        self.sections
            .iter()
            .flat_map(|section| section.items.iter())
    }

    /// Every field, in order.
    pub fn fields(&self) -> impl Iterator<Item = &Field> {
        self.items().filter_map(|item| match item {
            SettingsItem::Field(field) => Some(field),
            _ => None,
        })
    }

    pub fn field(&self, id: &str) -> Option<&Field> {
        self.fields().find(|field| field.id == id)
    }

    /// Each field's default value, for fields that have one.
    pub fn defaults(&self) -> SettingsMap {
        self.fields()
            .filter_map(|field| Some((field.id.clone(), field.default.clone()?)))
            .collect()
    }

    /// `values` with defaults filled in for fields that have no value (or a `null` one).
    pub fn resolve(&self, values: &SettingsMap) -> SettingsMap {
        let mut resolved = self.defaults();
        for (id, value) in values {
            if !value.is_null() {
                resolved.insert(id.clone(), value.clone());
            }
        }
        resolved
    }

    /// Whether an item is shown for these (resolved) values: items without
    /// `visible_when` always are.
    pub fn is_visible(item: &SettingsItem, resolved: &SettingsMap) -> bool {
        item.visible_when()
            .is_none_or(|condition| condition.matches(resolved))
    }

    /// The values of fields linked to a session option (`model`, `mode`, ...), keyed by
    /// [`Field::session_option_key`]. Hosts use these as the defaults a step or chat can override.
    pub fn session_options(&self, values: &SettingsMap) -> SettingsMap {
        let resolved = self.resolve(values);
        self.fields()
            .filter_map(|field| {
                let key = field.session_option_key.as_ref()?;
                Some((key.clone(), resolved.get(&field.id)?.clone()))
            })
            .collect()
    }

    /// Checks the schema itself: ids are unique and not empty, conditions refer to fields that
    /// exist, no two fields set the same session option, and defaults fit their fields.
    pub fn validate(&self) -> Result<(), SchemaError> {
        let mut section_ids = BTreeSet::new();
        for section in &self.sections {
            if section.id.is_empty() {
                return Err(SchemaError::EmptyId);
            }
            if !section_ids.insert(section.id.as_str()) {
                return Err(SchemaError::DuplicateId {
                    id: section.id.clone(),
                });
            }
        }

        let mut item_ids = BTreeSet::new();
        for item in self.items() {
            if let SettingsItem::Action(action) = item
                && let Some(label) = &action.private_input
                && (label.trim().is_empty()
                    || label.len() > 256
                    || label.contains(char::is_control))
            {
                return Err(SchemaError::InvalidPrivateLabel);
            }
            if item.id().is_empty() {
                return Err(SchemaError::EmptyId);
            }
            if !item_ids.insert(item.id()) {
                return Err(SchemaError::DuplicateId {
                    id: item.id().to_owned(),
                });
            }
        }

        let field_ids: BTreeSet<&str> = self.fields().map(|field| field.id.as_str()).collect();
        for item in self.items() {
            if let Some(condition) = item.visible_when()
                && let Some(field) = condition
                    .referenced_fields()
                    .into_iter()
                    .find(|field| !field_ids.contains(field))
            {
                return Err(SchemaError::UnknownConditionField {
                    item: item.id().to_owned(),
                    field: field.to_owned(),
                });
            }
        }

        let mut option_keys: BTreeMap<&str, &str> = BTreeMap::new();
        for field in self.fields() {
            if matches!(field.kind, FieldKind::SecretPicker { .. }) && field.default.is_some() {
                return Err(SchemaError::InvalidDefault {
                    field: field.id.clone(),
                    message: "picks one of Bruk's secrets, so it can't have a default".to_owned(),
                });
            }
            if let Some(default) = &field.default {
                field
                    .kind
                    .check(default)
                    .map_err(|message| SchemaError::InvalidDefault {
                        field: field.id.clone(),
                        message,
                    })?;
            }
            if let Some(key) = &field.session_option_key
                && let Some(first) = option_keys.insert(key, &field.id)
            {
                return Err(SchemaError::DuplicateSessionOptionKey {
                    key: key.clone(),
                    first: first.to_owned(),
                    second: field.id.clone(),
                });
            }
        }
        Ok(())
    }

    /// Problems with `values` for this schema: required fields left empty, and values of the
    /// wrong type or out of range. Hidden fields aren't checked, and keys the schema doesn't know
    /// are ignored (they may come from an older version of the module).
    pub fn check_values(&self, values: &SettingsMap) -> Vec<FieldProblem> {
        let resolved = self.resolve(values);
        let mut problems = Vec::new();
        for item in self.items() {
            let SettingsItem::Field(field) = item else {
                continue;
            };
            if !Self::is_visible(item, &resolved) {
                continue;
            }
            let problem = match resolved.get(&field.id) {
                None => field.required.then(|| "is required".to_owned()),
                Some(value) => match field.kind.check(value) {
                    Err(message) => Some(message),
                    Ok(()) if field.required && is_blank(value) => Some("is required".to_owned()),
                    Ok(()) => None,
                },
            };
            if let Some(message) = problem {
                problems.push(FieldProblem {
                    field: field.id.clone(),
                    message,
                });
            }
        }
        problems
    }
}

setters!(SettingsSchema {
    with_section(sections): push SettingsSection;
});

fn is_blank(value: &Value) -> bool {
    match value {
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// A titled group of items on a settings page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SettingsSection {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub items: Vec<SettingsItem>,
}

impl SettingsSection {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: None,
            items: Vec::new(),
        }
    }
}

setters!(SettingsSection {
    with_description(description): some String;
    with_item(items): push SettingsItem;
});

/// One row of a section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SettingsItem {
    Field(Field),
    InfoRow(InfoRow),
    Notice(Notice),
    Action(SettingAction),
}

impl SettingsItem {
    pub fn id(&self) -> &str {
        match self {
            Self::Field(field) => &field.id,
            Self::InfoRow(row) => &row.id,
            Self::Notice(notice) => &notice.id,
            Self::Action(action) => &action.id,
        }
    }

    pub fn visible_when(&self) -> Option<&FieldCondition> {
        match self {
            Self::Field(field) => field.visible_when.as_ref(),
            Self::Action(action) => action.visible_when.as_ref(),
            Self::InfoRow(_) | Self::Notice(_) => None,
        }
    }
}

impl From<Field> for SettingsItem {
    fn from(field: Field) -> Self {
        Self::Field(field)
    }
}

impl From<InfoRow> for SettingsItem {
    fn from(row: InfoRow) -> Self {
        Self::InfoRow(row)
    }
}

impl From<Notice> for SettingsItem {
    fn from(notice: Notice) -> Self {
        Self::Notice(notice)
    }
}

impl From<SettingAction> for SettingsItem {
    fn from(action: SettingAction) -> Self {
        Self::Action(action)
    }
}

/// A value people can set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Field {
    /// The key the value is stored under.
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: FieldKind,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub visible_when: Option<FieldCondition>,
    /// Links the field to a session option (`"model"`, `"reasoning_effort"`, `"mode"`): its
    /// value is the default that a workflow step or a chat can override for one session.
    #[serde(default)]
    pub session_option_key: Option<String>,
}

impl Field {
    pub fn new(id: impl Into<String>, label: impl Into<String>, kind: FieldKind) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            kind,
            default: None,
            required: false,
            visible_when: None,
            session_option_key: None,
        }
    }
}

setters!(Field {
    with_description(description): some String;
    with_default(default): some Value;
    with_required(required): exact bool;
    with_visible_when(visible_when): some_exact FieldCondition;
    with_session_option_key(session_option_key): some String;
});

/// What kind of value a [`Field`] holds, and so which control the host draws for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FieldKind {
    /// A switch; the value is `true` or `false`.
    Bool,
    /// A pop-up menu; the value is the chosen [`SelectChoice::value`].
    Choice {
        options: Vec<SelectChoice>,
        /// Also accept a value typed in that isn't one of the options (a model id, say).
        #[serde(default)]
        allow_custom: bool,
    },
    Text {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        multiline: bool,
    },
    /// A whole number.
    Integer {
        #[serde(default)]
        min: Option<i64>,
        #[serde(default)]
        max: Option<i64>,
    },
    Number {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
    /// A list of strings, one per line.
    StringList,
    /// A file or folder, with a picker.
    Path {
        #[serde(default)]
        pick_directory: bool,
    },
    /// Any JSON value, edited as text.
    Json {
        #[serde(default)]
        expect_array: bool,
    },
    /// One of the secrets kept in Bruk (Settings › Secrets), picked from a list, so the module
    /// can use an API key or token without it ever being typed into, or shown on, its page.
    ///
    /// The value is the picked secret's reference: an opaque string, never the secret itself.
    /// Read the secret it stands for with
    /// [`SecretsService::get_picked`](crate::services::SecretsService::get_picked) when it's
    /// needed. A secret picker can't have a default. Since API 0.2.
    SecretPicker {
        /// Shown while no secret is picked (`"Choose your OpenRouter key"`).
        #[serde(default)]
        placeholder: Option<String>,
    },
}

impl FieldKind {
    pub fn choice(options: impl IntoIterator<Item = SelectChoice>) -> Self {
        Self::Choice {
            options: options.into_iter().collect(),
            allow_custom: false,
        }
    }

    pub fn text() -> Self {
        Self::Text {
            placeholder: None,
            multiline: false,
        }
    }

    pub fn integer(min: Option<i64>, max: Option<i64>) -> Self {
        Self::Integer { min, max }
    }

    /// [`FieldKind::SecretPicker`] without a placeholder.
    pub fn secret_picker() -> Self {
        Self::SecretPicker { placeholder: None }
    }

    /// Whether `value` fits this kind; the error reads after the field's label (`"is required"`).
    pub fn check(&self, value: &Value) -> Result<(), String> {
        match self {
            Self::Bool if value.is_boolean() => Ok(()),
            Self::Bool => Err("has to be on or off".to_owned()),
            Self::Choice {
                options,
                allow_custom,
            } => {
                let Some(chosen) = value.as_str() else {
                    return Err("has to be one of the choices".to_owned());
                };
                if *allow_custom || options.iter().any(|option| option.value == chosen) {
                    Ok(())
                } else {
                    Err(format!("`{chosen}` isn't one of the choices"))
                }
            }
            Self::Text { .. } | Self::Path { .. } if value.is_string() => Ok(()),
            Self::Text { .. } | Self::Path { .. } => Err("has to be text".to_owned()),
            Self::SecretPicker { .. } if value.is_string() => Ok(()),
            Self::SecretPicker { .. } => Err("has to be one of Bruk's secrets".to_owned()),
            Self::Integer { min, max } => {
                let Some(number) = value.as_i64() else {
                    return Err("has to be a whole number".to_owned());
                };
                check_range(number, *min, *max)
            }
            Self::Number { min, max } => {
                let Some(number) = value.as_f64() else {
                    return Err("has to be a number".to_owned());
                };
                check_range(number, *min, *max)
            }
            Self::StringList => match value.as_array() {
                Some(items) if items.iter().all(Value::is_string) => Ok(()),
                _ => Err("has to be a list of text".to_owned()),
            },
            Self::Json { expect_array } if *expect_array && !value.is_array() => {
                Err("has to be a JSON list".to_owned())
            }
            Self::Json { .. } => Ok(()),
        }
    }
}

fn check_range<T: PartialOrd + fmt::Display>(
    number: T,
    min: Option<T>,
    max: Option<T>,
) -> Result<(), String> {
    if let Some(min) = min.filter(|min| number < *min) {
        return Err(format!("has to be at least {min}"));
    }
    if let Some(max) = max.filter(|max| number > *max) {
        return Err(format!("has to be at most {max}"));
    }
    Ok(())
}

/// One option of a [`FieldKind::Choice`], a model in
/// [`AgentStatus::available_models`](crate::agent::AgentStatus::available_models), or an effort
/// level in [`AgentStatus::available_efforts`](crate::agent::AgentStatus::available_efforts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SelectChoice {
    pub value: String,
    pub label: String,
    /// Shown beside the label: what the option does (`"Fastest for everyday tasks"`).
    #[serde(default)]
    pub description: Option<String>,
    /// The heading the option is listed under. Options with the same group are listed together,
    /// groups in the order their first option comes; options without one come first.
    #[serde(default)]
    pub group: Option<String>,
}

impl SelectChoice {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description: None,
            group: None,
        }
    }
}

setters!(SelectChoice {
    with_description(description): some String;
    with_group(group): some String;
});

/// When an item is shown, decided from the current setting values (defaults filled in).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FieldCondition {
    Equals {
        field: String,
        value: Value,
    },
    NotEquals {
        field: String,
        value: Value,
    },
    OneOf {
        field: String,
        values: Vec<Value>,
    },
    /// The field has a value that isn't `null`, empty text or an empty list.
    IsSet {
        field: String,
    },
    All {
        conditions: Vec<FieldCondition>,
    },
    Any {
        conditions: Vec<FieldCondition>,
    },
    Not {
        condition: Box<FieldCondition>,
    },
}

impl FieldCondition {
    pub fn equals(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::Equals {
            field: field.into(),
            value: value.into(),
        }
    }

    pub fn not_equals(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::NotEquals {
            field: field.into(),
            value: value.into(),
        }
    }

    pub fn one_of<V: Into<Value>>(
        field: impl Into<String>,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        Self::OneOf {
            field: field.into(),
            values: values.into_iter().map(Into::into).collect(),
        }
    }

    pub fn is_set(field: impl Into<String>) -> Self {
        Self::IsSet {
            field: field.into(),
        }
    }

    pub fn all(conditions: impl IntoIterator<Item = FieldCondition>) -> Self {
        Self::All {
            conditions: conditions.into_iter().collect(),
        }
    }

    pub fn any(conditions: impl IntoIterator<Item = FieldCondition>) -> Self {
        Self::Any {
            conditions: conditions.into_iter().collect(),
        }
    }

    pub fn negate(condition: FieldCondition) -> Self {
        Self::Not {
            condition: Box::new(condition),
        }
    }

    /// Evaluates the condition. A missing value counts as `null`.
    pub fn matches(&self, values: &SettingsMap) -> bool {
        let get = |field: &str| values.get(field).unwrap_or(&Value::Null);
        match self {
            Self::Equals { field, value } => get(field) == value,
            Self::NotEquals { field, value } => get(field) != value,
            Self::OneOf { field, values } => values.contains(get(field)),
            Self::IsSet { field } => {
                let value = get(field);
                !value.is_null() && !is_blank(value)
            }
            Self::All { conditions } => conditions.iter().all(|c| c.matches(values)),
            Self::Any { conditions } => conditions.iter().any(|c| c.matches(values)),
            Self::Not { condition } => !condition.matches(values),
        }
    }

    /// The field ids the condition reads.
    pub fn referenced_fields(&self) -> Vec<&str> {
        let mut fields = Vec::new();
        self.collect_fields(&mut fields);
        fields
    }

    fn collect_fields<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Equals { field, .. }
            | Self::NotEquals { field, .. }
            | Self::OneOf { field, .. }
            | Self::IsSet { field } => out.push(field),
            Self::All { conditions } | Self::Any { conditions } => {
                for condition in conditions {
                    condition.collect_fields(out);
                }
            }
            Self::Not { condition } => condition.collect_fields(out),
        }
    }
}

/// How a [`Notice`] or [`InfoRow`] is coloured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NoticeTone {
    #[default]
    Info,
    Warning,
    Error,
}

/// A read-only line, such as the Node.js version and path the Codex module found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InfoRow {
    pub id: String,
    pub label: String,
    pub value: String,
    /// Draw the value in the monospaced font (paths, versions, commands).
    #[serde(default)]
    pub monospace: bool,
    #[serde(default)]
    pub tone: Option<NoticeTone>,
}

impl InfoRow {
    pub fn new(id: impl Into<String>, label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            monospace: false,
            tone: None,
        }
    }
}

setters!(InfoRow {
    with_monospace(monospace): exact bool;
    with_tone(tone): some_exact NoticeTone;
});

/// A link shown with a [`Notice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Link {
    pub label: String,
    pub url: String,
}

impl Link {
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }
}

/// A callout, such as Antigravity's note that it shares the login keychain with your own `agy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Notice {
    pub id: String,
    #[serde(default)]
    pub tone: NoticeTone,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub link: Option<Link>,
}

impl Notice {
    pub fn new(
        id: impl Into<String>,
        tone: NoticeTone,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            tone,
            title: title.into(),
            body: body.into(),
            link: None,
        }
    }
}

setters!(Notice {
    with_link(link): some_exact Link;
});

/// A button. Pressing it calls
/// [`AgentProvider::invoke_setting_action`](crate::agent::AgentProvider::invoke_setting_action)
/// (on an agent's page) or
/// [`ModuleSettingsHandler::invoke_setting_action`](crate::ModuleSettingsHandler::invoke_setting_action)
/// (on a module's settings pane) with its id and the page's current values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SettingAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    /// On a module pane, ask for one masked value alongside this button.
    /// Only the label is part of the schema. The value is passed directly
    /// to [`ModuleSettingsHandler::invoke_private_action`](crate::ModuleSettingsHandler::invoke_private_action).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_input: Option<String>,
    /// Ask for confirmation first and draw the button as destructive.
    #[serde(default)]
    pub destructive: bool,
    #[serde(default)]
    pub visible_when: Option<FieldCondition>,
}

impl SettingAction {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            destructive: false,
            private_input: None,
            visible_when: None,
        }
    }
}

setters!(SettingAction {
    with_private_input(private_input): some String;
    with_description(description): some String;
    with_destructive(destructive): exact bool;
    with_visible_when(visible_when): some_exact FieldCondition;
});

/// What the host does after a [`SettingAction`] ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SettingActionOutcome {
    /// Nothing more.
    Ok,
    /// Ask for the schema again (a new [`InfoRow`] value, say).
    RefreshSchema,
    /// Ask for the agent's status again. On a module's settings pane, the same as
    /// `RefreshSchema`.
    RefreshStatus,
}

/// A problem with a [`SettingsSchema`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SchemaError {
    #[error("a private input needs a short single-line label")]
    InvalidPrivateLabel,
    #[error("a section or item has an empty id")]
    EmptyId,
    #[error("the id `{id}` is used more than once")]
    DuplicateId { id: String },
    #[error("`{item}` is shown depending on `{field}`, which isn't a field of this schema")]
    UnknownConditionField { item: String, field: String },
    #[error("fields `{first}` and `{second}` both set the session option `{key}`")]
    DuplicateSessionOptionKey {
        key: String,
        first: String,
        second: String,
    },
    #[error("the default of `{field}` doesn't fit the field: it {message}")]
    InvalidDefault { field: String, message: String },
}

/// A setting value that doesn't fit its field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FieldProblem {
    pub field: String,
    /// Reads after the field's label (`"is required"`, `"has to be at most 10"`).
    pub message: String,
}

impl FieldProblem {
    /// `message` reads after the field's label (`"is required"`).
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for FieldProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.field, self.message)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_private_action_has_a_label_but_no_field_or_default() {
        let schema = |label: &str| {
            SettingsSchema::new().with_section(
                SettingsSection::new("auth", "Authentication")
                    .with_item(SettingAction::new("sign-in", "Sign in").with_private_input(label)),
            )
        };
        let valid = schema("Token");
        assert!(valid.validate().is_ok());
        assert_eq!(valid.fields().count(), 0);
        assert!(valid.defaults().is_empty());
        assert_eq!(
            schema(" ").validate(),
            Err(SchemaError::InvalidPrivateLabel)
        );
        let encoded = serde_json::to_value(&valid).unwrap();
        assert_eq!(
            serde_json::from_value::<SettingsSchema>(encoded).unwrap(),
            valid
        );
    }

    fn codex_like() -> SettingsSchema {
        SettingsSchema::new()
            .with_section(
                SettingsSection::new("defaults", "Defaults")
                    .with_item(
                        Field::new(
                            "model",
                            "Model",
                            FieldKind::Choice {
                                options: vec![
                                    SelectChoice::new("gpt-6.2-sol", "Sol"),
                                    SelectChoice::new("gpt-5.3-codex", "Codex"),
                                ],
                                allow_custom: true,
                            },
                        )
                        .with_default("gpt-6.2-sol")
                        .with_session_option_key("model"),
                    )
                    .with_item(
                        Field::new(
                            "effort",
                            "Reasoning effort",
                            FieldKind::choice([
                                SelectChoice::new("low", "Low"),
                                SelectChoice::new("high", "High"),
                            ]),
                        )
                        .with_default("low")
                        .with_session_option_key("reasoning_effort"),
                    ),
            )
            .with_section(
                SettingsSection::new("node", "Node.js")
                    .with_item(
                        Field::new("use_system_node", "Use my Node.js", FieldKind::Bool)
                            .with_default(false),
                    )
                    .with_item(
                        Field::new(
                            "node_path",
                            "Node.js path",
                            FieldKind::Path {
                                pick_directory: false,
                            },
                        )
                        .with_required(true)
                        .with_visible_when(FieldCondition::equals("use_system_node", true)),
                    )
                    .with_item(Field::new(
                        "max_turns",
                        "Max turns",
                        FieldKind::integer(Some(1), Some(50)),
                    ))
                    .with_item(
                        InfoRow::new("node_found", "Detected", "v22.11.0").with_monospace(true),
                    )
                    .with_item(SettingAction::new("redetect", "Re-detect"))
                    .with_item(Notice::new(
                        "no_sandbox",
                        NoticeTone::Warning,
                        "No sandbox",
                        "Commands run unsandboxed.",
                    )),
            )
    }

    #[test]
    fn a_well_formed_schema_validates() {
        codex_like().validate().unwrap();
    }

    #[test]
    fn validate_rejects_duplicates_and_dangling_conditions() {
        let duplicate =
            codex_like().with_section(SettingsSection::new("more", "More").with_item(Field::new(
                "model",
                "Model",
                FieldKind::text(),
            )));
        assert_eq!(
            duplicate.validate(),
            Err(SchemaError::DuplicateId { id: "model".into() })
        );

        let dangling =
            SettingsSchema::new().with_section(SettingsSection::new("s", "S").with_item(
                SettingAction::new("go", "Go").with_visible_when(FieldCondition::is_set("missing")),
            ));
        assert!(matches!(
            dangling.validate(),
            Err(SchemaError::UnknownConditionField { .. })
        ));

        let two_models = SettingsSchema::new().with_section(
            SettingsSection::new("s", "S")
                .with_item(Field::new("a", "A", FieldKind::text()).with_session_option_key("model"))
                .with_item(
                    Field::new("b", "B", FieldKind::text()).with_session_option_key("model"),
                ),
        );
        assert!(matches!(
            two_models.validate(),
            Err(SchemaError::DuplicateSessionOptionKey { .. })
        ));

        let bad_default = SettingsSchema::new()
            .with_section(SettingsSection::new("s", "S").with_item(
                Field::new("n", "N", FieldKind::integer(Some(1), None)).with_default(0),
            ));
        assert!(matches!(
            bad_default.validate(),
            Err(SchemaError::InvalidDefault { .. })
        ));
    }

    #[test]
    fn check_values_skips_hidden_fields_and_reports_bad_ones() {
        let schema = codex_like();
        assert_eq!(schema.check_values(&SettingsMap::new()), Vec::new());

        let values: SettingsMap = [
            ("use_system_node".to_owned(), json!(true)),
            ("effort".to_owned(), json!("extreme")),
            ("max_turns".to_owned(), json!(80)),
            ("model".to_owned(), json!("my-own-model")),
            ("left_over".to_owned(), json!("from an old version")),
        ]
        .into_iter()
        .collect();
        let problems: Vec<String> = schema
            .check_values(&values)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            problems,
            [
                "effort `extreme` isn't one of the choices",
                "node_path is required",
                "max_turns has to be at most 50",
            ]
        );
    }

    #[test]
    fn conditions_evaluate_against_resolved_values() {
        let values: SettingsMap = [
            ("mode".to_owned(), json!("acp")),
            ("path".to_owned(), json!("")),
        ]
        .into_iter()
        .collect();
        assert!(FieldCondition::one_of("mode", ["acp", "cli"]).matches(&values));
        assert!(!FieldCondition::is_set("path").matches(&values));
        assert!(FieldCondition::negate(FieldCondition::is_set("other")).matches(&values));
        assert!(
            FieldCondition::all([
                FieldCondition::equals("mode", "acp"),
                FieldCondition::not_equals("missing", 1),
            ])
            .matches(&values)
        );
        assert!(!FieldCondition::any([FieldCondition::equals("mode", "cli")]).matches(&values));
    }

    #[test]
    fn session_options_come_from_linked_fields() {
        let schema = codex_like();
        let values: SettingsMap = [("effort".to_owned(), json!("high"))].into_iter().collect();
        assert_eq!(
            schema.session_options(&values),
            [
                ("model".to_owned(), json!("gpt-6.2-sol")),
                ("reasoning_effort".to_owned(), json!("high")),
            ]
            .into_iter()
            .collect::<SettingsMap>()
        );
    }

    #[test]
    fn a_secret_picker_holds_a_reference_and_has_no_default() {
        let schema = SettingsSchema::new().with_section(
            SettingsSection::new("auth", "Authentication").with_item(
                Field::new(
                    "api_key",
                    "API key",
                    FieldKind::SecretPicker {
                        placeholder: Some("Choose your key".to_owned()),
                    },
                )
                .with_required(true),
            ),
        );
        schema.validate().unwrap();
        assert_eq!(
            schema
                .check_values(&SettingsMap::new())
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["api_key is required"]
        );
        let picked: SettingsMap = [("api_key".to_owned(), json!("6f0c-secret-ref"))]
            .into_iter()
            .collect();
        assert!(schema.check_values(&picked).is_empty());
        let blank: SettingsMap = [("api_key".to_owned(), json!(""))].into_iter().collect();
        assert_eq!(schema.check_values(&blank).len(), 1);
        assert!(FieldKind::secret_picker().check(&json!(42)).is_err());

        let json = serde_json::to_value(&schema).unwrap();
        assert_eq!(
            json["sections"][0]["items"][0]["kind"],
            json!({ "type": "secret_picker", "placeholder": "Choose your key" })
        );
        assert_eq!(
            serde_json::from_value::<SettingsSchema>(json).unwrap(),
            schema
        );
        let bare: FieldKind = serde_json::from_value(json!({ "type": "secret_picker" })).unwrap();
        assert_eq!(bare, FieldKind::secret_picker());

        let with_default = SettingsSchema::new().with_section(
            SettingsSection::new("auth", "Authentication").with_item(
                Field::new("api_key", "API key", FieldKind::secret_picker()).with_default("x"),
            ),
        );
        assert!(matches!(
            with_default.validate(),
            Err(SchemaError::InvalidDefault { .. })
        ));
    }

    #[test]
    fn choices_from_before_groups_have_none() {
        let choice: SelectChoice =
            serde_json::from_value(json!({ "value": "opus", "label": "Opus" })).unwrap();
        assert_eq!(choice, SelectChoice::new("opus", "Opus"));
        let grouped = SelectChoice::new("gpt-5.3-codex", "Codex").with_group("Older models");
        let json = serde_json::to_value(&grouped).unwrap();
        assert_eq!(json["group"], "Older models");
        assert_eq!(
            serde_json::from_value::<SelectChoice>(json).unwrap(),
            grouped
        );
    }

    #[test]
    fn serializes_items_and_kinds_with_tags() {
        let schema = codex_like();
        let json = serde_json::to_value(&schema).unwrap();
        let model = &json["sections"][0]["items"][0];
        assert_eq!(model["item"], "field");
        assert_eq!(model["kind"]["type"], "choice");
        assert_eq!(model["kind"]["allow_custom"], true);
        let path = &json["sections"][1]["items"][1];
        assert_eq!(
            path["visible_when"],
            json!({ "op": "equals", "field": "use_system_node", "value": true })
        );
        assert_eq!(json["sections"][1]["items"][4]["item"], "action");
        let back: SettingsSchema = serde_json::from_value(json).unwrap();
        assert_eq!(back, schema);
    }
}
