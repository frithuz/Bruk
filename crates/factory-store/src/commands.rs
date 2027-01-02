//! Commands and the window chrome modules contribute (`command`, `menu.item`, `toolbar.item`,
//! `statusbar.item`, BRUK-82), as Bruk's window draws them: the command palette (⌘K), the
//! *From modules* groups of the menus, the trailing end of the header toolbar and the footer bar.
//!
//! The list comes from the module host once it has started, and again whenever a module that
//! contributes any of them is turned on or off. A shortcut a module's command asks for is kept only
//! when none of Bruk's own commands ([`BUILTIN_SHORTCUTS`]) and no module loaded earlier uses it;
//! one that is ignored is logged. Each item shows where its `when` holds for what the window shows
//! ([`command_context`]), and a command runs on a worker thread, once at a time, saying what it
//! did, or why it failed, in the status line. A status bar item may open one of its module's
//! views in a popover instead ([`crate::module_views`]).

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use factory_module_api::{
    CommandId,
    agent::IconRef,
    commands::{
        CommandContext, CommandRequest, CommandSource, KeyShortcut, ModuleMenu, ProjectRef,
        RunState, SelectedStep, ToolbarAction, View, When, command_ref, split_command_ref,
    },
};
use factory_modules::{HostState, ModuleChrome};
use factory_workflows::RunExecutionState;
use nsh_core::{keymap::Keystroke, prelude::*};

use crate::{
    host::{is_current_host, module_host_slot},
    jobs::run_in_background,
    shell::{ActiveView, active_view, set_status_message},
};

/// The keyboard shortcuts Bruk's own commands use, as its menus write them: every shortcut of the
/// menu bar (`factory-app`'s menus check they're all here), the Inbox's, and the ones macOS keeps
/// for itself (Quit, Hide, Minimize, the Edit menu's, cycling windows, Help's search). A module's
/// command never takes one of them.
pub const BUILTIN_SHORTCUTS: &[&str] = &[
    // Bruk
    "mod+,",
    "mod+h",
    "alt+mod+h",
    "mod+q",
    // File
    "mod+n",
    "mod+t",
    "mod+shift+n",
    "mod+o",
    "mod+shift+e",
    "mod+w",
    // Edit
    "mod+z",
    "shift+mod+z",
    "mod+x",
    "mod+c",
    "mod+v",
    "mod+a",
    "mod+f",
    "alt+mod+f",
    // View
    "ctrl+cmd+s",
    "alt+mod+i",
    "mod+k",
    "mod+1",
    "mod+2",
    "mod+3",
    "mod+4",
    "mod+5",
    "alt+mod+left",
    "alt+mod+right",
    "ctrl+cmd+f",
    // Project
    "mod+0",
    "mod+shift+i",
    "mod+shift+,",
    "alt+mod+o",
    // Workflow
    "mod+e",
    "alt+mod+n",
    "mod+shift+v",
    // Run
    "mod+r",
    "mod+shift+r",
    "alt+mod+enter",
    "mod+.",
    "mod+shift+.",
    "alt+mod+r",
    "mod+enter",
    "mod+y",
    // Window
    "mod+m",
    "mod+shift+d",
    "mod+i",
    "alt+mod+m",
    "mod+shift+m",
    "mod+`",
    // Help
    "shift+mod+/",
    // The Inbox's own
    "mod+backspace",
];

/// A module's command, as the palette lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleCommand {
    pub module_id: String,
    /// The module's name, for its badge.
    pub module_name: String,
    /// How Bruk names it: `<module id>/<command id>`.
    pub reference: String,
    pub title: String,
    pub description: String,
    pub keywords: Vec<String>,
    /// Its shortcut, unless Bruk ignored it because Bruk or an earlier module uses it.
    pub shortcut: Option<KeyShortcut>,
    pub when: Option<When>,
}

impl ModuleCommand {
    /// Whether it applies to what the window shows.
    pub fn applies(&self, context: &CommandContext) -> bool {
        self.when.as_ref().is_none_or(|when| when.matches(context))
    }

    /// Its shortcut as macOS shows it (`"⇧⌘U"`).
    pub fn shortcut_label(&self) -> Option<String> {
        self.shortcut.as_ref().map(KeyShortcut::label)
    }

    /// Whether `query` (lower case) finds it: in its title, description, keywords or module name.
    pub fn matches_query(&self, query: &str) -> bool {
        query.is_empty()
            || [&self.title, &self.description, &self.module_name]
                .into_iter()
                .chain(&self.keywords)
                .any(|text| text.to_lowercase().contains(query))
    }
}

/// A module's item in one of the menus' *From modules* group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleMenuEntry {
    pub module_name: String,
    /// The command it runs.
    pub reference: String,
    pub title: String,
    pub shortcut: Option<KeyShortcut>,
    /// Whether its `when`, and its command's, hold for what the window shows.
    pub enabled: bool,
}

/// What a module's toolbar item does when pressed.
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleToolbarAction {
    /// Runs the command.
    Command { reference: String, enabled: bool },
    /// Opens a menu of commands.
    Menu(Vec<ModuleMenuEntry>),
}

/// A module's toolbar item, while its `when` holds.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleToolbarItem {
    pub module_id: String,
    pub module_name: String,
    pub id: String,
    pub title: String,
    pub tooltip: Option<String>,
    pub icon: Option<IconRef>,
    pub action: ModuleToolbarAction,
}

/// A module's status bar item, while its `when` holds.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleStatusItem {
    pub module_id: String,
    pub module_name: String,
    pub id: String,
    pub text: String,
    pub tooltip: Option<String>,
    pub icon: Option<IconRef>,
    /// The command pressing it runs, while that command applies.
    pub command: Option<String>,
    /// The view pressing it opens in a popover: its id, and its title.
    pub view: Option<(String, String)>,
}

#[derive(Clone, Default)]
struct CommandsState {
    /// From the host that is up; empty until it has started.
    chrome: Vec<ModuleChrome>,
    /// The commands of [`CommandsState::chrome`], shortcuts that clash left out.
    commands: Vec<ModuleCommand>,
    /// A command name may be reused after disconnect and reactivation.
    /// Match the invocation as well as the name before accepting its reply.
    running: HashMap<String, Arc<()>>,
    palette_open: bool,
}

impl CommandsState {
    fn finish(&mut self, reference: &str, invocation: &Arc<()>) -> bool {
        if !self
            .running
            .get(reference)
            .is_some_and(|running| Arc::ptr_eq(running, invocation))
        {
            return false;
        }
        self.running.remove(reference);
        true
    }
}

fn state() -> Signal<CommandsState> {
    global::<CommandsState>()
}

/// Forgets the commands modules add, for a reset.
pub(crate) fn forget_everything() {
    state().set(CommandsState::default());
}

/// What the window shows, as a module's `when` tests it and a command learns of it.
pub fn command_context() -> CommandContext {
    let view = match active_view() {
        ActiveView::Dashboard => View::Dashboard,
        ActiveView::Inbox => View::Inbox,
        ActiveView::Machines => View::Machines,
        ActiveView::WorkQueue => View::WorkQueue,
        // To modules a project's definitions are one page.
        ActiveView::Workflows | ActiveView::Agents | ActiveView::AgentEditor => View::Workflows,
        ActiveView::WorkflowEditor => View::WorkflowEditor,
        ActiveView::WorkflowRun => View::WorkflowRun,
        ActiveView::ProjectSettings => View::ProjectSettings,
        ActiveView::Workspace => View::Workspace,
        ActiveView::RunHistory => View::RunHistory,
        ActiveView::RegisterProject => View::RegisterProject,
        ActiveView::Chat => View::Chat,
    };
    let mut context = CommandContext::new(view).with_projects(!crate::project_ids().is_empty());
    if let Some(project) = crate::selected_project() {
        context = context.with_project(ProjectRef::new(project.id, project.name));
    }
    if view == View::WorkflowRun
        && let Some(state) = crate::runs::view::active_workflow_run_open_state()
    {
        context = context.with_run_state(match state {
            RunExecutionState::Running
            | RunExecutionState::Pausing
            | RunExecutionState::Resuming
            | RunExecutionState::WaitingForSetup => RunState::Running,
            RunExecutionState::Paused => RunState::Paused,
            RunExecutionState::NeedsApproval => RunState::NeedsApproval,
            RunExecutionState::Succeeded => RunState::Succeeded,
            RunExecutionState::Failed => RunState::Failed,
            RunExecutionState::Stopped => RunState::Stopped,
            RunExecutionState::Frozen => RunState::Frozen,
            RunExecutionState::NeedsSignIn => RunState::NeedsSignIn,
            RunExecutionState::TimedOut => RunState::TimedOut,
            RunExecutionState::SettingsChanged => RunState::SettingsChanged,
            RunExecutionState::Interrupted => RunState::Interrupted,
            RunExecutionState::MergeConflict => RunState::MergeConflict,
        });
    }
    context
}

/// The step selected on the page the window shows: the run view's selected step on the Workflow
/// Run page, the step selected in the Workflow Editor there; `None` elsewhere, and while no step
/// is selected.
pub fn selected_step() -> Option<SelectedStep> {
    match active_view() {
        ActiveView::WorkflowRun => crate::runs::view::selected_run_step(),
        ActiveView::WorkflowEditor => crate::workflow_editor::selected_editor_step(),
        _ => None,
    }
}

/// What the window shows, as a module learns of it when Bruk calls it (to draw a view, handle one
/// of its controls or run a command): [`command_context`] and the selected step.
pub(crate) fn call_context() -> CommandContext {
    let context = command_context();
    match selected_step() {
        Some(step) => context.with_step(step),
        None => context,
    }
}

fn keystroke(shortcut: &str) -> Option<Keystroke> {
    Keystroke::parse_with(shortcut, true).ok()
}

/// The commands of `chrome`, in load order, each keeping its shortcut only when none of Bruk's
/// own commands and no command before it uses that shortcut. Each one left out is logged.
pub(crate) fn resolve_commands(chrome: &[ModuleChrome]) -> Vec<ModuleCommand> {
    let builtin: BTreeSet<String> = BUILTIN_SHORTCUTS
        .iter()
        .filter_map(|shortcut| keystroke(shortcut))
        .map(|stroke| format!("{stroke:?}"))
        .collect();
    let mut taken: HashMap<String, String> = HashMap::new();
    let mut commands = Vec::new();
    for module in chrome {
        for command in &module.commands {
            let reference = command_ref(&module.module_id, &command.id);
            let shortcut = command.shortcut.clone().filter(|shortcut| {
                let Some(stroke) = keystroke(shortcut.as_str()) else {
                    log::warn!(
                        target: "bruk::modules",
                        "command.shortcut_ignored command={reference} shortcut={shortcut} reason=unreadable"
                    );
                    return false;
                };
                let key = format!("{stroke:?}");
                if builtin.contains(&key) {
                    log::warn!(
                        target: "bruk::modules",
                        "command.shortcut_ignored command={reference} shortcut={shortcut} reason=builtin"
                    );
                    return false;
                }
                if let Some(earlier) = taken.get(&key) {
                    log::warn!(
                        target: "bruk::modules",
                        "command.shortcut_ignored command={reference} shortcut={shortcut} reason=taken_by:{earlier}"
                    );
                    return false;
                }
                taken.insert(key, reference.clone());
                true
            });
            commands.push(ModuleCommand {
                module_id: module.module_id.to_string(),
                module_name: module.module_name.clone(),
                reference,
                title: command.title.clone(),
                description: command.description.clone(),
                keywords: command.keywords.clone(),
                shortcut,
                when: command.when.clone(),
            });
        }
    }
    commands
}

/// The commands of the modules that are on, in load order: none while the host starts.
pub fn module_commands() -> Vec<ModuleCommand> {
    state().with(|s| s.commands.clone())
}

/// The command `reference` names, while its module is on.
pub fn module_command(reference: &str) -> Option<ModuleCommand> {
    state().with(|s| {
        s.commands
            .iter()
            .find(|command| command.reference == reference.trim())
            .cloned()
    })
}

/// The modules' commands that apply to what the window shows, as the palette lists them.
pub fn available_module_commands() -> Vec<ModuleCommand> {
    let context = command_context();
    module_commands()
        .into_iter()
        .filter(|command| command.applies(&context))
        .collect()
}

/// The modules' commands whose shortcuts Bruk binds now: those Bruk kept, applying to what the
/// window shows.
pub fn module_shortcuts() -> Vec<(KeyShortcut, String)> {
    available_module_commands()
        .into_iter()
        .filter_map(|command| {
            command
                .shortcut
                .map(|shortcut| (shortcut, command.reference))
        })
        .collect()
}

fn command_applies(commands: &[ModuleCommand], reference: &str, context: &CommandContext) -> bool {
    commands
        .iter()
        .find(|command| command.reference == reference)
        .is_some_and(|command| command.applies(context))
}

fn entry(
    module: &ModuleChrome,
    commands: &[ModuleCommand],
    command: &CommandId,
    title: Option<&String>,
    when: Option<&When>,
    context: &CommandContext,
) -> ModuleMenuEntry {
    let reference = command_ref(&module.module_id, command);
    let found = commands.iter().find(|known| known.reference == reference);
    ModuleMenuEntry {
        module_name: module.module_name.clone(),
        title: title
            .cloned()
            .or_else(|| found.map(|known| known.title.clone()))
            .unwrap_or_else(|| command.to_string()),
        shortcut: found.and_then(|known| known.shortcut.clone()),
        enabled: when.is_none_or(|when| when.matches(context))
            && command_applies(commands, &reference, context),
        reference,
    }
}

/// The modules' items in `menu`'s *From modules* group, in load order; those whose `when`, or
/// whose command's, doesn't hold are disabled.
pub fn module_menu_entries(menu: ModuleMenu) -> Vec<ModuleMenuEntry> {
    let context = command_context();
    state().with(|s| {
        s.chrome
            .iter()
            .flat_map(|module| {
                module
                    .menu_items
                    .iter()
                    .filter(move |item| item.menu == menu)
                    .map(|item| {
                        entry(
                            module,
                            &s.commands,
                            &item.command,
                            item.title.as_ref(),
                            item.when.as_ref(),
                            &context,
                        )
                    })
            })
            .collect()
    })
}

/// The modules' toolbar items whose `when` holds for what the window shows, in load order.
pub fn module_toolbar_items() -> Vec<ModuleToolbarItem> {
    let context = command_context();
    state().with(|s| {
        s.chrome
            .iter()
            .flat_map(|module| {
                let context = &context;
                module
                    .toolbar_items
                    .iter()
                    .filter(move |item| item.when.as_ref().is_none_or(|when| when.matches(context)))
                    .map(move |item| ModuleToolbarItem {
                        module_id: module.module_id.to_string(),
                        module_name: module.module_name.clone(),
                        id: item.id.to_string(),
                        title: item.title.clone(),
                        tooltip: item.tooltip.clone(),
                        icon: item.icon.clone(),
                        action: match &item.action {
                            ToolbarAction::Command { command } => {
                                let reference = command_ref(&module.module_id, command);
                                ModuleToolbarAction::Command {
                                    enabled: command_applies(&s.commands, &reference, context),
                                    reference,
                                }
                            }
                            ToolbarAction::Menu { entries } => ModuleToolbarAction::Menu(
                                entries
                                    .iter()
                                    .map(|menu_entry| {
                                        entry(
                                            module,
                                            &s.commands,
                                            &menu_entry.command,
                                            menu_entry.title.as_ref(),
                                            None,
                                            context,
                                        )
                                    })
                                    .collect(),
                            ),
                            _ => ModuleToolbarAction::Menu(Vec::new()),
                        },
                    })
            })
            .collect()
    })
}

/// The modules' status bar items whose `when` holds for what the window shows, in load order.
pub fn module_statusbar_items() -> Vec<ModuleStatusItem> {
    let context = command_context();
    state().with(|s| {
        s.chrome
            .iter()
            .flat_map(|module| {
                let context = &context;
                module
                    .statusbar_items
                    .iter()
                    .filter(move |item| item.when.as_ref().is_none_or(|when| when.matches(context)))
                    .map(move |item| ModuleStatusItem {
                        module_id: module.module_id.to_string(),
                        module_name: module.module_name.clone(),
                        id: item.id.to_string(),
                        text: item.text.clone(),
                        tooltip: item.tooltip.clone(),
                        icon: item.icon.clone(),
                        command: item
                            .command
                            .as_ref()
                            .map(|command| command_ref(&module.module_id, command))
                            .filter(|reference| command_applies(&s.commands, reference, context)),
                        view: item.view.as_ref().map(|view| {
                            let title = module
                                .view(view.as_str())
                                .map_or_else(|| view.to_string(), |found| found.title.clone());
                            (view.to_string(), title)
                        }),
                    })
            })
            .collect()
    })
}

/// Whether the command `reference` names is running.
pub fn module_command_running(reference: &str) -> bool {
    state().with(|s| s.running.contains_key(reference))
}

/// Runs a module's command people chose, on a worker thread, and says in the status line what it
/// did or why it failed. A command that doesn't apply to what the window shows, or is still
/// running, isn't run again.
pub fn run_module_command(reference: &str, source: CommandSource) {
    let Some(command) = module_command(reference) else {
        set_status_message(format!("No module that is on has the command {reference}."));
        return;
    };
    let context = call_context();
    if !command.applies(&context) {
        set_status_message(format!("{} isn't available here.", command.title));
        return;
    }
    let Some((module, id)) = split_command_ref(&command.reference) else {
        return;
    };
    let HostState::Ready(host) = module_host_slot().state() else {
        set_status_message(format!(
            "{} isn't ready yet: Bruk's modules are starting.",
            command.title
        ));
        return;
    };
    if state().with_untracked(|s| s.running.contains_key(reference)) {
        return;
    }
    let request = CommandRequest::new(id, source, context);
    let job = match host.prepare_command(module.as_str(), request) {
        Ok(job) => job,
        Err(error) => {
            set_status_message(format!("{} couldn't start. {error}", command.title));
            return;
        }
    };
    let invocation = Arc::new(());
    state().update(|s| {
        s.running
            .insert(command.reference.clone(), invocation.clone());
    });
    crate::workspace_read::capture_window();
    let title = command.title.clone();
    let reference = command.reference.clone();
    run_in_background("running a module's command", job, move |answer| {
        if !is_current_host(&host) {
            return;
        }
        let mut current = false;
        state().update(|s| {
            current = s.finish(&reference, &invocation);
        });
        if !current {
            return;
        }
        match answer {
            Ok(Ok(outcome)) => {
                if let Some(message) = outcome.message.filter(|m| !m.trim().is_empty()) {
                    set_status_message(message);
                }
            }
            Ok(Err(err)) if err.is_cancelled() => {}
            Ok(Err(err)) => set_status_message(format!("{title} didn't finish: {err}")),
            Err(_) => set_status_message(format!("{title} stopped unexpectedly.")),
        }
    });
}

/// Whether the command palette (⌘K) is open.
pub fn command_palette_open() -> bool {
    state().with(|s| s.palette_open)
}

/// Opens the command palette, or closes it.
pub fn toggle_command_palette() {
    state().update(|s| s.palette_open = !s.palette_open);
}

pub fn set_command_palette_open(open: bool) {
    if state().with_untracked(|s| s.palette_open) != open {
        state().update(|s| s.palette_open = open);
    }
}

/// Reads the modules' chrome from the host that is up, after it started or a module was turned on
/// or off.
pub(crate) fn refresh_module_commands(changed_views: &BTreeSet<&str>) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    crate::module_views::refresh_module_views(changed_views);
    let chrome = host.chrome();
    if state().with_untracked(|s| s.chrome != chrome) {
        let commands = resolve_commands(&chrome);
        state().update(|s| {
            s.chrome = chrome;
            s.commands = commands;
            let known: BTreeSet<&String> = s.commands.iter().map(|c| &c.reference).collect();
            s.running.retain(|reference, _| known.contains(reference));
        });
    }
}

/// Refreshes the chrome once the module host has started.
pub(crate) fn refresh_module_commands_once_modules_start() {
    let slot = module_host_slot();
    run_in_background(
        "reading modules' commands once they start",
        move || {
            slot.wait(factory_modules::HOST_START_LIMIT, &|| false)
                .is_ok()
        },
        |started| {
            if started == Ok(true) {
                refresh_module_commands(&BTreeSet::new());
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use factory_module_api::{
        ModuleId,
        commands::{CommandContribution, KeyShortcut},
    };

    use super::*;

    #[test]
    fn an_interrupted_command_cannot_clear_a_new_invocation_after_reactivation() {
        let mut state = CommandsState::default();
        let first = Arc::new(());
        let replacement = Arc::new(());
        state
            .running
            .insert("acme.deploy/sync".into(), replacement.clone());
        assert!(!state.finish("acme.deploy/sync", &first));
        assert!(state.finish("acme.deploy/sync", &replacement));
        assert!(state.running.is_empty());
    }

    fn chrome(id: &'static str, commands: &[(&'static str, Option<&str>)]) -> ModuleChrome {
        ModuleChrome {
            module_id: ModuleId::from_static(id),
            module_name: id.to_owned(),
            commands: commands
                .iter()
                .map(|(command, shortcut)| {
                    let mut command =
                        CommandContribution::new(CommandId::new(*command).unwrap(), *command);
                    if let Some(shortcut) = shortcut {
                        command = command.with_shortcut(KeyShortcut::parse(shortcut).unwrap());
                    }
                    command
                })
                .collect(),
            menu_items: Vec::new(),
            toolbar_items: Vec::new(),
            statusbar_items: Vec::new(),
            views: Vec::new(),
        }
    }

    #[test]
    fn every_builtin_shortcut_is_one_bruk_can_read() {
        for shortcut in BUILTIN_SHORTCUTS {
            assert!(keystroke(shortcut).is_some(), "{shortcut}");
        }
    }

    #[test]
    fn all_run_actions_win_against_module_aliases() {
        let mut keys = crate::run_page::COMMANDS
            .into_iter()
            .chain(crate::run_page::FOCUS_COMMANDS)
            .map(|c| c.shortcut)
            .collect::<Vec<_>>();
        keys.extend(["cmd+f", "cmd+enter", "cmd+.", "shift+cmd+.", "option+cmd+i"]);
        for key in keys {
            let resolved = resolve_commands(&[chrome("acme.run", &[("review", Some(key))])]);
            assert!(resolved[0].shortcut.is_none(), "{key}");
        }
    }

    #[test]
    fn module_shortcuts_never_take_bruks_or_an_earlier_modules() {
        let commands = resolve_commands(&[
            chrome(
                "acme.first",
                &[
                    ("palette", Some("mod+k")),
                    ("approve", Some("cmd+return")),
                    ("deploy", Some("mod+shift+u")),
                    ("plain", None),
                ],
            ),
            chrome(
                "acme.second",
                &[
                    ("deploy", Some("shift+mod+u")),
                    ("other", Some("ctrl+alt+d")),
                ],
            ),
        ]);
        let shortcuts: Vec<(&str, Option<&str>)> = commands
            .iter()
            .map(|command| {
                (
                    command.reference.as_str(),
                    command.shortcut.as_ref().map(KeyShortcut::as_str),
                )
            })
            .collect();
        assert_eq!(
            shortcuts,
            [
                ("acme.first/palette", None),
                ("acme.first/approve", None),
                ("acme.first/deploy", Some("shift+mod+u")),
                ("acme.first/plain", None),
                ("acme.second/deploy", None),
                ("acme.second/other", Some("ctrl+alt+d")),
            ]
        );
        assert_eq!(commands[2].shortcut_label().as_deref(), Some("⇧⌘U"));
    }

    #[test]
    fn the_palette_finds_commands_by_title_keywords_and_module() {
        let mut command = resolve_commands(&[chrome("acme.deploy", &[("sync", None)])]).remove(0);
        command.title = "Sync Deploy Status".to_owned();
        command.keywords = vec!["refresh".to_owned()];
        assert!(command.matches_query(""));
        assert!(command.matches_query("deploy status"));
        assert!(command.matches_query("refresh"));
        assert!(command.matches_query("acme.deploy"));
        assert!(!command.matches_query("rollback"));
    }
}
