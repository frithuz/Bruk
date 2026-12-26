//! Commands, and the window chrome that runs them: Bruk's command palette (`command`), its
//! native menus (`menu.item`), the window's toolbar (`toolbar.item`) and its status bar
//! (`statusbar.item`). Since API 0.3.
//!
//! All four are data in the module's manifest, which Bruk draws with its own controls: a module
//! never draws anything itself. A module lists its commands with
//! [`ModuleManifest::with_command`](crate::ModuleManifest::with_command) and runs them in the
//! [`CommandHandler`] that [`Module::command_handler`](crate::Module::command_handler) returns.
//! Menu items, toolbar items and status bar items each run one of the module's own commands:
//!
//! ```
//! use factory_module_api::{
//!     CommandId, ModuleId, ModuleManifest, StatusBarItemId, ToolbarItemId,
//!     commands::{
//!         CommandContribution, KeyShortcut, MenuItemContribution, ModuleMenu,
//!         StatusBarItemContribution, ToolbarItemContribution, View, When,
//!     },
//! };
//!
//! let sync = CommandId::from_static("sync");
//! let manifest = ModuleManifest::new(ModuleId::from_static("acme.deploy"), "Deploy Watch", "1.0.0")
//!     .with_command(
//!         CommandContribution::new(sync.clone(), "Sync Deploy Status")
//!             .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap())
//!             .with_when(When::has_selected_project()),
//!     )
//!     .with_menu_item(MenuItemContribution::new(ModuleMenu::Project, sync.clone()))
//!     .with_toolbar_item(
//!         ToolbarItemContribution::button(ToolbarItemId::from_static("sync"), "Sync", sync.clone())
//!             .with_when(When::view(View::WorkQueue)),
//!     )
//!     .with_statusbar_item(
//!         StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
//!             .with_command(sync),
//!     );
//! manifest.validate().unwrap();
//! ```
//!
//! # Where they show
//!
//! - **Commands** are listed in the command palette (⌘K) under their module's name, beside Bruk's
//!   own, while their [`When`] holds. A command may ask for a keyboard shortcut
//!   ([`KeyShortcut`]): a shortcut one of Bruk's own commands uses, or that a module loaded
//!   earlier took, is ignored (Bruk logs it), so a module can never take a key from Bruk.
//! - **Menu items** go in the *From modules* group at the bottom of the `View`, `Project`,
//!   `Workflow` or `Run` menu ([`ModuleMenu`]), and nowhere else. An item whose `when`, or
//!   whose command's, doesn't hold is shown dimmed, as Bruk's own are.
//! - **Toolbar items** are buttons, or buttons that open a menu of commands, at the trailing end
//!   of the window's header toolbar, while their `when` holds.
//! - **Status bar items** are a short text, with an icon if they like, in the window's footer bar,
//!   while their `when` holds; pressing one runs its command, or opens one of the module's
//!   [views](crate::views) in a popover above it.
//!
//! Every one of them carries Bruk's module badge or names its module, so people can always tell
//! what a module added from what Bruk does itself.
//!
//! # `when`
//!
//! A [`When`] says where something applies, from what the window shows ([`CommandContext`]).
//! It is written as a small expression: `has_selected_project && view == "workflow_run"`. See
//! [`When::parse`] for what it understands.
//!
//! # Running
//!
//! Bruk calls [`CommandHandler::run_command`] from a worker thread, never the UI thread, while the
//! module is on and counts as busy, with the [`CommandContext`] of the moment it was chosen. While
//! a command runs, choosing it again does nothing. What it returns ([`CommandOutcome`]) can say
//! something in Bruk's status line; an error is shown there too. Bruk removes secrets from both.

use std::{collections::BTreeSet, fmt};

use serde::{Deserialize, Serialize};

use crate::{
    CancelToken, CommandId, ManifestError, ModuleContext, ModuleError, ModuleId, StatusBarItemId,
    ToolbarItemId, ViewId, agent::IconRef, manifest::ContributionManifest, steps::StepKind,
};

/// The longest a command's title, a menu item's or a toolbar item's may be, in characters.
pub const MAX_TITLE_LEN: usize = 60;

/// The longest a status bar item's text may be, in characters.
pub const MAX_STATUS_TEXT_LEN: usize = 40;

/// How Bruk names the command `command` of module `module`: `<module id>/<command id>`
/// (`acme.deploy/sync`).
pub fn command_ref(module: &ModuleId, command: &CommandId) -> String {
    format!("{module}/{command}")
}

/// The module and command a [`command_ref`] names, when it's `<module id>/<command id>` with
/// both valid ids.
pub fn split_command_ref(reference: &str) -> Option<(ModuleId, CommandId)> {
    let (module, command) = reference.trim().split_once('/')?;
    Some((ModuleId::new(module).ok()?, CommandId::new(command).ok()?))
}

// ---------------------------------------------------------------------------------------------
// Keyboard shortcuts
// ---------------------------------------------------------------------------------------------

/// Why a keyboard shortcut isn't one Bruk can bind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("`{shortcut}` isn't a keyboard shortcut Bruk can bind: {reason}")]
pub struct ShortcutError {
    pub shortcut: String,
    pub reason: String,
}

/// A keyboard shortcut a command asks for: modifiers and one key joined by `+`, as Bruk's menus
/// write them (`"mod+shift+u"`, `"ctrl+alt+f5"`).
///
/// Modifiers are `mod` (Command; `cmd` and `command` mean the same), `ctrl` (`control`),
/// `alt` (`option`) and `shift`, each at most once, and one of them has to be `mod` or `ctrl`,
/// so a shortcut never types text. Keys are a letter, a digit, one of `` ` - = [ ] \ ; ' , . / ``,
/// `space`, `enter`, `backspace`, `delete`, the arrows `up`, `down`, `left` and `right`,
/// `home`, `end`, `pageup`, `pagedown`, and `f1` to `f24`.
///
/// It is kept written one way, whatever the order and case it was given in: `ctrl`, `alt`,
/// `shift`, `mod`, then the key, in lowercase ([`KeyShortcut::as_str`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyShortcut(String);

const NAMED_KEYS: [&str; 12] = [
    "space",
    "enter",
    "backspace",
    "delete",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
];

const PUNCTUATION_KEYS: &str = "`-=[]\\;',./";

impl KeyShortcut {
    /// Checks `text` and writes it the one way Bruk keeps it.
    pub fn parse(text: &str) -> Result<Self, ShortcutError> {
        let fail = |reason: &str| ShortcutError {
            shortcut: text.to_owned(),
            reason: reason.to_owned(),
        };
        let lower = text.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Err(fail("it is empty"));
        }
        // `mod++` isn't a key Bruk takes, so the last `+` always ends the modifiers.
        let (mods, key) = match lower.rsplit_once('+') {
            Some((mods, key)) => (Some(mods), key),
            None => (None, lower.as_str()),
        };
        let (mut ctrl, mut alt, mut shift, mut command) = (false, false, false, false);
        for name in mods.into_iter().flat_map(|mods| mods.split('+')) {
            let flag = match name.trim() {
                "mod" | "cmd" | "command" => &mut command,
                "ctrl" | "control" => &mut ctrl,
                "alt" | "option" => &mut alt,
                "shift" => &mut shift,
                "" => return Err(fail("it has an empty part")),
                _ => return Err(fail(&format!("`{name}` isn't a modifier"))),
            };
            if *flag {
                return Err(fail(&format!("it has `{name}` twice")));
            }
            *flag = true;
        }
        let key = key.trim();
        let valid_key = match key.chars().count() {
            0 => return Err(fail("it has no key")),
            1 => key.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || PUNCTUATION_KEYS.contains(c)
            }),
            _ => {
                NAMED_KEYS.contains(&key)
                    || key == "return"
                    || key
                        .strip_prefix('f')
                        .and_then(|n| n.parse::<u8>().ok())
                        .is_some_and(|n| (1..=24).contains(&n))
            }
        };
        if !valid_key {
            return Err(fail(&format!("`{key}` isn't a key Bruk binds")));
        }
        if !(command || ctrl) {
            return Err(fail("it needs `mod` or `ctrl`, so it never types text"));
        }
        let key = if key == "return" { "enter" } else { key };
        let mut written = String::new();
        for (held, name) in [
            (ctrl, "ctrl"),
            (alt, "alt"),
            (shift, "shift"),
            (command, "mod"),
        ] {
            if held {
                written.push_str(name);
                written.push('+');
            }
        }
        written.push_str(key);
        Ok(Self(written))
    }

    /// The shortcut as Bruk keeps it (`"shift+mod+u"`), as Bruk's menus and key bindings take it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The shortcut as macOS shows it (`"⇧⌘U"`).
    pub fn label(&self) -> String {
        let mut label = String::new();
        let (mods, key) = self.0.rsplit_once('+').unwrap_or(("", &self.0));
        for name in mods.split('+') {
            label.push_str(match name {
                "ctrl" => "⌃",
                "alt" => "⌥",
                "shift" => "⇧",
                "mod" => "⌘",
                _ => "",
            });
        }
        let key = match key {
            "space" => "Space".to_owned(),
            "enter" => "↩".to_owned(),
            "backspace" => "⌫".to_owned(),
            "delete" => "⌦".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "home" => "↖".to_owned(),
            "end" => "↘".to_owned(),
            "pageup" => "⇞".to_owned(),
            "pagedown" => "⇟".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        label.push_str(&key);
        label
    }
}

impl fmt::Display for KeyShortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for KeyShortcut {
    type Error = ShortcutError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl std::str::FromStr for KeyShortcut {
    type Err = ShortcutError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl TryFrom<&str> for KeyShortcut {
    type Error = ShortcutError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<KeyShortcut> for String {
    fn from(shortcut: KeyShortcut) -> Self {
        shortcut.0
    }
}

// ---------------------------------------------------------------------------------------------
// What the window shows
// ---------------------------------------------------------------------------------------------

/// The page Bruk's window shows. [`View::as_str`] is how a [`When`] names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum View {
    #[default]
    Dashboard,
    Inbox,
    Machines,
    WorkQueue,
    Workflows,
    WorkflowEditor,
    WorkflowRun,
    ProjectSettings,
    RegisterProject,
    Chat,
    /// A project's runs and workflows.
    Workspace,
    /// A project's Run history: every run of it, a page at a time. Since API 0.4.
    RunHistory,
}

impl View {
    /// Every page, in the order Bruk lists them.
    pub const ALL: [View; 12] = [
        View::Dashboard,
        View::Inbox,
        View::Machines,
        View::WorkQueue,
        View::Workflows,
        View::WorkflowEditor,
        View::WorkflowRun,
        View::ProjectSettings,
        View::RegisterProject,
        View::Chat,
        View::Workspace,
        View::RunHistory,
    ];

    /// The page's name in a [`When`] (`"workflow_run"`).
    pub fn as_str(self) -> &'static str {
        match self {
            View::Dashboard => "dashboard",
            View::Inbox => "inbox",
            View::Machines => "machines",
            View::WorkQueue => "work_queue",
            View::Workflows => "workflows",
            View::WorkflowEditor => "workflow_editor",
            View::WorkflowRun => "workflow_run",
            View::ProjectSettings => "project_settings",
            View::RegisterProject => "register_project",
            View::Chat => "chat",
            View::Workspace => "workspace",
            View::RunHistory => "run_history",
        }
    }
}

/// Where the run the window shows is. [`RunState::as_str`] is how a [`When`] names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunState {
    /// Awaiting explicit operator recovery.
    Interrupted,
    Running,
    Paused,
    /// Waiting for someone to approve a step.
    NeedsApproval,
    Succeeded,
    Failed,
    Stopped,
    /// Stopped before its next step because an agent or model a step it will definitely reach uses
    /// can't be reached; it goes on from there once everything is reachable again. Since API 0.3.
    Frozen,
    /// Stopped before its next step, as [`RunState::Frozen`], until the agent of a step it will
    /// definitely reach is signed in again. Since API 0.3.
    NeedsSignIn,
    /// Stopped at an agent step whose agent sent nothing for the project's step timeout; Retry
    /// Step runs that step again. Since API 0.3.
    TimedOut,
    /// Stopped before its next agent step because an earlier step changed the agents' settings,
    /// hooks or rules; it goes on once someone keeps the change or puts those files back. Since
    /// API 0.3.
    SettingsChanged,
    /// Stopped at the end of a parallel block because what its lanes changed conflicts; it goes on
    /// once someone resolves the conflict, or keeps one lane's version. Since API 0.4.
    MergeConflict,
}

impl RunState {
    pub const ALL: [RunState; 12] = [
        RunState::Interrupted,
        RunState::Running,
        RunState::Paused,
        RunState::NeedsApproval,
        RunState::Succeeded,
        RunState::Failed,
        RunState::Stopped,
        RunState::Frozen,
        RunState::NeedsSignIn,
        RunState::TimedOut,
        RunState::SettingsChanged,
        RunState::MergeConflict,
    ];

    /// The state's name in a [`When`] (`"needs_approval"`).
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Interrupted => "interrupted",
            RunState::Running => "running",
            RunState::Paused => "paused",
            RunState::NeedsApproval => "needs_approval",
            RunState::Succeeded => "succeeded",
            RunState::Failed => "failed",
            RunState::Stopped => "stopped",
            RunState::Frozen => "frozen",
            RunState::NeedsSignIn => "needs_sign_in",
            RunState::TimedOut => "timed_out",
            RunState::SettingsChanged => "settings_changed",
            RunState::MergeConflict => "merge_conflict",
        }
    }
}

/// A project Bruk tracks, as a command learns of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProjectRef {
    /// Bruk's id for the project, as [`SettingsScope::Project`](crate::services::SettingsScope::Project) takes it.
    pub id: u64,
    pub name: String,
}

impl ProjectRef {
    pub fn new(id: u64, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
        }
    }
}

/// The step selected in Bruk's window: the run view's selected step on the Workflow Run page, and
/// the step selected in the Workflow Editor there. A step inspector shows it, with the panels
/// modules add for its kind (`inspector.panel`). Since API 0.3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SelectedStep {
    /// Its id in its workflow (`"plan"`), as `{{ steps.<id>.output }}` names it; empty when Bruk
    /// doesn't know it (a run an older Bruk saved).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    /// What kind of step it is; `None` when Bruk doesn't know (a run an older Bruk saved, or a
    /// module step whose source names no step type).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<StepKind>,
    /// Its number in the run open in the run view, from 1, as
    /// [`WorkspaceReadService::step_output`](crate::services::WorkspaceReadService::step_output)
    /// takes it; `None` in the Workflow Editor, where it is a step of a workflow rather than of a
    /// run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<usize>,
}

impl SelectedStep {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind: None,
            number: None,
        }
    }
}

setters!(SelectedStep {
    with_kind(kind): some_exact StepKind;
    with_number(number): some_exact usize;
});

/// What Bruk's window shows: what a [`When`] tests, and what a command learns when it runs
/// ([`CommandRequest::context`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct CommandContext {
    /// The page the window shows.
    pub view: View,
    /// Bruk tracks at least one project.
    pub has_projects: bool,
    /// The project selected in the sidebar.
    pub project: Option<ProjectRef>,
    /// Where the run the window shows is, on [`View::WorkflowRun`] with a run open.
    pub run_state: Option<RunState>,
    /// The step selected on the Workflow Run or Workflow Editor page, given when Bruk calls the
    /// module: to draw a view, handle one of its controls or run a command. Since API 0.3.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<SelectedStep>,
}

impl CommandContext {
    pub fn new(view: View) -> Self {
        Self {
            view,
            ..Self::default()
        }
    }

    /// Whether a project is selected.
    pub fn has_selected_project(&self) -> bool {
        self.project.is_some()
    }
}

setters!(CommandContext {
    with_projects(has_projects): exact bool;
    with_project(project): some_exact ProjectRef;
    with_run_state(run_state): some_exact RunState;
    with_step(step): some_exact SelectedStep;
});

// ---------------------------------------------------------------------------------------------
// `when` predicates
// ---------------------------------------------------------------------------------------------

/// Why a `when` predicate isn't one Bruk understands.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("`{when}` isn't a `when` predicate Bruk understands: {reason}")]
pub struct WhenError {
    pub when: String,
    pub reason: String,
}

/// A yes-or-no fact about the window: whether it has projects, a selected project, a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    Projects,
    SelectedProject,
    Run,
}

impl Flag {
    const ALL: [Flag; 3] = [Flag::Projects, Flag::SelectedProject, Flag::Run];

    fn name(self) -> &'static str {
        match self {
            Flag::Projects => "has_projects",
            Flag::SelectedProject => "has_selected_project",
            Flag::Run => "has_run",
        }
    }

    fn holds(self, context: &CommandContext) -> bool {
        match self {
            Flag::Projects => context.has_projects,
            Flag::SelectedProject => context.has_selected_project(),
            Flag::Run => context.run_state.is_some(),
        }
    }
}

/// A fact about the window that has a name for a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    View,
    RunState,
}

impl Key {
    fn name(self) -> &'static str {
        match self {
            Key::View => "view",
            Key::RunState => "run_state",
        }
    }

    fn values(self) -> Vec<&'static str> {
        match self {
            Key::View => View::ALL.iter().map(|view| view.as_str()).collect(),
            Key::RunState => RunState::ALL.iter().map(|state| state.as_str()).collect(),
        }
    }

    fn value(self, context: &CommandContext) -> Option<&'static str> {
        match self {
            Key::View => Some(context.view.as_str()),
            Key::RunState => context.run_state.map(RunState::as_str),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Flag(Flag),
    Compare {
        key: Key,
        value: &'static str,
        equal: bool,
    },
    Not(Box<Expr>),
    All(Vec<Expr>),
    Any(Vec<Expr>),
}

impl Expr {
    fn holds(&self, context: &CommandContext) -> bool {
        match self {
            Expr::Flag(flag) => flag.holds(context),
            Expr::Compare { key, value, equal } => (key.value(context) == Some(*value)) == *equal,
            Expr::Not(inner) => !inner.holds(context),
            Expr::All(all) => all.iter().all(|expr| expr.holds(context)),
            Expr::Any(any) => any.iter().any(|expr| expr.holds(context)),
        }
    }

    /// How tightly it binds when written: `||` loosest, then `&&`, then everything else.
    fn precedence(&self) -> u8 {
        match self {
            Expr::Any(_) => 0,
            Expr::All(_) => 1,
            _ => 2,
        }
    }

    fn write(&self, f: &mut fmt::Formatter<'_>, outer: u8) -> fmt::Result {
        let parens = self.precedence() < outer;
        if parens {
            f.write_str("(")?;
        }
        match self {
            Expr::Flag(flag) => f.write_str(flag.name())?,
            Expr::Compare { key, value, equal } => {
                let op = if *equal { "==" } else { "!=" };
                write!(f, "{} {op} \"{value}\"", key.name())?;
            }
            Expr::Not(inner) => {
                f.write_str("!")?;
                inner.write(f, 3)?;
            }
            Expr::All(all) => {
                for (i, expr) in all.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" && ")?;
                    }
                    expr.write(f, 2)?;
                }
            }
            Expr::Any(any) => {
                for (i, expr) in any.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" || ")?;
                    }
                    expr.write(f, 1)?;
                }
            }
        }
        if parens {
            f.write_str(")")?;
        }
        Ok(())
    }
}

/// Where a command, menu item, toolbar item or status bar item applies, from what Bruk's window
/// shows ([`CommandContext`]).
///
/// Written as an expression ([`When::parse`]), or built with [`When::view`],
/// [`When::has_selected_project`] and the like, joined with [`When::and`], [`When::or`] and `!`.
/// It is kept, and serialized, as the expression's text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct When(Expr);

impl When {
    /// Reads a predicate:
    ///
    /// - facts that hold or don't: `has_projects` (Bruk tracks a project), `has_selected_project`
    ///   (one is selected in the sidebar) and `has_run` (the window shows a run);
    /// - facts with a value, compared with `==` or `!=` to a quoted name: `view`, the page the
    ///   window shows (one of [`View::as_str`]: `"dashboard"`, `"inbox"`, `"machines"`,
    ///   `"work_queue"`, `"workflows"`, `"workflow_editor"`, `"workflow_run"`,
    ///   `"project_settings"`, `"register_project"`, `"chat"`, `"workspace"`, `"run_history"`), and
    ///   `run_state`, where the run it shows is (one of [`RunState::as_str`]: `"running"`, `"paused"`,
    ///   `"needs_approval"`, `"succeeded"`, `"failed"`, `"stopped"`, `"frozen"`,
    ///   `"needs_sign_in"`, `"timed_out"`, `"settings_changed"`, `"merge_conflict"`; without a
    ///   run, no `run_state == …` holds);
    /// - joined with `!`, `&&` and `||` (in that order of precedence), and parentheses.
    ///
    /// `has_selected_project && (view == "work_queue" || view == "workflows")`. A name Bruk doesn't
    /// know is an error, so a typo shows when the module is built rather than as an item that never
    /// appears.
    pub fn parse(text: &str) -> Result<Self, WhenError> {
        let mut parser = Parser {
            text,
            tokens: tokenize(text)?,
            at: 0,
        };
        let expr = parser.or()?;
        if let Some(token) = parser.tokens.get(parser.at) {
            return Err(parser.fail(&format!("it has {} where it should end", token.describe())));
        }
        Ok(Self(expr))
    }

    /// The window shows `view`.
    pub fn view(view: View) -> Self {
        Self(Expr::Compare {
            key: Key::View,
            value: view.as_str(),
            equal: true,
        })
    }

    /// The run the window shows is in `state`.
    pub fn run_state(state: RunState) -> Self {
        Self(Expr::Compare {
            key: Key::RunState,
            value: state.as_str(),
            equal: true,
        })
    }

    /// Bruk tracks at least one project.
    pub fn has_projects() -> Self {
        Self(Expr::Flag(Flag::Projects))
    }

    /// A project is selected in the sidebar.
    pub fn has_selected_project() -> Self {
        Self(Expr::Flag(Flag::SelectedProject))
    }

    /// The window shows a run.
    pub fn has_run() -> Self {
        Self(Expr::Flag(Flag::Run))
    }

    /// Both this and `other` hold.
    #[must_use]
    pub fn and(self, other: When) -> Self {
        let mut all = match self.0 {
            Expr::All(all) => all,
            expr => vec![expr],
        };
        match other.0 {
            Expr::All(more) => all.extend(more),
            expr => all.push(expr),
        }
        Self(Expr::All(all))
    }

    /// This, `other`, or both hold.
    #[must_use]
    pub fn or(self, other: When) -> Self {
        let mut any = match self.0 {
            Expr::Any(any) => any,
            expr => vec![expr],
        };
        match other.0 {
            Expr::Any(more) => any.extend(more),
            expr => any.push(expr),
        }
        Self(Expr::Any(any))
    }

    /// Whether it holds for what the window shows.
    pub fn matches(&self, context: &CommandContext) -> bool {
        self.0.holds(context)
    }
}

impl std::ops::Not for When {
    type Output = When;

    fn not(self) -> When {
        match self.0 {
            Expr::Not(inner) => When(*inner),
            expr => When(Expr::Not(Box::new(expr))),
        }
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write(f, 0)
    }
}

impl fmt::Debug for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "When({self})")
    }
}

impl TryFrom<String> for When {
    type Error = WhenError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl std::str::FromStr for When {
    type Err = WhenError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl TryFrom<&str> for When {
    type Error = WhenError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<When> for String {
    fn from(when: When) -> Self {
        when.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Name(String),
    Text(String),
    Not,
    And,
    Or,
    Equal,
    NotEqual,
    Open,
    Close,
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Token::Name(name) => format!("`{name}`"),
            Token::Text(text) => format!("\"{text}\""),
            Token::Not => "`!`".to_owned(),
            Token::And => "`&&`".to_owned(),
            Token::Or => "`||`".to_owned(),
            Token::Equal => "`==`".to_owned(),
            Token::NotEqual => "`!=`".to_owned(),
            Token::Open => "`(`".to_owned(),
            Token::Close => "`)`".to_owned(),
        }
    }
}

fn tokenize(text: &str) -> Result<Vec<Token>, WhenError> {
    let fail = |reason: String| WhenError {
        when: text.to_owned(),
        reason,
    };
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '(' => tokens.push(Token::Open),
            ')' => tokens.push(Token::Close),
            '!' if chars.peek() == Some(&'=') => {
                chars.next();
                tokens.push(Token::NotEqual);
            }
            '!' => tokens.push(Token::Not),
            '=' if chars.peek() == Some(&'=') => {
                chars.next();
                tokens.push(Token::Equal);
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                tokens.push(Token::And);
            }
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                tokens.push(Token::Or);
            }
            '"' | '\'' => {
                let mut value = String::new();
                loop {
                    match chars.next() {
                        Some(end) if end == c => break,
                        Some(other) => value.push(other),
                        None => return Err(fail(format!("a quote ({c}) is never closed"))),
                    }
                }
                tokens.push(Token::Text(value));
            }
            c if c.is_ascii_lowercase() || c == '_' => {
                let mut name = String::from(c);
                while let Some(&next) = chars.peek() {
                    if next.is_ascii_lowercase() || next.is_ascii_digit() || next == '_' {
                        name.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Name(name));
            }
            other => return Err(fail(format!("it has {other:?}, which it can't read"))),
        }
    }
    if tokens.is_empty() {
        return Err(fail("it is empty".to_owned()));
    }
    Ok(tokens)
}

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    at: usize,
}

impl Parser<'_> {
    fn fail(&self, reason: &str) -> WhenError {
        WhenError {
            when: self.text.to_owned(),
            reason: reason.to_owned(),
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn or(&mut self) -> Result<Expr, WhenError> {
        let mut any = vec![self.and()?];
        while self.peek() == Some(&Token::Or) {
            self.at += 1;
            any.push(self.and()?);
        }
        Ok(if any.len() == 1 {
            any.remove(0)
        } else {
            Expr::Any(any)
        })
    }

    fn and(&mut self) -> Result<Expr, WhenError> {
        let mut all = vec![self.unary()?];
        while self.peek() == Some(&Token::And) {
            self.at += 1;
            all.push(self.unary()?);
        }
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::All(all)
        })
    }

    fn unary(&mut self) -> Result<Expr, WhenError> {
        match self.next() {
            Some(Token::Not) => Ok(Expr::Not(Box::new(self.unary()?))),
            Some(Token::Open) => {
                let inner = self.or()?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err(self.fail("a `(` is never closed")),
                }
            }
            Some(Token::Name(name)) => self.fact(&name),
            Some(other) => Err(self.fail(&format!(
                "it has {} where a fact should be",
                other.describe()
            ))),
            None => Err(self.fail("it ends where a fact should be")),
        }
    }

    fn fact(&mut self, name: &str) -> Result<Expr, WhenError> {
        if let Some(flag) = Flag::ALL.into_iter().find(|flag| flag.name() == name) {
            if matches!(self.peek(), Some(Token::Equal | Token::NotEqual)) {
                return Err(self.fail(&format!(
                    "`{name}` holds or doesn't: write `{name}` or `!{name}` rather than comparing it"
                )));
            }
            return Ok(Expr::Flag(flag));
        }
        let key = match name {
            "view" => Key::View,
            "run_state" => Key::RunState,
            _ => {
                return Err(self.fail(&format!(
                    "`{name}` isn't something Bruk knows; it knows {}, `view` and `run_state`",
                    Flag::ALL
                        .map(|flag| format!("`{}`", flag.name()))
                        .join(", ")
                )));
            }
        };
        let equal = match self.next() {
            Some(Token::Equal) => true,
            Some(Token::NotEqual) => false,
            _ => {
                return Err(self.fail(&format!(
                    "`{name}` has a value: compare it, as in `{name} == \"{}\"`",
                    key.values()[0]
                )));
            }
        };
        let Some(Token::Text(value)) = self.next() else {
            return Err(self.fail(&format!("`{name}` is compared with a quoted name")));
        };
        let Some(value) = key.values().into_iter().find(|known| *known == value) else {
            return Err(self.fail(&format!(
                "`{name}` is never \"{value}\"; it is one of {}",
                key.values()
                    .iter()
                    .map(|known| format!("\"{known}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        Ok(Expr::Compare { key, value, equal })
    }
}

// ---------------------------------------------------------------------------------------------
// Contributions
// ---------------------------------------------------------------------------------------------

/// A command (`command`): something the module does when people choose it in the command palette,
/// press its shortcut, or choose a menu item, toolbar item or status bar item that runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CommandContribution {
    pub id: CommandId,
    /// What the palette and menus call it (`"Sync Deploy Status"`), at most [`MAX_TITLE_LEN`]
    /// characters.
    pub title: String,
    /// A line under the title in the palette.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// More words the palette's search finds it by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// The keyboard shortcut it asks for. Bruk ignores one that its own commands, or a module
    /// loaded earlier, already use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<KeyShortcut>,
    /// Where it applies: elsewhere the palette leaves it out, its shortcut does nothing, and the
    /// items that run it are dimmed or hidden. Everywhere without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl CommandContribution {
    pub fn new(id: CommandId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
            keywords: Vec::new(),
            shortcut: None,
            when: None,
        }
    }

    /// Whether it applies to what the window shows.
    pub fn applies(&self, context: &CommandContext) -> bool {
        self.when.as_ref().is_none_or(|when| when.matches(context))
    }
}

setters!(CommandContribution {
    with_description(description): into String;
    with_keyword(keywords): push String;
    with_shortcut(shortcut): some_exact KeyShortcut;
    with_when(when): some_exact When;
});

/// The menus a module may add items to, each in the *From modules* group at its bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ModuleMenu {
    View,
    Project,
    Workflow,
    Run,
}

impl ModuleMenu {
    pub const ALL: [ModuleMenu; 4] = [
        ModuleMenu::View,
        ModuleMenu::Project,
        ModuleMenu::Workflow,
        ModuleMenu::Run,
    ];

    /// The menu's title in the menu bar.
    pub fn title(self) -> &'static str {
        match self {
            ModuleMenu::View => "View",
            ModuleMenu::Project => "Project",
            ModuleMenu::Workflow => "Workflow",
            ModuleMenu::Run => "Run",
        }
    }
}

/// A menu item (`menu.item`) that runs one of the module's commands, in the *From modules* group
/// of one of the menus modules may use. It shows the command's shortcut, and is dimmed where its
/// `when` or the command's doesn't hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MenuItemContribution {
    pub menu: ModuleMenu,
    /// The command it runs: one the module lists.
    pub command: CommandId,
    /// What it says, when not the command's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl MenuItemContribution {
    pub fn new(menu: ModuleMenu, command: CommandId) -> Self {
        Self {
            menu,
            command,
            title: None,
            when: None,
        }
    }
}

setters!(MenuItemContribution {
    with_title(title): some String;
    with_when(when): some_exact When;
});

/// One entry of a toolbar item's menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolbarMenuEntry {
    /// The command it runs: one the module lists.
    pub command: CommandId,
    /// What it says, when not the command's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl ToolbarMenuEntry {
    pub fn new(command: CommandId) -> Self {
        Self {
            command,
            title: None,
        }
    }
}

setters!(ToolbarMenuEntry {
    with_title(title): some String;
});

/// What pressing a toolbar item does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolbarAction {
    /// Runs one of the module's commands.
    Command { command: CommandId },
    /// Opens a menu of the module's commands.
    Menu { entries: Vec<ToolbarMenuEntry> },
}

/// A toolbar item (`toolbar.item`): a button at the trailing end of the window's header toolbar,
/// with the module's badge, that runs a command or opens a menu of them, shown while its `when`
/// holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolbarItemContribution {
    pub id: ToolbarItemId,
    /// What the button says, at most [`MAX_TITLE_LEN`] characters.
    pub title: String,
    /// What its tooltip says besides its module's name; the title without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// An icon before the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    pub action: ToolbarAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl ToolbarItemContribution {
    /// A button that runs `command`.
    pub fn button(id: ToolbarItemId, title: impl Into<String>, command: CommandId) -> Self {
        Self::with_action(id, title, ToolbarAction::Command { command })
    }

    /// A button that opens a menu of `entries`.
    pub fn menu(
        id: ToolbarItemId,
        title: impl Into<String>,
        entries: impl IntoIterator<Item = ToolbarMenuEntry>,
    ) -> Self {
        Self::with_action(
            id,
            title,
            ToolbarAction::Menu {
                entries: entries.into_iter().collect(),
            },
        )
    }

    fn with_action(id: ToolbarItemId, title: impl Into<String>, action: ToolbarAction) -> Self {
        Self {
            id,
            title: title.into(),
            tooltip: None,
            icon: None,
            action,
            when: None,
        }
    }

    /// The commands it runs, in order.
    pub fn commands(&self) -> Vec<&CommandId> {
        match &self.action {
            ToolbarAction::Command { command } => vec![command],
            ToolbarAction::Menu { entries } => entries.iter().map(|entry| &entry.command).collect(),
        }
    }
}

setters!(ToolbarItemContribution {
    with_tooltip(tooltip): some String;
    with_icon(icon): some_exact IconRef;
    with_when(when): some_exact When;
});

/// A status bar item (`statusbar.item`): a short text, with an icon if it likes, in the window's
/// footer bar, shown while its `when` holds. Pressing it runs its command, if it has one, or opens
/// its view in a popover above it, if it has one of those instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatusBarItemContribution {
    pub id: StatusBarItemId,
    /// What it says, on one line of at most [`MAX_STATUS_TEXT_LEN`] characters.
    pub text: String,
    /// What its tooltip says besides its module's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// The command pressing it runs: one the module lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandId>,
    /// The view pressing it opens in a popover above it: one the module lists
    /// ([`ModuleManifest::with_view`](crate::ModuleManifest::with_view)). An item runs a command
    /// or opens a view, not both. Since API 0.3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl StatusBarItemContribution {
    pub fn new(id: StatusBarItemId, text: impl Into<String>) -> Self {
        Self {
            id,
            text: text.into(),
            tooltip: None,
            icon: None,
            command: None,
            view: None,
            when: None,
        }
    }
}

setters!(StatusBarItemContribution {
    with_tooltip(tooltip): some String;
    with_icon(icon): some_exact IconRef;
    with_command(command): some_exact CommandId;
    with_view(view): some_exact ViewId;
    with_when(when): some_exact When;
});

// ---------------------------------------------------------------------------------------------
// Running commands
// ---------------------------------------------------------------------------------------------

/// Where people chose a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommandSource {
    Palette,
    Shortcut,
    Menu,
    Toolbar,
    StatusBar,
}

/// A command people chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CommandRequest {
    pub command: CommandId,
    pub source: CommandSource,
    /// What the window showed when it was chosen.
    #[serde(default)]
    pub context: CommandContext,
}

impl CommandRequest {
    pub fn new(command: CommandId, source: CommandSource, context: CommandContext) -> Self {
        Self {
            command,
            source,
            context,
        }
    }
}

/// What running a command came to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct CommandOutcome {
    /// A line Bruk shows in its status line (`"Deploy status is up to date."`).
    pub message: Option<String>,
}

impl CommandOutcome {
    /// Done, with nothing to say.
    pub fn done() -> Self {
        Self::default()
    }
}

setters!(CommandOutcome {
    with_message(message): some String;
});

/// Runs the module's commands (`command`). [`Module::command_handler`](crate::Module::command_handler)
/// returns it, exactly when the module lists commands.
///
/// Bruk calls it from worker threads, never the UI thread, and only while the module is on.
pub trait CommandHandler: Send + Sync {
    /// Runs `request.command`, one of the commands the module's manifest lists. `cancel` fires
    /// when Bruk quits.
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError>;
}

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------

fn check_title(
    module: &ModuleId,
    item: &str,
    what: &str,
    title: &str,
    max: usize,
) -> Result<(), ManifestError> {
    let invalid = |message: String| ManifestError::InvalidChrome {
        module: module.clone(),
        item: item.to_owned(),
        message,
    };
    if title.trim().is_empty() {
        return Err(invalid(format!("has no {what}")));
    }
    if title.contains(['\n', '\r']) {
        return Err(invalid(format!("has a {what} of more than one line")));
    }
    if title.chars().count() > max {
        return Err(invalid(format!(
            "has a {what} longer than {max} characters"
        )));
    }
    Ok(())
}

fn check_icon(module: &ModuleId, item: &str, icon: Option<&IconRef>) -> Result<(), ManifestError> {
    let problem = match icon {
        Some(IconRef::Named { name }) if name.trim().is_empty() => Some("names no icon"),
        Some(IconRef::Monogram { text }) if !(1..=2).contains(&text.trim().chars().count()) => {
            Some("has a monogram that isn't one or two letters")
        }
        Some(IconRef::SvgTemplate { svg }) if !svg.trim_start().starts_with("<svg") => {
            Some("has an SVG icon that isn't SVG markup")
        }
        Some(IconRef::SvgTemplate { svg }) if svg.len() > 16 * 1024 => {
            Some("has an SVG icon larger than 16 KiB")
        }
        _ => None,
    };
    match problem {
        Some(message) => Err(ManifestError::InvalidChrome {
            module: module.clone(),
            item: item.to_owned(),
            message: message.to_owned(),
        }),
        None => Ok(()),
    }
}

/// Checks a manifest's commands, menu items, toolbar items and status bar items: ids each used
/// once, titles and texts present and short, every item running a command the module lists, no
/// two commands asking for the same shortcut, and no menu running the same command twice.
pub(crate) fn validate(
    module: &ModuleId,
    contributions: &ContributionManifest,
) -> Result<(), ManifestError> {
    let mut commands = BTreeSet::new();
    let mut shortcuts = BTreeSet::new();
    for command in &contributions.commands {
        let item = format!("command `{}`", command.id);
        if !commands.insert(&command.id) {
            return Err(ManifestError::DuplicateCommand {
                module: module.clone(),
                command: command.id.clone(),
            });
        }
        check_title(module, &item, "title", &command.title, MAX_TITLE_LEN)?;
        if let Some(shortcut) = &command.shortcut
            && !shortcuts.insert(shortcut)
        {
            return Err(ManifestError::InvalidChrome {
                module: module.clone(),
                item,
                message: format!(
                    "asks for {}, which another of its commands asks for",
                    shortcut.label()
                ),
            });
        }
    }
    let known = |item: &str, command: &CommandId| {
        if commands.contains(command) {
            Ok(())
        } else {
            Err(ManifestError::UnknownCommand {
                module: module.clone(),
                item: item.to_owned(),
                command: command.clone(),
            })
        }
    };

    let mut menu_items = BTreeSet::new();
    for menu_item in &contributions.menu_items {
        let item = format!("{} menu item", menu_item.menu.title());
        known(&item, &menu_item.command)?;
        if !menu_items.insert((menu_item.menu, &menu_item.command)) {
            return Err(ManifestError::InvalidChrome {
                module: module.clone(),
                item,
                message: format!(
                    "runs `{}`, as another item of that menu does",
                    menu_item.command
                ),
            });
        }
        if let Some(title) = &menu_item.title {
            check_title(module, &item, "title", title, MAX_TITLE_LEN)?;
        }
    }

    let mut toolbar_items = BTreeSet::new();
    for toolbar_item in &contributions.toolbar_items {
        let item = format!("toolbar item `{}`", toolbar_item.id);
        if !toolbar_items.insert(&toolbar_item.id) {
            return Err(ManifestError::InvalidChrome {
                module: module.clone(),
                item,
                message: "is listed more than once".to_owned(),
            });
        }
        check_title(module, &item, "title", &toolbar_item.title, MAX_TITLE_LEN)?;
        check_icon(module, &item, toolbar_item.icon.as_ref())?;
        if let ToolbarAction::Menu { entries } = &toolbar_item.action {
            if entries.is_empty() {
                return Err(ManifestError::InvalidChrome {
                    module: module.clone(),
                    item,
                    message: "opens a menu with nothing in it".to_owned(),
                });
            }
            for entry in entries {
                if let Some(title) = &entry.title {
                    check_title(module, &item, "menu entry title", title, MAX_TITLE_LEN)?;
                }
            }
        }
        for command in toolbar_item.commands() {
            known(&item, command)?;
        }
    }

    let mut status_items = BTreeSet::new();
    for status_item in &contributions.statusbar_items {
        let item = format!("status bar item `{}`", status_item.id);
        if !status_items.insert(&status_item.id) {
            return Err(ManifestError::InvalidChrome {
                module: module.clone(),
                item,
                message: "is listed more than once".to_owned(),
            });
        }
        check_title(
            module,
            &item,
            "text",
            &status_item.text,
            MAX_STATUS_TEXT_LEN,
        )?;
        check_icon(module, &item, status_item.icon.as_ref())?;
        if let Some(command) = &status_item.command {
            known(&item, command)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
