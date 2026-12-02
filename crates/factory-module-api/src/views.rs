//! Declarative views (`ViewDocument`): what a module shows inside Bruk's window, written as data
//! Bruk draws with its own controls. Since API 0.3.
//!
//! A module never draws anything itself and never depends on Bruk's UI. It lists its views in its
//! manifest ([`ModuleManifest::with_view`](crate::ModuleManifest::with_view)), and the
//! [`ViewProvider`] that [`Module::view_provider`](crate::Module::view_provider) returns
//! describes each one, when Bruk asks, as a [`ViewDocument`]: a list of [`ViewNode`]s such as
//! texts, key-value lists, metrics, tables, progress bars, badges, callouts, Markdown, code, and
//! the controls people can use (toggles, buttons and pop-up menus). Bruk draws the document with
//! its native controls, in the window's light or dark appearance and its fonts, labels every part
//! for VoiceOver, and puts the module's badge on it.
//!
//! ```
//! use factory_module_api::views::{
//!     Badge, Button, ButtonStyle, KeyValue, KeyValueList, Text, TextStyle, Tone, ViewDocument,
//! };
//!
//! let document = ViewDocument::new()
//!     .with_node(Text::new("Deploys").with_style(TextStyle::Heading))
//!     .with_node(Badge::new("Healthy").with_tone(Tone::Success))
//!     .with_node(
//!         KeyValueList::new()
//!             .with_item(KeyValue::new("Production", "v1.4.2"))
//!             .with_item(KeyValue::new("Staging", "v1.5.0-rc.1")),
//!     )
//!     .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary));
//! document.validate().unwrap();
//! ```
//!
//! # Where views show
//!
//! A view shows in the places a module puts it, all since API 0.3:
//!
//! - a status bar item's popover
//!   ([`StatusBarItemContribution::with_view`](crate::commands::StatusBarItemContribution::with_view));
//! - a section of the sidebar, under *Projects*, for the selected project (`sidebar.section`,
//!   [`SidebarSectionContribution`]);
//! - a tab of the run view, beside *Output* and *Diff* (`run.tab`, [`RunTabContribution`]);
//! - a panel of the step inspector, on the Workflow Run and Workflow Editor pages, for the kinds
//!   of step it names (`inspector.panel`, [`InspectorPanelContribution`]).
//!
//! Wherever it shows, Bruk wraps it in a card that names the module with its badge, and a view
//! that fails (an error, a panic, a document that isn't valid) shows as an error in that card, with
//! a way to try again, never taking anything else in the window with it. What the window shows
//! comes with every request ([`ViewRequest::context`]): the page, the selected project, and in
//! the run view and the Workflow Editor the selected step
//! ([`CommandContext::step`](crate::commands::CommandContext::step)).
//!
//! # Drawing and actions
//!
//! Bruk calls [`ViewProvider::render_view`] from a worker thread, never the UI thread, each time
//! the view is shown, and again when the module asks it to through
//! [`UiRefreshService::refresh_view`](crate::services::UiRefreshService::refresh_view) (state
//! that changed in the background, say). It checks the document ([`ViewDocument::validate`]) and
//! removes every live secret from it before drawing it.
//!
//! A control carries an `action_id`. When people use one, Bruk calls
//! [`ViewProvider::on_view_action`] with a [`ViewAction`] saying which control and what they
//! chose; the module changes its state and returns the view drawn again
//! ([`ViewActionOutcome::render`]), or lets Bruk ask for it ([`ViewActionOutcome::refresh`]).
//! The state a control shows (a toggle on or off, the option a pop-up menu shows) is the module's:
//! Bruk shows what the document says.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    ManifestError, ModuleContext, ModuleError, ModuleId, ViewId, commands::CommandContext,
    manifest::ContributionManifest, settings::SelectChoice,
};

mod slots;

pub use slots::{InspectorPanelContribution, RunTabContribution, SidebarSectionContribution};

/// The most nodes a document may have, counting those inside stacks.
pub const MAX_VIEW_NODES: usize = 400;

/// How deep stacks may nest in a document: a document's own nodes are at depth 1.
pub const MAX_VIEW_DEPTH: usize = 8;

/// The most columns a table may have.
pub const MAX_TABLE_COLUMNS: usize = 8;

/// The most rows a table may have.
pub const MAX_TABLE_ROWS: usize = 200;

/// The most options a pop-up menu may have.
pub const MAX_SELECT_OPTIONS: usize = 100;

/// The longest a text in a document may be, in bytes: a Markdown block's, a code block's, a cell's.
pub const MAX_VIEW_TEXT_LEN: usize = 64 * 1024;

/// The longest a view's title may be, in characters.
pub const MAX_VIEW_TITLE_LEN: usize = 60;

/// How Bruk names the view `view` of module `module`: `<module id>/<view id>`
/// (`acme.deploy/status`).
pub fn view_ref(module: &ModuleId, view: &ViewId) -> String {
    format!("{module}/{view}")
}

// ---------------------------------------------------------------------------------------------
// The document
// ---------------------------------------------------------------------------------------------

/// What a view shows: its nodes, top to bottom. Build one with [`ViewDocument::new`] and
/// [`ViewDocument::with_node`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ViewDocument {
    pub nodes: Vec<ViewNode>,
}

impl ViewDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Checks what Bruk checks before drawing the document: no more than [`MAX_VIEW_NODES`]
    /// nodes, stacks nested no deeper than [`MAX_VIEW_DEPTH`], texts no longer than
    /// [`MAX_VIEW_TEXT_LEN`]; every control with a label and an `action_id` of its own (an id's
    /// characters: lowercase letters, digits, `.`, `-` and `_`); every table row with a cell per
    /// column; progress no further than its total; and every pop-up menu with options, each value
    /// once, showing one of them.
    pub fn validate(&self) -> Result<(), ViewError> {
        let mut check = Checker::default();
        for (i, node) in self.nodes.iter().enumerate() {
            check.node(node, &format!("nodes[{i}]"), 1)?;
        }
        Ok(())
    }

    /// The control `action_id` names, wherever it is in the document.
    pub fn control(&self, action_id: &str) -> Option<Control<'_>> {
        fn find<'a>(nodes: &'a [ViewNode], action_id: &str) -> Option<Control<'a>> {
            nodes.iter().find_map(|node| match node {
                ViewNode::Stack(stack) => find(&stack.children, action_id),
                ViewNode::Toggle(toggle) if toggle.action_id == action_id => {
                    Some(Control::Toggle(toggle))
                }
                ViewNode::Button(button) if button.action_id == action_id => {
                    Some(Control::Button(button))
                }
                ViewNode::Select(select) if select.action_id == action_id => {
                    Some(Control::Select(select))
                }
                _ => None,
            })
        }
        find(&self.nodes, action_id)
    }

    /// Checks that `action` is one people could take on this document: its `action_id` names a
    /// control that isn't disabled, of the kind its value is for, and a pop-up menu's value is one
    /// of its options. Bruk checks this before calling the module.
    pub fn check_action(&self, action: &ViewAction) -> Result<(), ViewError> {
        let fail = |message: String| ViewError {
            at: format!("action `{}`", action.action_id),
            message,
        };
        let Some(control) = self.control(&action.action_id) else {
            return Err(fail("names no control the view shows".to_owned()));
        };
        if control.disabled() {
            return Err(fail("names a control that is disabled".to_owned()));
        }
        match (control, &action.value) {
            (Control::Button(_), ViewActionValue::Press)
            | (Control::Toggle(_), ViewActionValue::Toggle { .. }) => Ok(()),
            (Control::Select(select), ViewActionValue::Select { value }) => {
                if select.options.iter().any(|option| &option.value == value) {
                    Ok(())
                } else {
                    Err(fail(format!(
                        "chooses `{value}`, which isn't one of its options"
                    )))
                }
            }
            (control, _) => Err(fail(format!(
                "doesn't fit the control, which is a {}",
                control.kind()
            ))),
        }
    }
}

setters!(ViewDocument {
    with_node(nodes): push ViewNode;
    with_nodes(nodes): extend ViewNode;
});

/// One part of a [`ViewDocument`]. Build each from its own type (`Text::new("…")`), which
/// turns into a node wherever one is wanted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ViewNode {
    /// Nodes one after another, down or across.
    Stack(Stack),
    /// Labels and their values, one pair to a row.
    KeyValueList(KeyValueList),
    /// Figures side by side, each with a label.
    Metrics(Metrics),
    /// Rows of cells under column titles.
    Table(Table),
    ProgressBar(ProgressBar),
    /// A short label in a colored pill.
    Badge(Badge),
    /// A box that calls attention to something: information, a success, a warning, an error.
    Callout(Callout),
    Text(Text),
    /// Markdown, drawn as Bruk draws an agent's replies; links open in the browser and raw HTML
    /// shows as text.
    Markdown(Markdown),
    /// Text in the monospace font, kept as written.
    CodeBlock(CodeBlock),
    /// A switch (control).
    Toggle(Toggle),
    /// A button (control).
    Button(Button),
    /// A pop-up menu of options (control).
    Select(Select),
    /// A thin line between what comes before and after it.
    Divider,
}

impl ViewNode {
    /// What the node is, as a [`ViewError`] names it (`"button"`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Stack(_) => "stack",
            Self::KeyValueList(_) => "key-value list",
            Self::Metrics(_) => "metrics",
            Self::Table(_) => "table",
            Self::ProgressBar(_) => "progress bar",
            Self::Badge(_) => "badge",
            Self::Callout(_) => "callout",
            Self::Text(_) => "text",
            Self::Markdown(_) => "Markdown",
            Self::CodeBlock(_) => "code block",
            Self::Toggle(_) => "toggle",
            Self::Button(_) => "button",
            Self::Select(_) => "pop-up menu",
            Self::Divider => "divider",
        }
    }
}

macro_rules! into_node {
    ($($ty:ident),*) => {
        $(
            impl From<$ty> for ViewNode {
                fn from(node: $ty) -> Self {
                    Self::$ty(node)
                }
            }
        )*
    };
}

into_node!(
    Stack,
    KeyValueList,
    Metrics,
    Table,
    ProgressBar,
    Badge,
    Callout,
    Text,
    Markdown,
    CodeBlock,
    Toggle,
    Button,
    Select
);

/// What color a badge, callout, metric, value or row is drawn in, for what it says. Bruk picks
/// the colors, in the window's light or dark appearance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Tone {
    /// Nothing in particular.
    #[default]
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

/// The way a stack lays out its children.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Axis {
    /// Top to bottom.
    #[default]
    Vertical,
    /// Side by side, leading to trailing; they wrap onto more lines when the view is narrow.
    Horizontal,
}

/// Nodes one after another (`Stack`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Stack {
    #[serde(default)]
    pub axis: Axis,
    #[serde(default)]
    pub children: Vec<ViewNode>,
}

impl Stack {
    /// Children top to bottom.
    pub fn vertical() -> Self {
        Self::default()
    }

    /// Children side by side.
    pub fn horizontal() -> Self {
        Self {
            axis: Axis::Horizontal,
            children: Vec::new(),
        }
    }
}

setters!(Stack {
    with_child(children): push ViewNode;
    with_children(children): extend ViewNode;
});

/// One row of a [`KeyValueList`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    /// Draw the value in the monospace font (a version, a commit, a path).
    #[serde(default, skip_serializing_if = "is_false")]
    pub monospace: bool,
    #[serde(default, skip_serializing_if = "is_neutral")]
    pub tone: Tone,
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            monospace: false,
            tone: Tone::Neutral,
        }
    }
}

setters!(KeyValue {
    with_monospace(monospace): exact bool;
    with_tone(tone): exact Tone;
});

/// Labels and their values (`KeyValueList`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct KeyValueList {
    #[serde(default)]
    pub items: Vec<KeyValue>,
}

impl KeyValueList {
    pub fn new() -> Self {
        Self::default()
    }
}

setters!(KeyValueList {
    with_item(items): push KeyValue;
    with_items(items): extend KeyValue;
});

/// One figure of [`Metrics`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Metric {
    /// What it measures (`"Coverage"`).
    pub label: String,
    /// The figure, as the module writes it (`"87.4%"`).
    pub value: String,
    /// A line under it (`"+1.2% since main"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "is_neutral")]
    pub tone: Tone,
}

impl Metric {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            detail: None,
            tone: Tone::Neutral,
        }
    }
}

setters!(Metric {
    with_detail(detail): some String;
    with_tone(tone): exact Tone;
});

/// Figures side by side (`Metrics`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Metrics {
    #[serde(default)]
    pub items: Vec<Metric>,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }
}

setters!(Metrics {
    with_item(items): push Metric;
    with_items(items): extend Metric;
});

/// Where the cells of a column sit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ColumnAlign {
    #[default]
    Leading,
    /// For numbers.
    Trailing,
}

/// A column of a [`Table`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TableColumn {
    pub title: String,
    #[serde(default, skip_serializing_if = "is_leading")]
    pub align: ColumnAlign,
    /// Draw the column's cells in the monospace font.
    #[serde(default, skip_serializing_if = "is_false")]
    pub monospace: bool,
}

impl TableColumn {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            align: ColumnAlign::Leading,
            monospace: false,
        }
    }
}

setters!(TableColumn {
    with_align(align): exact ColumnAlign;
    with_monospace(monospace): exact bool;
});

/// A row of a [`Table`]: one cell per column.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TableRow {
    pub cells: Vec<String>,
    /// Draws the row's text in this tone (a failing file, say).
    #[serde(default, skip_serializing_if = "is_neutral")]
    pub tone: Tone,
}

impl TableRow {
    pub fn new<I, S>(cells: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            cells: cells.into_iter().map(Into::into).collect(),
            tone: Tone::Neutral,
        }
    }
}

setters!(TableRow {
    with_tone(tone): exact Tone;
});

/// Rows of cells under column titles (`Table`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Table {
    pub columns: Vec<TableColumn>,
    #[serde(default)]
    pub rows: Vec<TableRow>,
    /// What the table says while it has no rows (`"No files changed"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_text: Option<String>,
}

impl Table {
    pub fn new(columns: impl IntoIterator<Item = TableColumn>) -> Self {
        Self {
            columns: columns.into_iter().collect(),
            rows: Vec::new(),
            empty_text: None,
        }
    }
}

setters!(Table {
    with_row(rows): push TableRow;
    with_rows(rows): extend TableRow;
    with_empty_text(empty_text): some String;
});

/// How far something is (`ProgressBar`): `completed` of `total`, or under way with no known
/// end while `total` is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProgressBar {
    /// What is in progress (`"Uploading coverage"`), shown with it and said by VoiceOver.
    pub label: String,
    #[serde(default)]
    pub completed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// How far it is in words, beside the label (`"3 of 5 files"`); Bruk shows the percentage
    /// without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "is_neutral")]
    pub tone: Tone,
}

impl ProgressBar {
    /// `completed` of `total`.
    pub fn new(label: impl Into<String>, completed: u64, total: u64) -> Self {
        Self {
            label: label.into(),
            completed,
            total: Some(total),
            detail: None,
            tone: Tone::Neutral,
        }
    }

    /// Under way, with no known end.
    pub fn indeterminate(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            completed: 0,
            total: None,
            detail: None,
            tone: Tone::Neutral,
        }
    }

    /// How far it is, from 0 to 1; `None` while it has no known end.
    pub fn fraction(&self) -> Option<f64> {
        match self.total {
            Some(0) => Some(1.0),
            Some(total) => Some((self.completed as f64 / total as f64).clamp(0.0, 1.0)),
            None => None,
        }
    }
}

setters!(ProgressBar {
    with_detail(detail): some String;
    with_tone(tone): exact Tone;
});

/// A short label in a colored pill (`Badge`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Badge {
    /// One short line (`"Healthy"`).
    pub text: String,
    #[serde(default, skip_serializing_if = "is_neutral")]
    pub tone: Tone,
}

impl Badge {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Neutral,
        }
    }
}

setters!(Badge {
    with_tone(tone): exact Tone;
});

/// A box that calls attention to something (`Callout`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Callout {
    #[serde(default)]
    pub tone: Tone,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

impl Callout {
    pub fn new(tone: Tone, title: impl Into<String>) -> Self {
        Self {
            tone,
            title: title.into(),
            body: String::new(),
        }
    }
}

setters!(Callout {
    with_body(body): into String;
});

/// How a [`Text`] is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextStyle {
    #[default]
    Body,
    /// Larger and bold, to head what follows (VoiceOver announces it as a heading).
    Heading,
    /// Muted, for what matters less.
    Secondary,
    /// Small and muted, for notes and timestamps.
    Caption,
}

/// Plain text (`Text`); lines break where it has newlines and where the view is too narrow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Text {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_body")]
    pub style: TextStyle,
}

impl Text {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: TextStyle::Body,
        }
    }
}

setters!(Text {
    with_style(style): exact TextStyle;
});

/// Markdown (`Markdown`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Markdown {
    pub markdown: String,
}

impl Markdown {
    pub fn new(markdown: impl Into<String>) -> Self {
        Self {
            markdown: markdown.into(),
        }
    }
}

/// Text in the monospace font, kept as written (`CodeBlock`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CodeBlock {
    pub code: String,
    /// The language it is in (`"rust"`, `"diff"`), for VoiceOver and highlighting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl CodeBlock {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            language: None,
        }
    }
}

setters!(CodeBlock {
    with_language(language): some String;
});

/// A switch (`Toggle`): pressing it sends [`ViewActionValue::Toggle`] with the state it would
/// switch to. It shows `on` until the module draws the view again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Toggle {
    pub action_id: String,
    /// What it switches (`"Watch this branch"`).
    pub label: String,
    pub on: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl Toggle {
    pub fn new(action_id: impl Into<String>, label: impl Into<String>, on: bool) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            on,
            disabled: false,
        }
    }
}

setters!(Toggle {
    with_disabled(disabled): exact bool;
});

/// How a [`Button`] is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ButtonStyle {
    #[default]
    Normal,
    /// Filled in the accent color, for the one thing the view is for.
    Primary,
    /// Drawn in red, for what can't be undone.
    Destructive,
}

/// A button (`Button`): pressing it sends [`ViewActionValue::Press`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Button {
    pub action_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "is_normal")]
    pub style: ButtonStyle,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl Button {
    pub fn new(action_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            style: ButtonStyle::Normal,
            disabled: false,
        }
    }
}

setters!(Button {
    with_style(style): exact ButtonStyle;
    with_disabled(disabled): exact bool;
});

/// A pop-up menu of options (`Select`): choosing one sends [`ViewActionValue::Select`] with its
/// value. It shows `selected` until the module draws the view again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Select {
    pub action_id: String,
    /// What it chooses (`"Environment"`).
    pub label: String,
    pub options: Vec<SelectChoice>,
    /// The value of the option it shows; it says "Choose…" without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl Select {
    pub fn new(
        action_id: impl Into<String>,
        label: impl Into<String>,
        options: impl IntoIterator<Item = SelectChoice>,
    ) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            options: options.into_iter().collect(),
            selected: None,
            disabled: false,
        }
    }

    /// The option it shows.
    pub fn selected_option(&self) -> Option<&SelectChoice> {
        let selected = self.selected.as_deref()?;
        self.options.iter().find(|option| option.value == selected)
    }
}

setters!(Select {
    with_selected(selected): some String;
    with_disabled(disabled): exact bool;
});

/// A control in a document, as [`ViewDocument::control`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Control<'a> {
    Toggle(&'a Toggle),
    Button(&'a Button),
    Select(&'a Select),
}

impl Control<'_> {
    pub fn action_id(&self) -> &str {
        match self {
            Self::Toggle(toggle) => &toggle.action_id,
            Self::Button(button) => &button.action_id,
            Self::Select(select) => &select.action_id,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Toggle(toggle) => &toggle.label,
            Self::Button(button) => &button.label,
            Self::Select(select) => &select.label,
        }
    }

    pub fn disabled(&self) -> bool {
        match self {
            Self::Toggle(toggle) => toggle.disabled,
            Self::Button(button) => button.disabled,
            Self::Select(select) => select.disabled,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Toggle(_) => "toggle",
            Self::Button(_) => "button",
            Self::Select(_) => "pop-up menu",
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_neutral(tone: &Tone) -> bool {
    *tone == Tone::Neutral
}

fn is_leading(align: &ColumnAlign) -> bool {
    *align == ColumnAlign::Leading
}

fn is_body(style: &TextStyle) -> bool {
    *style == TextStyle::Body
}

fn is_normal(style: &ButtonStyle) -> bool {
    *style == ButtonStyle::Normal
}

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------

/// Why a document isn't one Bruk draws, or an action isn't one people could take on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{at} {message}")]
pub struct ViewError {
    /// Where in the document (`nodes[2].children[0] (a button)`), or which action.
    pub at: String,
    pub message: String,
}

/// Whether `id` can be a control's `action_id`: what a [`ViewId`] may be.
pub fn is_action_id(id: &str) -> bool {
    ViewId::new(id).is_ok()
}

#[derive(Default)]
struct Checker {
    nodes: usize,
    action_ids: BTreeSet<String>,
}

impl Checker {
    fn node(&mut self, node: &ViewNode, path: &str, depth: usize) -> Result<(), ViewError> {
        let at = format!("{path} (a {})", node.kind());
        let fail = |message: String| ViewError {
            at: at.clone(),
            message,
        };
        self.nodes += 1;
        if self.nodes > MAX_VIEW_NODES {
            return Err(fail(format!(
                "is past the {MAX_VIEW_NODES} nodes a view may have"
            )));
        }
        if depth > MAX_VIEW_DEPTH {
            return Err(fail(format!(
                "is nested deeper than the {MAX_VIEW_DEPTH} levels a view may have"
            )));
        }
        let text = |what: &str, value: &str| check_text(&at, what, value);
        let line = |what: &str, value: &str| check_line(&at, what, value);
        match node {
            ViewNode::Stack(stack) => {
                for (i, child) in stack.children.iter().enumerate() {
                    self.node(child, &format!("{path}.children[{i}]"), depth + 1)?;
                }
            }
            ViewNode::KeyValueList(list) => {
                for item in &list.items {
                    line("key", &item.key)?;
                    text("value", &item.value)?;
                }
            }
            ViewNode::Metrics(metrics) => {
                for metric in &metrics.items {
                    line("metric label", &metric.label)?;
                    line("metric value", &metric.value)?;
                    if let Some(detail) = &metric.detail {
                        text("metric detail", detail)?;
                    }
                }
            }
            ViewNode::Table(table) => {
                if table.columns.is_empty() {
                    return Err(fail("has no columns".to_owned()));
                }
                if table.columns.len() > MAX_TABLE_COLUMNS {
                    return Err(fail(format!(
                        "has more than the {MAX_TABLE_COLUMNS} columns a table may have"
                    )));
                }
                if table.rows.len() > MAX_TABLE_ROWS {
                    return Err(fail(format!(
                        "has more than the {MAX_TABLE_ROWS} rows a table may have"
                    )));
                }
                for column in &table.columns {
                    line("column title", &column.title)?;
                }
                for (i, row) in table.rows.iter().enumerate() {
                    if row.cells.len() != table.columns.len() {
                        return Err(fail(format!(
                            "has {} cells in row {i}, for {} columns",
                            row.cells.len(),
                            table.columns.len()
                        )));
                    }
                    for cell in &row.cells {
                        text("cell", cell)?;
                    }
                }
                if let Some(empty) = &table.empty_text {
                    text("empty text", empty)?;
                }
            }
            ViewNode::ProgressBar(progress) => {
                line("label", &progress.label)?;
                if let Some(total) = progress.total
                    && progress.completed > total
                {
                    return Err(fail(format!(
                        "has completed {} of a total of {total}",
                        progress.completed
                    )));
                }
                if let Some(detail) = &progress.detail {
                    line("detail", detail)?;
                }
            }
            ViewNode::Badge(badge) => line("text", &badge.text)?,
            ViewNode::Callout(callout) => {
                line("title", &callout.title)?;
                if !callout.body.is_empty() {
                    text("body", &callout.body)?;
                }
            }
            ViewNode::Text(t) => text("text", &t.text)?,
            ViewNode::Markdown(markdown) => text("Markdown", &markdown.markdown)?,
            ViewNode::CodeBlock(code) => {
                text("code", &code.code)?;
                if let Some(language) = &code.language {
                    line("language", language)?;
                }
            }
            ViewNode::Toggle(toggle) => {
                self.action(&at, &toggle.action_id)?;
                line("label", &toggle.label)?;
            }
            ViewNode::Button(button) => {
                self.action(&at, &button.action_id)?;
                line("label", &button.label)?;
            }
            ViewNode::Select(select) => {
                self.action(&at, &select.action_id)?;
                line("label", &select.label)?;
                if select.options.is_empty() {
                    return Err(fail("has no options".to_owned()));
                }
                if select.options.len() > MAX_SELECT_OPTIONS {
                    return Err(fail(format!(
                        "has more than the {MAX_SELECT_OPTIONS} options a pop-up menu may have"
                    )));
                }
                let mut values = BTreeSet::new();
                for option in &select.options {
                    line("option label", &option.label)?;
                    if !values.insert(option.value.as_str()) {
                        return Err(fail(format!(
                            "has the option `{}` more than once",
                            option.value
                        )));
                    }
                }
                if let Some(selected) = &select.selected
                    && !values.contains(selected.as_str())
                {
                    return Err(fail(format!(
                        "shows `{selected}`, which isn't one of its options"
                    )));
                }
            }
            ViewNode::Divider => {}
        }
        Ok(())
    }

    fn action(&mut self, at: &str, action_id: &str) -> Result<(), ViewError> {
        let fail = |message: String| ViewError {
            at: at.to_owned(),
            message,
        };
        if !is_action_id(action_id) {
            return Err(fail(format!(
                "has the action id `{action_id}`, which isn't an id (lowercase letters, digits, '.', '-' and '_')"
            )));
        }
        if !self.action_ids.insert(action_id.to_owned()) {
            return Err(fail(format!(
                "uses the action id `{action_id}`, as another control of the view does"
            )));
        }
        Ok(())
    }
}

fn check_text(at: &str, what: &str, value: &str) -> Result<(), ViewError> {
    if value.len() > MAX_VIEW_TEXT_LEN {
        return Err(ViewError {
            at: at.to_owned(),
            message: format!("has a {what} longer than {MAX_VIEW_TEXT_LEN} bytes"),
        });
    }
    Ok(())
}

/// A text that has to be there, on one line: a label, a title.
fn check_line(at: &str, what: &str, value: &str) -> Result<(), ViewError> {
    let fail = |message: String| ViewError {
        at: at.to_owned(),
        message,
    };
    if value.trim().is_empty() {
        return Err(fail(format!("has no {what}")));
    }
    if value.contains(['\n', '\r']) {
        return Err(fail(format!("has a {what} of more than one line")));
    }
    check_text(at, what, value)
}

// ---------------------------------------------------------------------------------------------
// Contributing views
// ---------------------------------------------------------------------------------------------

/// A view the module contributes, as its manifest lists it
/// ([`ModuleManifest::with_view`](crate::ModuleManifest::with_view)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ViewContribution {
    pub id: ViewId,
    /// What the view is called where it shows (a popover's title, a tab's), at most
    /// [`MAX_VIEW_TITLE_LEN`] characters.
    pub title: String,
    /// A line about it, for Preferences › Modules.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl ViewContribution {
    pub fn new(id: ViewId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
        }
    }
}

setters!(ViewContribution {
    with_description(description): into String;
});

/// Bruk asks for a view (`render_view`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ViewRequest {
    /// The view: one the module lists.
    pub view: ViewId,
    /// What the window shows.
    #[serde(default)]
    pub context: CommandContext,
}

impl ViewRequest {
    pub fn new(view: ViewId, context: CommandContext) -> Self {
        Self { view, context }
    }
}

/// What people did with one of a view's controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ViewActionValue {
    /// Pressed a [`Button`].
    Press,
    /// Pressed a [`Toggle`], to switch it to `on`.
    Toggle { on: bool },
    /// Chose the option `value` of a [`Select`].
    Select { value: String },
}

/// People used one of a view's controls (`on_view_action`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ViewAction {
    /// The view the control is in.
    pub view_id: ViewId,
    /// The control's `action_id`.
    pub action_id: String,
    pub value: ViewActionValue,
    /// What the window showed when they used it.
    #[serde(default)]
    pub context: CommandContext,
}

impl ViewAction {
    pub fn new(
        view_id: ViewId,
        action_id: impl Into<String>,
        value: ViewActionValue,
        context: CommandContext,
    ) -> Self {
        Self {
            view_id,
            action_id: action_id.into(),
            value,
            context,
        }
    }
}

/// What handling a view action came to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ViewActionOutcome {
    /// The view drawn again; `None` has Bruk ask for it ([`ViewProvider::render_view`]).
    pub document: Option<ViewDocument>,
    /// A line Bruk shows in its status line (`"Deploy started."`).
    pub message: Option<String>,
}

impl ViewActionOutcome {
    /// Shows `document` in place of the view.
    pub fn render(document: ViewDocument) -> Self {
        Self {
            document: Some(document),
            message: None,
        }
    }

    /// Has Bruk ask for the view again.
    pub fn refresh() -> Self {
        Self::default()
    }
}

setters!(ViewActionOutcome {
    with_message(message): some String;
});

/// Draws the module's views and handles their controls.
/// [`Module::view_provider`](crate::Module::view_provider) returns it, exactly when the module
/// lists views.
///
/// Bruk calls it from worker threads, never the UI thread, and only while the module is on. Keep
/// [`ViewProvider::render_view`] quick: it runs each time the view is shown. Do slow work (a
/// network call) on a thread of the module's own, and ask Bruk to draw the view again when it is
/// done ([`UiRefreshService`](crate::services::UiRefreshService)).
pub trait ViewProvider: Send + Sync {
    /// The view `request.view`, one the module's manifest lists, as it is now.
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError>;

    /// Handles people using the control `action.action_id` of the view `action.view_id`. Bruk
    /// has checked that the view showed that control, enabled, and that the value fits it
    /// ([`ViewDocument::check_action`]).
    fn on_view_action(
        &self,
        _ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        Err(ModuleError::unsupported(format!(
            "the view action `{}`",
            action.action_id
        )))
    }
}

/// Checks a manifest's views, and the status bar items, sidebar sections, run tabs and inspector
/// panels that show them: ids each used once, titles present and short, every status bar item
/// opening a view the module lists, without also running a command, and every other place showing
/// a view the module lists.
pub(crate) fn validate(
    module: &ModuleId,
    contributions: &ContributionManifest,
) -> Result<(), ManifestError> {
    let mut views = BTreeSet::new();
    for view in &contributions.views {
        let invalid = |message: String| ManifestError::InvalidView {
            module: module.clone(),
            view: view.id.clone(),
            message,
        };
        if !views.insert(&view.id) {
            return Err(invalid("is listed more than once".to_owned()));
        }
        if view.title.trim().is_empty() {
            return Err(invalid("has no title".to_owned()));
        }
        if view.title.contains(['\n', '\r']) {
            return Err(invalid("has a title of more than one line".to_owned()));
        }
        if view.title.chars().count() > MAX_VIEW_TITLE_LEN {
            return Err(invalid(format!(
                "has a title longer than {MAX_VIEW_TITLE_LEN} characters"
            )));
        }
    }
    for item in &contributions.statusbar_items {
        let Some(view) = &item.view else {
            continue;
        };
        let name = format!("status bar item `{}`", item.id);
        if item.command.is_some() {
            return Err(ManifestError::InvalidChrome {
                module: module.clone(),
                item: name,
                message: "both runs a command and opens a view; it can do one".to_owned(),
            });
        }
        if !views.contains(view) {
            return Err(ManifestError::UnknownView {
                module: module.clone(),
                item: name,
                view: view.clone(),
            });
        }
    }
    slots::validate(module, contributions, &views)
}

#[cfg(test)]
mod tests;
