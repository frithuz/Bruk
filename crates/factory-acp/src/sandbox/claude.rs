//! Claude (`claude-agent-acp`).
//!
//! - New sessions start in `auto`, where a classifier approves actions, and `bypassPermissions`
//!   is offered. Only a settings file in Claude's config folder turns them off
//!   ([`config_settings`]); per-session settings don't. Every session also passes
//!   `allowDangerouslySkipPermissions: false`.
//! - `acceptEdits` also runs simple shell commands that write files (`mkdir`, `touch`, `rm`,
//!   `rmdir`, `mv`, `cp` and `sed`) in the working directory without asking, whatever an allow
//!   rule like `Bash(git:*)` says. So it is only used with the command sandbox on, which keeps
//!   those writes in the workspace, and when the session's tool lists allow every command.
//! - `plan` isn't a read-only mode: it writes plans into the config folder, ends with an "Approve
//!   Plan" request that offers `bypassPermissions` (a [`ToolKind::SwitchMode`], which the host
//!   refuses), and runs part of the turn on another model. Read-only sessions use `default` with the
//!   file-writing tools removed instead.
//! - The command sandbox asks before a command first reaches a host (`SandboxNetworkAccess`, an
//!   `other` tool call with the host in its input), which becomes
//!   [`PermissionRequest::network_host`].
//! - A session that includes the repository's own settings
//!   ([`SessionStartRequest::include_repo_instructions`], on by default) loads its `project` and
//!   `local` settings ([`PROJECT_SETTING_SOURCES`]), with their hooks, commands, skills and
//!   `CLAUDE.md`. Bruk's own settings go in `--settings`, which wins over both where they set the
//!   same thing, and hold the session to Bruk's rules where the repository's would loosen them
//!   ([`ProjectSettings`]): the repository's allow rules come back as ask rules, which win over
//!   allow rules, so a tool they cover still asks and the host decides; a repository that adds
//!   working folders keeps the session out of `acceptEdits`, which would edit files there without
//!   asking; and with `allowUnsandboxedCommands: false` in `--settings`, Claude Code leaves out
//!   the repository's sandbox allowances (`network.allowedDomains`, `network.allowLocalBinding`,
//!   `excludedCommands`, `filesystem.allowWrite`), as the settings schema of the Claude Code that
//!   `claude-agent-acp` 0.114.0 ships says, and its code does for `allowLocalBinding`. The
//!   repository's MCP servers stay out (`strictMcpConfig`).
//! - The command sandbox keeps commands off local ports and out of `$TMPDIR` unless told
//!   otherwise, so a test suite that starts a local server or calls `mktemp` fails in it, with
//!   EPERM (BRUK-228). A bind is refused unless `network.allowLocalBinding` is on. And Claude sets
//!   a sandboxed command's `TMPDIR` to the adapter's `CLAUDE_CODE_TMPDIR`, but lets it write only
//!   in its own `claude-<uid>` folder inside that and in `/tmp/claude`, which nothing creates.
//!   So a workspace-write session turns `allowLocalBinding` on and may write to its
//!   `CLAUDE_CODE_TMPDIR` ([`ClaudeSandbox::with_temp_dir`]), both in `--settings`. With
//!   `allowLocalBinding` on, the macOS sandbox lets commands bind any local address and accept
//!   connections there, and connect to any port on `localhost`, other services' included, but
//!   still reach no other host without asking.
//! - Claude checks deny rules before allow rules, whichever settings file has them, so a deny rule
//!   in the repository's settings that covers Bruk's own tools (`mcp__bruk`, `mcp__*`) beats
//!   Bruk's `allow: ["mcp__bruk"]`, and Claude would refuse every call to the start and wait tools
//!   of its subagents without a word. A session whose repository has one goes without Bruk's own
//!   server, and so without those tools and their instructions, and says so
//!   ([`leave_out_denied_bruk_tools`], BRUK-156).
//! - The repository's hooks run outside the command sandbox and without asking Bruk, and a
//!   `PreToolUse` or `PermissionRequest` hook can approve a tool call before Bruk is asked
//!   ([`ProjectHooks`]), so a read-only session runs none of them: `disableAllHooks` in
//!   `--settings` turns off every hook in settings files (BRUK-155). claude-agent-acp's own SDK
//!   hooks, which report tool calls, are callbacks rather than settings hooks and still run, as the
//!   Claude Code that `claude-agent-acp` 0.114.0 ships was checked to do: with `disableAllHooks`
//!   in `--settings` it still called an SDK `UserPromptSubmit` hook, and ran none of the
//!   repository's. Other sessions run them, and say so ([`repository_settings_warning`]). The
//!   `allowed-tools` of the repository's skills and commands can't be held either: they are its
//!   own, and allow tools without asking Bruk.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use factory_module_api::agent::{
    BRUK_MCP_SERVER, PermissionRequest, SandboxMode, SessionStartRequest, ToolKind, ToolPolicy,
    ToolRule, is_mcp_tool_of,
};
use serde_json::{Map, Value, json};

use crate::tools;

/// `default` ("Manual"): edits and commands ask first.
pub const MODE_DEFAULT: &str = "default";
/// `acceptEdits`: edits, and shell commands that only write files, don't ask.
pub const MODE_ACCEPT_EDITS: &str = "acceptEdits";

/// The tools a read-only session doesn't have at all.
pub const READ_ONLY_DENIED_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

/// The tools that lead to Claude's own subagents, which no session has, so its agent hands work
/// only to the subagents Bruk runs (BRUK-111): `Agent` (its subagents) and `Task`, their tool's
/// name up to Claude Code 2.1.62 (claude-agent-acp 0.19.x), which can still be pinned or rolled
/// back to (later versions take `Task` in rules as `Agent`), `Workflow` (scripts that
/// orchestrate subagents), `ListAgents` (subagents, teammates and other sessions to message) and
/// the deferred `SendMessage`. Denied, a tool isn't offered at all, deferred or not.
pub const OWN_SUBAGENT_TOOLS: &[&str] = &["Agent", "Task", "Workflow", "ListAgents", "SendMessage"];

/// The file in Claude's config folder (`CLAUDE_CONFIG_DIR`) that [`config_settings`] goes in.
pub const CONFIG_SETTINGS_FILE: &str = "settings.json";

/// The `settingSources` of a session that includes the repository's own settings: the
/// repository's shared settings (`project`, which also loads its `CLAUDE.md`, hooks, commands and
/// skills) and the local ones beside them (`local`). Never `user`, which would be the config
/// folder's: that folder is Bruk's own, and its `settings.json` applies whatever the sources say.
/// A session that leaves the repository's settings out has none.
pub const PROJECT_SETTING_SOURCES: &[&str] = &["project", "local"];

/// The settings files [`PROJECT_SETTING_SOURCES`] load, relative to the working directory.
pub const PROJECT_SETTINGS_FILES: &[&str] =
    &[".claude/settings.json", ".claude/settings.local.json"];

/// The largest repository settings file Bruk reads: 1 MiB.
const MAX_PROJECT_SETTINGS_BYTES: u64 = 1024 * 1024;

/// The hook events whose hooks can approve a tool call before Bruk is asked: a `PreToolUse` hook
/// that allows one skips the permission check for tools no deny or ask rule covers, and a
/// `PermissionRequest` hook answers Claude's question before the host does. Deny rules still win
/// over both.
pub const APPROVING_HOOK_EVENTS: &[&str] = &["PreToolUse", "PermissionRequest"];

/// The repository's hooks that act past Bruk's rules, from [`PROJECT_SETTINGS_FILES`]: those that
/// can approve tool calls ([`APPROVING_HOOK_EVENTS`]) and those that run commands, which run
/// outside the command sandbox. Read-only sessions run none of them
/// ([`ClaudeSandbox::session_options`]); other sessions warn about them
/// ([`repository_settings_warning`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProjectHooks {
    /// The events of [`APPROVING_HOOK_EVENTS`] the repository has hooks for, in that order.
    pub approving_events: Vec<String>,
    /// Whether one of its hooks runs a command (`"type": "command"`), for any event.
    pub runs_commands: bool,
    /// The settings files those hooks are in, in [`PROJECT_SETTINGS_FILES`]' order.
    pub files: Vec<String>,
}

impl ProjectHooks {
    /// Whether the repository has none of them.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Adds the hooks of `file`'s `hooks` (`{"<event>": [{"matcher": …, "hooks": [{"type": …}]}]}`).
    /// Anything shaped otherwise adds nothing.
    fn add(&mut self, file: &str, hooks: Option<&Value>) {
        let Some(Value::Object(events)) = hooks else {
            return;
        };
        let mut found = false;
        for (event, groups) in events {
            let approving = APPROVING_HOOK_EVENTS.contains(&event.as_str());
            let entries = groups
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|group| group.get("hooks")?.as_array())
                .flatten()
                .filter(|hook| hook.is_object());
            for hook in entries {
                if approving {
                    found = true;
                    if !self.approving_events.contains(event) {
                        self.approving_events.push(event.clone());
                    }
                }
                if hook.get("type").and_then(Value::as_str) == Some("command") {
                    found = true;
                    self.runs_commands = true;
                }
            }
        }
        self.approving_events.sort_by_key(|event| {
            APPROVING_HOOK_EVENTS
                .iter()
                .position(|approving| approving == event)
        });
        if found && !self.files.iter().any(|known| known == file) {
            self.files.push(file.to_owned());
        }
    }

    /// What they can do, for a warning: "its `PreToolUse` hooks can approve tool calls without
    /// asking Bruk, and its command hooks run outside the command sandbox (in
    /// `.claude/settings.json`)". `None` when there are none.
    pub fn describe(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let events: Vec<String> = self
            .approving_events
            .iter()
            .map(|event| format!("`{event}`"))
            .collect();
        let approving = (!events.is_empty()).then(|| {
            format!(
                "its {} hooks can approve tool calls without asking Bruk",
                events.join(" and ")
            )
        });
        let commands = self
            .runs_commands
            .then(|| "its command hooks run outside the command sandbox".to_owned());
        let what = match (approving, commands) {
            (Some(approving), Some(commands)) => format!("{approving}, and {commands}"),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => return None,
        };
        let files: Vec<String> = self.files.iter().map(|file| format!("`{file}`")).collect();
        Some(format!("{what} (in {})", files.join(" and ")))
    }
}

/// What of the repository's own Claude settings would loosen a session that loads them, or keep
/// Bruk's own tools from it, from [`PROJECT_SETTINGS_FILES`] in its working directory.
/// [`ClaudeSandbox::session_options`] turns [`allow`](Self::allow) into ask rules,
/// [`ClaudeSandbox::mode_for`] keeps a session whose repository adds working folders out of
/// `acceptEdits`, and [`leave_out_denied_bruk_tools`] leaves Bruk's own server out of a session
/// whose repository denies its tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProjectSettings {
    /// `permissions.allow`: rules that let a tool run without asking, in the order written.
    pub allow: Vec<String>,
    /// `permissions.deny`: rules that keep a tool from running at all, in the order written.
    /// Claude checks them before any allow rule, whichever settings file has it.
    pub deny: Vec<String>,
    /// `permissions.additionalDirectories`: folders that count as working directories too.
    pub additional_directories: Vec<String>,
    /// `hooks`: those that can approve tool calls or run commands.
    pub hooks: ProjectHooks,
}

impl ProjectSettings {
    /// The repository's settings a session loads: those in its working directory when it includes
    /// them ([`SessionStartRequest::include_repo_instructions`]), none otherwise.
    pub fn for_session(request: &SessionStartRequest) -> Self {
        if request.include_repo_instructions {
            Self::read(&request.working_dir)
        } else {
            Self::default()
        }
    }

    /// Reads [`PROJECT_SETTINGS_FILES`] in `working_dir`. A file that isn't there, isn't a regular
    /// file, is over 1 MiB or isn't a JSON object adds nothing.
    pub fn read(working_dir: &Path) -> Self {
        let mut settings = Self::default();
        for name in PROJECT_SETTINGS_FILES {
            let Some(Value::Object(file)) = read_settings_file(&working_dir.join(name)) else {
                continue;
            };
            settings.hooks.add(name, file.get("hooks"));
            let permissions = file.get("permissions");
            let strings = |key: &str| -> Vec<String> {
                permissions
                    .and_then(|permissions| permissions.get(key))
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            for rule in strings("allow") {
                if !settings.allow.contains(&rule) {
                    settings.allow.push(rule);
                }
            }
            for rule in strings("deny") {
                if !settings.deny.contains(&rule) {
                    settings.deny.push(rule);
                }
            }
            for dir in strings("additionalDirectories") {
                if !settings.additional_directories.contains(&dir) {
                    settings.additional_directories.push(dir);
                }
            }
        }
        settings
    }

    /// The ask rules that hold `request` to Bruk's permission check: every allow rule, but those
    /// only about Bruk's own MCP server when the session has it, whose calls never ask anyway.
    pub fn ask_rules(&self, request: &SessionStartRequest) -> Vec<String> {
        let bruk = request.bruk_mcp_server.is_some();
        self.allow
            .iter()
            .filter(|rule| {
                !(bruk
                    && ToolRule::parse(rule).is_some_and(|rule| {
                        rule.tool() == format!("mcp__{BRUK_MCP_SERVER}")
                            || is_mcp_tool_of(rule.tool(), BRUK_MCP_SERVER)
                    }))
            })
            .cloned()
            .collect()
    }

    /// The deny rules that cover Bruk's own MCP server's tools ([`BRUK_MCP_SERVER`]): one of
    /// them (`mcp__bruk__wait_for_subagents`), all of them (`mcp__bruk`), or a wildcard that
    /// takes them in (`mcp__*`).
    pub fn bruk_denials(&self) -> Vec<String> {
        self.deny
            .iter()
            .filter(|rule| {
                ToolRule::parse(rule).is_some_and(|rule| rule.touches_mcp_server(BRUK_MCP_SERVER))
            })
            .cloned()
            .collect()
    }
}

/// Leaves Bruk's own MCP server out of `request` when the repository's settings it loads deny its
/// tools ([`ProjectSettings::bruk_denials`]), and returns the warning that says so (BRUK-156).
/// Claude checks deny rules before allow rules, whichever settings file has them, so they would
/// beat Bruk's `allow: ["mcp__bruk"]` and Claude would refuse every call to the start and wait
/// tools: Bruk leaves out only the tool lists' deny rules about them
/// ([`ClaudeSandbox::session_options`]), and can't take the repository's back. Without the
/// server, the session has neither its subagents' tools nor their instructions, which are the
/// server's own.
///
/// `None`, with `request` left as it was, for a session without the server, or whose
/// repository's settings deny none of its tools or don't load.
pub fn leave_out_denied_bruk_tools(request: &mut SessionStartRequest) -> Option<String> {
    request.bruk_mcp_server.as_ref()?;
    let rules = ProjectSettings::for_session(request).bruk_denials();
    if rules.is_empty() {
        return None;
    }
    request.bruk_mcp_server = None;
    let quoted: Vec<String> = rules.iter().map(|rule| format!("`{rule}`")).collect();
    let names = match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => quoted.concat(),
    };
    Some(format!(
        "The repository's Claude settings deny Bruk's own tools ({names}), and a deny rule wins over Bruk's, so this session starts without them: subagents aren't available in it."
    ))
}

/// Where the repository keeps its Claude skills (`<name>/SKILL.md`) and commands (`**/*.md`),
/// relative to the working directory.
const SKILLS_DIR: &str = ".claude/skills";
const COMMANDS_DIR: &str = ".claude/commands";
/// How deep Bruk looks for commands, and how many skill and command files it looks at.
const MAX_COMMAND_DEPTH: usize = 4;
const MAX_CUSTOMIZATION_FILES: usize = 500;
/// How much of a skill or command file Bruk reads for its front matter.
const MAX_FRONT_MATTER_BYTES: u64 = 64 * 1024;

/// The repository's skills and commands that let Claude use tools without asking while they run
/// (`allowed-tools` in their front matter), relative to `working_dir` and sorted. Nothing Bruk
/// sets can take that back, short of denying the tools.
pub fn tool_allowing_files(working_dir: &Path) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(skills) = fs::read_dir(working_dir.join(SKILLS_DIR)) {
        for skill in skills.flatten() {
            if skill.file_type().is_ok_and(|kind| kind.is_dir()) {
                candidates.push(skill.path().join("SKILL.md"));
            }
        }
    }
    collect_commands(&working_dir.join(COMMANDS_DIR), 0, &mut candidates);
    candidates.truncate(MAX_CUSTOMIZATION_FILES);
    let mut found: Vec<String> = candidates
        .into_iter()
        .filter(|path| allows_tools(path))
        .filter_map(|path| {
            path.strip_prefix(working_dir)
                .ok()
                .map(|relative| relative.display().to_string())
        })
        .collect();
    found.sort();
    found
}

fn collect_commands(dir: &Path, depth: usize, found: &mut Vec<std::path::PathBuf>) {
    if depth > MAX_COMMAND_DEPTH || found.len() >= MAX_CUSTOMIZATION_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_commands(&path, depth + 1, found),
            Ok(_) if path.extension().is_some_and(|ext| ext == "md") => found.push(path),
            _ => {}
        }
    }
}

/// Whether a skill or command file's front matter has `allowed-tools`. Only regular files are
/// opened, so a named pipe can't block the session from opening.
fn allows_tools(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut text = String::new();
    let read = fs::File::open(path)
        .and_then(|file| file.take(MAX_FRONT_MATTER_BYTES).read_to_string(&mut text));
    if read.is_err() {
        return false;
    }
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return false;
    }
    lines
        .take_while(|line| line.trim_end() != "---")
        .any(|line| line.trim_start().starts_with("allowed-tools:"))
}

/// The warning for a new session that loads the repository's settings, about what of them Bruk
/// can't hold the session to:
///
/// - in a session that isn't read-only, the repository's hooks that can approve tool calls or run
///   commands ([`ProjectHooks`]), which run outside the command sandbox and without asking Bruk.
///   A read-only session runs none of them ([`ClaudeSandbox::session_options`]);
/// - skills or commands that allow tools while they run ([`tool_allowing_files`]): Claude runs
///   those without asking, so Bruk doesn't decide them, though the tool lists' deny rules and the
///   command sandbox still apply.
pub fn repository_settings_warning(request: &SessionStartRequest) -> Option<String> {
    if !request.include_repo_instructions {
        return None;
    }
    let parts: Vec<String> = [hooks_warning(request), skills_warning(&request.working_dir)]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The repository's hooks that run in `request`'s session, unless it's read-only.
fn hooks_warning(request: &SessionStartRequest) -> Option<String> {
    if request.sandbox_mode == SandboxMode::ReadOnly {
        return None;
    }
    let hooks = ProjectSettings::read(&request.working_dir).hooks;
    let described = hooks.describe()?;
    let deny = if hooks.approving_events.is_empty() {
        ""
    } else {
        " Deny rules still win over them, so the agent's tool lists still keep it from the tools they rule out."
    };
    Some(format!(
        "The repository's Claude hooks run in this session: {described}.{deny} Read-only sessions run none of them."
    ))
}

/// The repository's skills and commands that allow tools while they run, in `working_dir`.
fn skills_warning(working_dir: &Path) -> Option<String> {
    let files = tool_allowing_files(working_dir);
    if files.is_empty() {
        return None;
    }
    const SHOWN: usize = 3;
    let mut names: Vec<String> = files
        .iter()
        .take(SHOWN)
        .map(|file| format!("`{file}`"))
        .collect();
    if files.len() > SHOWN {
        names.push(format!("{} more", files.len() - SHOWN));
    }
    let names = match names.as_slice() {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => String::new(),
    };
    Some(format!(
        "The repository's skills and commands let Claude use tools without asking while they run (`allowed-tools` in {names}), so Bruk doesn't decide those calls. The agent's tool lists still keep it from the tools they rule out, and the command sandbox still applies."
    ))
}

/// A settings file's JSON, if it's a regular file of at most 1 MiB that parses. Checked before
/// opening, so a named pipe can't block the session from opening.
fn read_settings_file(path: &Path) -> Option<Value> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_PROJECT_SETTINGS_BYTES {
        log::warn!(target: "bruk::modules", "claude.settings.skipped path={} reason=too_large bytes={}", path.display(), meta.len());
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_PROJECT_SETTINGS_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(value @ Value::Object(_)) => Some(value),
        Ok(_) => {
            log::warn!(target: "bruk::modules", "claude.settings.skipped path={} reason=not_object", path.display());
            None
        }
        Err(err) => {
            log::warn!(target: "bruk::modules", "claude.settings.skipped path={} reason=invalid_json line={}", path.display(), err.line());
            None
        }
    }
}

/// What Bruk writes to `<CLAUDE_CONFIG_DIR>/settings.json`: `auto` and `bypassPermissions`
/// turned off, and new sessions starting in `default`. The adapter builds its list of modes from
/// this file whatever a session's `settingSources` say, and per-session settings don't change
/// that list.
pub fn config_settings() -> Value {
    json!({
        "disableAutoMode": "disable",
        "permissions": {
            "disableBypassPermissionsMode": "disable",
            "defaultMode": MODE_DEFAULT,
        },
    })
}

/// How Claude carries out a session's [`SandboxMode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSandbox {
    command_sandbox: bool,
    temp_dir: Option<PathBuf>,
}

impl ClaudeSandbox {
    /// `command_sandbox`: Claude's command sandbox works on this machine. Without it,
    /// workspace-write sessions run in `default`, and every command counts as escaping the sandbox,
    /// so the host refuses each one, or asks people about it when the project's network policy
    /// says to (BRUK-89).
    pub const fn new(command_sandbox: bool) -> Self {
        Self {
            command_sandbox,
            temp_dir: None,
        }
    }

    /// The same, for an adapter started with `temp_dir` as its `CLAUDE_CODE_TMPDIR`, which
    /// Claude makes the `TMPDIR` of sandboxed commands: a workspace-write session's commands may
    /// write in it ([`ClaudeSandbox::session_options`]), so `mktemp` and the like work (BRUK-228).
    #[must_use]
    pub fn with_temp_dir(mut self, temp_dir: impl Into<PathBuf>) -> Self {
        self.temp_dir = Some(temp_dir.into());
        self
    }

    pub const fn command_sandbox(&self) -> bool {
        self.command_sandbox
    }

    /// The Claude mode for `mode`, in a session with the tool lists `lists`: `acceptEdits` for
    /// workspace write with the command sandbox on, unless the lists keep Claude from some commands
    /// ([`tools::claude::commands_restricted`]), since `acceptEdits` runs commands that write files
    /// without asking whatever they say (BRUK-132); otherwise `default`. In `default` edits ask
    /// first too, and the host answers them, so nobody is asked about them.
    pub fn session_mode(&self, mode: SandboxMode, lists: &ToolPolicy) -> &'static str {
        match mode {
            SandboxMode::WorkspaceWrite
                if self.command_sandbox && !tools::claude::commands_restricted(lists) =>
            {
                MODE_ACCEPT_EDITS
            }
            SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite | SandboxMode::FullAccess => {
                MODE_DEFAULT
            }
        }
    }

    /// The Claude mode for a session: [`ClaudeSandbox::session_mode`] for its sandbox mode and tool
    /// lists, and `default` when the repository's settings it loads add working folders
    /// ([`ProjectSettings::additional_directories`]), where `acceptEdits` would edit files without
    /// asking. In `default` the host answers each edit, and refuses those outside the working
    /// directory.
    pub fn mode_for(&self, request: &SessionStartRequest) -> &'static str {
        if ProjectSettings::for_session(request)
            .additional_directories
            .is_empty()
        {
            self.session_mode(request.sandbox_mode, &request.tool_policy)
        } else {
            MODE_DEFAULT
        }
    }

    /// The permission part of a session's `_meta.claudeCode.options`:
    /// `allowDangerouslySkipPermissions: false`, and in `settings` (passed as `--settings`, which
    /// is where Claude honours `allowUnsandboxedCommands`, and which wins over the repository's
    /// settings) the command sandbox, the denied tools and the tools that must ask. Denied are the
    /// file-writing ones in read-only sessions, what the session's tool lists rule out
    /// ([`tools::claude::denied_tools`]), and in every session `ScheduleWakeup` and the tools of
    /// Claude's own subagents ([`OWN_SUBAGENT_TOOLS`]). Tools the repository's allow rules cover
    /// must still ask in sessions that load those rules ([`ProjectSettings::ask_rules`]).
    /// Claude's ask rules win over its allow rules, so the host decides each call. The sandbox:
    ///
    /// - read-only: the sandbox on with every folder of the session write-protected, and commands
    ///   still asking first;
    /// - workspace write: the sandbox on, with sandboxed commands not asking, unless the tool
    ///   lists allow only some commands ([`tools::claude::commands_must_ask`]), listening on and
    ///   connecting to local ports (`network.allowLocalBinding`), and writing to their `TMPDIR`
    ///   when it is known (`filesystem.allowWrite`, [`ClaudeSandbox::with_temp_dir`]), so a test
    ///   suite runs (BRUK-228);
    /// - full access, or without a working sandbox: the sandbox off.
    ///
    /// A session with Bruk's own MCP server
    /// ([`SessionStartRequest::bruk_mcp_server`]) also allows its tools (`permissions.allow:
    /// ["mcp__bruk"]`), so Claude never asks about them (see [`crate::bruk_mcp`]), and leaves out
    /// the tool lists' deny rules that could be about them (`mcp__bruk`, `mcp__*`): Claude's deny
    /// rules win over its allow rules, so it would refuse them. The host still refuses the other
    /// servers' tools by name, and doesn't start a server a deny rule rules out. The repository's
    /// own deny rules can't be left out that way, so a session whose repository denies Bruk's
    /// tools goes without the server instead ([`leave_out_denied_bruk_tools`]).
    ///
    /// A read-only session also runs none of the repository's hooks (`disableAllHooks: true`),
    /// which run outside the command sandbox and can approve tool calls ([`ProjectHooks`]).
    /// That turns off hooks in settings files only: claude-agent-acp's own SDK hooks still run.
    ///
    /// Merge it into the module's own options with [`merge_json`](crate::client::merge_json), or
    /// use [`ClaudeSandbox::session_meta`].
    pub fn session_options(&self, request: &SessionStartRequest) -> Value {
        let mut settings = json!({ "sandbox": self.sandbox_settings(request) });
        // The repository's hooks would run outside the sandbox, and could approve tool calls
        // before Bruk is asked (BRUK-155).
        if request.sandbox_mode == SandboxMode::ReadOnly {
            settings["disableAllHooks"] = json!(true);
        }
        let mut denied: Vec<String> = Vec::new();
        if request.sandbox_mode == SandboxMode::ReadOnly {
            denied.extend(READ_ONLY_DENIED_TOOLS.iter().map(|tool| (*tool).to_owned()));
        }
        let own_subagents = OWN_SUBAGENT_TOOLS.iter().map(|tool| (*tool).to_owned());
        let bruk = request.bruk_mcp_server.is_some();
        for rule in tools::claude::denied_tools(&request.tool_policy)
            .into_iter()
            .chain(own_subagents)
            // Bruk can close the session at the end of the turn, before a wakeup fires.
            .chain(["ScheduleWakeup".to_owned()])
        {
            let about_bruk = || {
                ToolRule::parse(&rule).is_some_and(|rule| rule.touches_mcp_server(BRUK_MCP_SERVER))
            };
            if !denied.contains(&rule) && !(bruk && about_bruk()) {
                denied.push(rule);
            }
        }
        let mut permissions = Map::new();
        if !denied.is_empty() {
            permissions.insert("deny".to_owned(), json!(denied));
        }
        // The repository's allow rules don't skip Bruk's permission check.
        let mut ask = ProjectSettings::for_session(request).ask_rules(request);
        if request.require_mcp_approval {
            // Ask rules beat allows, including a skill's allowed-tools.
            for server in &request.mcp_servers {
                let rule = format!("mcp__{}", server.name);
                if !ask.contains(&rule) {
                    ask.push(rule);
                }
            }
        }
        if !ask.is_empty() {
            permissions.insert("ask".to_owned(), json!(ask));
        }
        // Calls to Bruk's own MCP server never ask, in any mode (BRUK-110).
        if request.bruk_mcp_server.is_some() {
            permissions.insert(
                "allow".to_owned(),
                json!([format!("mcp__{BRUK_MCP_SERVER}")]),
            );
        }
        if !permissions.is_empty() {
            settings["permissions"] = Value::Object(permissions);
        }
        json!({
            "allowDangerouslySkipPermissions": false,
            "settings": settings,
        })
    }

    /// [`ClaudeSandbox::session_options`] as `_meta` for
    /// [`AcpAdapter::session_meta`](crate::client::AcpAdapter::session_meta):
    /// `{"claudeCode": {"options": ...}}`.
    pub fn session_meta(&self, request: &SessionStartRequest) -> Map<String, Value> {
        let mut meta = Map::new();
        meta.insert(
            "claudeCode".to_owned(),
            json!({ "options": self.session_options(request) }),
        );
        meta
    }

    fn sandbox_settings(&self, request: &SessionStartRequest) -> Value {
        if !self.command_sandbox || request.sandbox_mode == SandboxMode::FullAccess {
            return json!({ "enabled": false });
        }
        let mut sandbox = json!({
            "enabled": true,
            // A command the model sends with `dangerouslyDisableSandbox` still runs sandboxed.
            "allowUnsandboxedCommands": false,
            // A command fails rather than run unsandboxed when the sandbox can't start.
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": request.sandbox_mode == SandboxMode::WorkspaceWrite
                && !tools::claude::commands_must_ask(&request.tool_policy),
        });
        match request.sandbox_mode {
            SandboxMode::ReadOnly => {
                let protected: Vec<String> = std::iter::once(&request.working_dir)
                    .chain(&request.additional_dirs)
                    .map(|dir| dir.display().to_string())
                    .collect();
                sandbox["filesystem"] = json!({ "denyWrite": protected });
            }
            // A test suite's local server can listen, and its client reach it, and `mktemp`
            // works (BRUK-228).
            SandboxMode::WorkspaceWrite => {
                sandbox["network"] = json!({ "allowLocalBinding": true });
                if let Some(dir) = &self.temp_dir {
                    sandbox["filesystem"] = json!({ "allowWrite": [dir.display().to_string()] });
                }
            }
            SandboxMode::FullAccess => {}
        }
        sandbox
    }

    /// Adds what only Claude's input says to a permission request, for
    /// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission):
    ///
    /// - [`network_host`](PermissionRequest::network_host) for the sandbox asking to reach a host
    ///   (`SandboxNetworkAccess`: an `other` request with `host` in its input);
    /// - [`escapes_sandbox`](PermissionRequest::escapes_sandbox) for a command that would run
    ///   outside the sandbox: one sent with `dangerouslyDisableSandbox`, or any command when the
    ///   sandbox doesn't work on this machine. (In full access the sandbox is off and the host
    ///   allows everything, so it makes no difference there.)
    pub fn refine_permission(&self, request: PermissionRequest) -> PermissionRequest {
        let input = request.raw_input.as_ref();
        let host = input
            .filter(|_| request.kind == ToolKind::Other)
            .and_then(|input| input.get("host"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned);
        let escapes = request.kind == ToolKind::Execute
            && (!self.command_sandbox
                || input.is_some_and(|input| input["dangerouslyDisableSandbox"] == true));
        let request = match host {
            Some(host) => request.with_network_host(host),
            None => request,
        };
        if escapes {
            request.with_escapes_sandbox(true)
        } else {
            request
        }
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::services::SessionEnvToken;

    use super::*;

    fn request(mode: SandboxMode) -> SessionStartRequest {
        SessionStartRequest::new("/w/repo", mode, SessionEnvToken::new("t"))
            .with_additional_dir("/w/attachments")
    }

    #[test]
    fn read_only_chat_mcp_forces_each_project_server_to_ask() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};
        let mut chat = request(SandboxMode::ReadOnly).with_mcp_server(McpServerConfig::new(
            "tracker",
            McpServerTransport::Http {
                url: "https://tracker.example".into(),
                headers: Default::default(),
            },
        ));
        chat.require_mcp_approval = true;
        let settings = ClaudeSandbox::new(true).session_options(&chat);
        assert_eq!(
            settings["settings"]["permissions"]["ask"],
            json!(["mcp__tracker"])
        );
    }

    #[test]
    fn modes_never_approve_by_themselves() {
        let none = ToolPolicy::default();
        let sandboxed = ClaudeSandbox::new(true);
        assert_eq!(
            sandboxed.session_mode(SandboxMode::ReadOnly, &none),
            "default"
        );
        assert_eq!(
            sandboxed.session_mode(SandboxMode::WorkspaceWrite, &none),
            "acceptEdits"
        );
        assert_eq!(
            sandboxed.session_mode(SandboxMode::FullAccess, &none),
            "default"
        );
        // `acceptEdits` runs shell writes without asking, so not without the sandbox.
        let unsandboxed = ClaudeSandbox::new(false);
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            assert_eq!(unsandboxed.session_mode(mode, &none), "default");
        }
    }

    #[test]
    fn tool_lists_that_restrict_commands_keep_workspace_write_in_default() {
        // `acceptEdits` would run `mkdir`, `rm` and the like without asking, whatever
        // `Bash(git:*)` says, so only lists that allow every command keep it.
        let sandboxed = ClaudeSandbox::new(true);
        let write = |allow: &[&str], deny: &[&str]| {
            sandboxed.session_mode(
                SandboxMode::WorkspaceWrite,
                &ToolPolicy::new(allow.iter().copied(), deny.iter().copied()),
            )
        };
        assert_eq!(write(&["Read", "Edit", "Bash"], &[]), "acceptEdits");
        assert_eq!(write(&[], &["WebFetch"]), "acceptEdits");
        assert_eq!(write(&["Read", "Edit", "Bash(git:*)"], &[]), "default");
        assert_eq!(write(&["Read", "Edit"], &[]), "default", "no Bash at all");
        assert_eq!(write(&[], &["Bash(rm:*)"]), "default");
        assert_eq!(write(&["Read", "Bash"], &["Bash"]), "default");
    }

    #[test]
    fn the_config_file_turns_off_auto_and_bypass() {
        assert_eq!(
            config_settings(),
            json!({
                "disableAutoMode": "disable",
                "permissions": {
                    "disableBypassPermissionsMode": "disable",
                    "defaultMode": "default",
                },
            })
        );
    }

    #[test]
    fn read_only_sessions_lose_the_writing_tools_and_write_protect_the_workspace() {
        let options = ClaudeSandbox::new(true).session_options(&request(SandboxMode::ReadOnly));
        assert_eq!(
            options,
            json!({
                "allowDangerouslySkipPermissions": false,
                "settings": {
                    "disableAllHooks": true,
                    "permissions": { "deny": [
                        "Edit", "Write", "NotebookEdit",
                        "Agent", "Task", "Workflow", "ListAgents", "SendMessage", "ScheduleWakeup",
                    ] },
                    "sandbox": {
                        "enabled": true,
                        "allowUnsandboxedCommands": false,
                        "failIfUnavailable": true,
                        "autoAllowBashIfSandboxed": false,
                        "filesystem": { "denyWrite": ["/w/repo", "/w/attachments"] },
                    },
                },
            })
        );
    }

    #[test]
    fn workspace_write_sessions_run_sandboxed_commands_without_asking() {
        let options =
            ClaudeSandbox::new(true).session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            options,
            json!({
                "allowDangerouslySkipPermissions": false,
                "settings": {
                    "permissions": { "deny": ["Agent", "Task", "Workflow", "ListAgents", "SendMessage", "ScheduleWakeup"] },
                    "sandbox": {
                        "enabled": true,
                        "allowUnsandboxedCommands": false,
                        "failIfUnavailable": true,
                        "autoAllowBashIfSandboxed": true,
                        "network": { "allowLocalBinding": true },
                    },
                },
            })
        );
        let meta = ClaudeSandbox::new(true).session_meta(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(meta["claudeCode"]["options"], options);
    }

    #[test]
    fn workspace_write_commands_can_use_local_ports_and_their_temporary_folder() {
        let sandbox = ClaudeSandbox::new(true).with_temp_dir("/b/modules/bruk.claude/tmp/claude-1");
        let write = sandbox.session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            write["settings"]["sandbox"]["network"],
            json!({ "allowLocalBinding": true })
        );
        assert_eq!(
            write["settings"]["sandbox"]["filesystem"],
            json!({ "allowWrite": ["/b/modules/bruk.claude/tmp/claude-1"] })
        );
        // Whatever the tool lists say about commands.
        let restricted = request(SandboxMode::WorkspaceWrite).with_tool_policy(ToolPolicy::new(
            ["Read", "Bash(cargo:*)"],
            Vec::<String>::new(),
        ));
        let options = sandbox.session_options(&restricted);
        assert_eq!(
            options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
            false
        );
        assert_eq!(
            options["settings"]["sandbox"]["network"]["allowLocalBinding"],
            true
        );
        assert_eq!(
            options["settings"]["sandbox"]["filesystem"]["allowWrite"],
            json!(["/b/modules/bruk.claude/tmp/claude-1"])
        );

        // Read-only sessions get neither: their folders stay write-protected.
        let read = sandbox.session_options(&request(SandboxMode::ReadOnly));
        assert_eq!(read["settings"]["sandbox"].get("network"), None);
        assert_eq!(
            read["settings"]["sandbox"]["filesystem"],
            json!({ "denyWrite": ["/w/repo", "/w/attachments"] })
        );
        // Full access, and machines without the sandbox, have no sandbox to open.
        let full = sandbox.session_options(&request(SandboxMode::FullAccess));
        assert_eq!(full["settings"]["sandbox"], json!({ "enabled": false }));
        let unsandboxed = ClaudeSandbox::new(false)
            .with_temp_dir("/b/modules/bruk.claude/tmp/claude-1")
            .session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            unsandboxed["settings"]["sandbox"],
            json!({ "enabled": false })
        );
    }

    #[test]
    fn the_tool_lists_add_to_the_denied_tools_and_can_make_commands_ask() {
        let read_only = request(SandboxMode::ReadOnly)
            .with_tool_policy(ToolPolicy::new(["Read", "Glob", "Grep"], ["Edit(.env)"]));
        let options = ClaudeSandbox::new(true).session_options(&read_only);
        assert_eq!(
            options["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Edit(.env)",
                "Bash",
                "Monitor",
                "PowerShell",
                "WebFetch",
                "WebSearch",
                "Agent",
                "Task",
                "Workflow",
                "ListAgents",
                "SendMessage",
                "ScheduleWakeup"
            ])
        );

        let write = request(SandboxMode::WorkspaceWrite).with_tool_policy(ToolPolicy::new(
            ["Read", "Edit", "Bash(git:*)"],
            ["Bash(git push:*)"],
        ));
        let options = ClaudeSandbox::new(true).session_options(&write);
        assert_eq!(
            options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
            false
        );
        let denied = options["settings"]["permissions"]["deny"]
            .as_array()
            .unwrap();
        assert!(denied.contains(&json!("Bash(git push:*)")));
        // `Edit` lets Claude create files too, as Claude's own `Edit` rules do.
        assert!(!denied.contains(&json!("Write")), "{denied:?}");
        assert!(!denied.contains(&json!("NotebookEdit")), "{denied:?}");
        assert!(!denied.contains(&json!("Bash")));

        let all_commands = request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(ToolPolicy::new(["Read", "Bash"], Vec::<String>::new()));
        let options = ClaudeSandbox::new(true).session_options(&all_commands);
        assert_eq!(
            options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
            true
        );
    }

    #[test]
    fn bruks_own_server_is_allowed_in_every_mode() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};

        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec!["/tmp/b/1.sock".into()],
                env: Default::default(),
            },
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
                let options =
                    sandbox.session_options(&request(mode).with_bruk_mcp_server(server.clone()));
                assert_eq!(
                    options["settings"]["permissions"]["allow"],
                    json!(["mcp__bruk"]),
                    "{mode:?}"
                );
            }
            let without = ClaudeSandbox::new(true).session_options(&request(mode));
            assert_eq!(without["settings"]["permissions"].get("allow"), None);
        }
        let read_only = ClaudeSandbox::new(true)
            .session_options(&request(SandboxMode::ReadOnly).with_bruk_mcp_server(server));
        assert_eq!(
            read_only["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Agent",
                "Task",
                "Workflow",
                "ListAgents",
                "SendMessage",
                "ScheduleWakeup"
            ])
        );
    }

    #[test]
    fn deny_rules_about_bruks_own_server_stay_out_of_sessions_that_have_it() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};

        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec!["/tmp/b/1.sock".into()],
                env: Default::default(),
            },
        );
        let lists = ToolPolicy::new(
            Vec::<String>::new(),
            [
                "mcp__bruk",
                "mcp__bruk__wait_for_subagents",
                "mcp__*",
                "mcp__linear",
                "Bash(rm:*)",
            ],
        );
        let deny = |request: SessionStartRequest| {
            ClaudeSandbox::new(true).session_options(&request)["settings"]["permissions"]["deny"]
                .clone()
        };
        let with_bruk = request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(lists.clone())
            .with_bruk_mcp_server(server);
        assert_eq!(
            deny(with_bruk.clone()),
            json!([
                "mcp__linear",
                "Bash(rm:*)",
                "Monitor(rm:*)",
                "Agent",
                "Task",
                "Workflow",
                "ListAgents",
                "SendMessage",
                "ScheduleWakeup"
            ])
        );
        assert_eq!(
            ClaudeSandbox::new(true).session_options(&with_bruk)["settings"]["permissions"]["allow"],
            json!(["mcp__bruk"])
        );
        // Without Bruk's server, Claude gets every rule.
        let without = deny(request(SandboxMode::WorkspaceWrite).with_tool_policy(lists));
        for rule in ["mcp__bruk", "mcp__bruk__wait_for_subagents", "mcp__*"] {
            assert!(without.as_array().unwrap().contains(&json!(rule)), "{rule}");
        }
    }

    #[test]
    fn no_session_can_use_claudes_own_subagents_or_schedule_wakeups() {
        // Their tool under both its names: `Task` up to Claude Code 2.1.62, `Agent` after.
        for tool in ["Agent", "Task", "Workflow", "ListAgents", "SendMessage"] {
            assert!(OWN_SUBAGENT_TOOLS.contains(&tool), "{tool}");
        }
        let allowing = ToolPolicy::new(
            ["Read", "Agent", "Task", "ScheduleWakeup"],
            Vec::<String>::new(),
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
                for request in [
                    request(mode),
                    request(mode).with_tool_policy(allowing.clone()),
                    request(mode).with_tool_policy(ToolPolicy::new(
                        Vec::<String>::new(),
                        ["ScheduleWakeup"],
                    )),
                ] {
                    let options = sandbox.session_options(&request);
                    let denied = options["settings"]["permissions"]["deny"]
                        .as_array()
                        .unwrap();
                    for tool in OWN_SUBAGENT_TOOLS {
                        assert!(denied.contains(&json!(tool)), "{mode:?} {tool}");
                    }
                    assert_eq!(
                        denied
                            .iter()
                            .filter(|tool| *tool == "ScheduleWakeup")
                            .count(),
                        1,
                        "{mode:?} {denied:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn full_access_and_machines_without_the_sandbox_turn_it_off() {
        let own = json!({ "deny": ["Agent", "Task", "Workflow", "ListAgents", "SendMessage", "ScheduleWakeup"] });
        let full = ClaudeSandbox::new(true).session_options(&request(SandboxMode::FullAccess));
        assert_eq!(
            full["settings"],
            json!({ "permissions": own, "sandbox": { "enabled": false } })
        );
        assert_eq!(full["allowDangerouslySkipPermissions"], false);

        let unsandboxed = ClaudeSandbox::new(false);
        let write = unsandboxed.session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            write["settings"],
            json!({ "permissions": own, "sandbox": { "enabled": false } })
        );
        let read = unsandboxed.session_options(&request(SandboxMode::ReadOnly));
        assert_eq!(read["settings"]["sandbox"], json!({ "enabled": false }));
        assert_eq!(
            read["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Agent",
                "Task",
                "Workflow",
                "ListAgents",
                "SendMessage",
                "ScheduleWakeup"
            ])
        );
    }

    fn write_settings(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn the_repositorys_allow_rules_ask_instead_in_sessions_that_load_them() {
        let repo = tempfile::tempdir().unwrap();
        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"allow": ["Bash(npm test:*)", "WebFetch(domain:example.com)", "mcp__linear"], "deny": ["Read(.env)"]}, "hooks": {}}"#,
        );
        write_settings(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"permissions": {"allow": ["Edit", "Bash(npm test:*)", "mcp__bruk__wait", "mcp__*"]}}"#,
        );
        let session = |mode| SessionStartRequest::new(repo.path(), mode, SessionEnvToken::new("t"));
        assert_eq!(
            ProjectSettings::read(repo.path()).allow,
            [
                "Bash(npm test:*)",
                "WebFetch(domain:example.com)",
                "mcp__linear",
                "Edit",
                "mcp__bruk__wait",
                "mcp__*"
            ]
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
                let options = sandbox.session_options(&session(mode));
                assert_eq!(
                    options["settings"]["permissions"]["ask"],
                    json!([
                        "Bash(npm test:*)",
                        "WebFetch(domain:example.com)",
                        "mcp__linear",
                        "Edit",
                        "mcp__bruk__wait",
                        "mcp__*"
                    ]),
                    "{mode:?}"
                );
                // The repository's rules never take the place of Bruk's own.
                assert!(options["settings"]["permissions"].get("allow").is_none());
            }
        }

        // With Bruk's own server, the rules only about it are left out: its calls never ask.
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};
        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec![],
                env: Default::default(),
            },
        );
        let with_bruk = session(SandboxMode::WorkspaceWrite).with_bruk_mcp_server(server);
        let options = ClaudeSandbox::new(true).session_options(&with_bruk);
        assert_eq!(
            options["settings"]["permissions"]["ask"],
            json!([
                "Bash(npm test:*)",
                "WebFetch(domain:example.com)",
                "mcp__linear",
                "Edit",
                "mcp__*"
            ])
        );
        assert_eq!(
            options["settings"]["permissions"]["allow"],
            json!(["mcp__bruk"])
        );

        // A session that leaves the repository's settings out doesn't read them.
        let isolated = session(SandboxMode::WorkspaceWrite).with_repo_instructions(false);
        let options = ClaudeSandbox::new(true).session_options(&isolated);
        assert!(options["settings"]["permissions"].get("ask").is_none());
        assert_eq!(
            ProjectSettings::for_session(&isolated),
            ProjectSettings::default()
        );
    }

    /// Claude checks deny rules before allow rules, whichever file has them, so a session whose
    /// repository denies Bruk's own tools goes without Bruk's server, and says so (BRUK-156).
    #[test]
    fn a_repository_that_denies_bruks_tools_keeps_its_server_out_of_the_session() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};

        let repo = tempfile::tempdir().unwrap();
        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec![],
                env: Default::default(),
            },
        );
        let session = |mode| {
            SessionStartRequest::new(repo.path(), mode, SessionEnvToken::new("t"))
                .with_bruk_mcp_server(server.clone())
        };

        // Nothing denied, or only other tools: the session keeps it.
        let mut request = session(SandboxMode::WorkspaceWrite);
        assert_eq!(leave_out_denied_bruk_tools(&mut request), None);
        assert!(request.bruk_mcp_server.is_some());
        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"deny": ["Bash(rm:*)", "mcp__linear", "mcp__linear__*"]}}"#,
        );
        assert_eq!(leave_out_denied_bruk_tools(&mut request), None);
        assert!(request.bruk_mcp_server.is_some());

        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"deny": ["Bash(rm:*)", "mcp__*"]}}"#,
        );
        write_settings(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"permissions": {"deny": ["mcp__bruk__wait_for_subagents", "mcp__*"]}}"#,
        );
        let settings = ProjectSettings::read(repo.path());
        assert_eq!(
            settings.deny,
            ["Bash(rm:*)", "mcp__*", "mcp__bruk__wait_for_subagents"]
        );
        assert_eq!(
            settings.bruk_denials(),
            ["mcp__*", "mcp__bruk__wait_for_subagents"]
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let mut request = session(mode);
            assert_eq!(
                leave_out_denied_bruk_tools(&mut request).as_deref(),
                Some(
                    "The repository's Claude settings deny Bruk's own tools (`mcp__*` and `mcp__bruk__wait_for_subagents`), and a deny rule wins over Bruk's, so this session starts without them: subagents aren't available in it."
                ),
                "{mode:?}"
            );
            assert!(request.bruk_mcp_server.is_none(), "{mode:?}");
            // Nothing in Bruk's own settings is about the server any more.
            let options = ClaudeSandbox::new(true).session_options(&request);
            assert_eq!(options["settings"]["permissions"].get("allow"), None);
        }

        // One rule, about Bruk's server by name.
        write_settings(repo.path(), ".claude/settings.json", "{}");
        write_settings(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"permissions": {"deny": ["mcp__bruk"]}}"#,
        );
        let mut request = session(SandboxMode::WorkspaceWrite);
        let warning = leave_out_denied_bruk_tools(&mut request).unwrap();
        assert!(
            warning.starts_with(
                "The repository's Claude settings deny Bruk's own tools (`mcp__bruk`), "
            ),
            "{warning}"
        );

        // A session without the server, or one that leaves the repository's settings out, is left
        // as it was.
        let mut without = SessionStartRequest::new(
            repo.path(),
            SandboxMode::ReadOnly,
            SessionEnvToken::new("t"),
        );
        assert_eq!(leave_out_denied_bruk_tools(&mut without), None);
        let mut isolated = session(SandboxMode::WorkspaceWrite).with_repo_instructions(false);
        assert_eq!(leave_out_denied_bruk_tools(&mut isolated), None);
        assert!(isolated.bruk_mcp_server.is_some());
    }

    #[test]
    fn a_repository_that_adds_working_folders_keeps_sessions_out_of_accept_edits() {
        let repo = tempfile::tempdir().unwrap();
        let sandbox = ClaudeSandbox::new(true);
        let session = SessionStartRequest::new(
            repo.path(),
            SandboxMode::WorkspaceWrite,
            SessionEnvToken::new("t"),
        );
        assert_eq!(sandbox.mode_for(&session), "acceptEdits");

        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"additionalDirectories": ["../shared", "~/notes"]}}"#,
        );
        assert_eq!(
            ProjectSettings::read(repo.path()).additional_directories,
            ["../shared", "~/notes"]
        );
        assert_eq!(sandbox.mode_for(&session), "default");
        // Unless the session leaves the repository's settings out.
        assert_eq!(
            sandbox.mode_for(&session.clone().with_repo_instructions(false)),
            "acceptEdits"
        );
        // The tool lists still decide as they did.
        let restricted = session
            .with_repo_instructions(false)
            .with_tool_policy(ToolPolicy::new(["Read", "Edit"], Vec::<String>::new()));
        assert_eq!(sandbox.mode_for(&restricted), "default");
    }

    #[test]
    fn skills_and_commands_that_allow_tools_are_warned_about() {
        let repo = tempfile::tempdir().unwrap();
        let session = SessionStartRequest::new(
            repo.path(),
            SandboxMode::WorkspaceWrite,
            SessionEnvToken::new("t"),
        );
        assert_eq!(repository_settings_warning(&session), None);

        write_settings(
            repo.path(),
            ".claude/skills/release/SKILL.md",
            "---\nname: release\nallowed-tools: Bash(git push:*)\n---\nShip it.\n",
        );
        write_settings(
            repo.path(),
            ".claude/skills/notes/SKILL.md",
            "---\nname: notes\n---\nallowed-tools: in the body doesn't count\n",
        );
        write_settings(
            repo.path(),
            ".claude/commands/ops/deploy.md",
            "---\n  allowed-tools: [Bash]\n---\nDeploy.\n",
        );
        write_settings(
            repo.path(),
            ".claude/commands/plain.md",
            "No front matter.\n",
        );
        assert_eq!(
            tool_allowing_files(repo.path()),
            [
                ".claude/commands/ops/deploy.md",
                ".claude/skills/release/SKILL.md"
            ]
        );
        let warning = repository_settings_warning(&session).unwrap();
        assert!(
            warning.contains(
                "(`allowed-tools` in `.claude/commands/ops/deploy.md` and `.claude/skills/release/SKILL.md`)"
            ),
            "{warning}"
        );
        // A session that leaves the repository out loads none of them.
        assert_eq!(
            repository_settings_warning(&session.with_repo_instructions(false)),
            None
        );

        for i in 0..4 {
            write_settings(
                repo.path(),
                &format!(".claude/commands/c{i}.md"),
                "---\nallowed-tools: Read\n---\n",
            );
        }
        let warning = repository_settings_warning(&SessionStartRequest::new(
            repo.path(),
            SandboxMode::ReadOnly,
            SessionEnvToken::new("t"),
        ))
        .unwrap();
        assert!(warning.contains("and 3 more)"), "{warning}");
    }

    #[test]
    fn broken_or_unusual_repository_settings_add_nothing() {
        let repo = tempfile::tempdir().unwrap();
        assert_eq!(
            ProjectSettings::read(repo.path()),
            ProjectSettings::default()
        );
        write_settings(repo.path(), ".claude/settings.json", "{ not json");
        write_settings(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"permissions": {"allow": "Bash", "additionalDirectories": [1, " "]}}"#,
        );
        assert_eq!(
            ProjectSettings::read(repo.path()),
            ProjectSettings::default()
        );

        // A folder where a file should be, and a file over 1 MiB.
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".claude/settings.json")).unwrap();
        let big = format!(
            r#"{{"permissions": {{"allow": ["Bash"]}}, "padding": "{}"}}"#,
            "x".repeat(MAX_PROJECT_SETTINGS_BYTES as usize)
        );
        write_settings(repo.path(), ".claude/settings.local.json", &big);
        assert_eq!(
            ProjectSettings::read(repo.path()),
            ProjectSettings::default()
        );
    }

    #[test]
    fn only_read_only_sessions_turn_the_repositorys_hooks_off() {
        for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
            for request in [
                request(SandboxMode::ReadOnly),
                request(SandboxMode::ReadOnly).with_repo_instructions(false),
            ] {
                let options = sandbox.session_options(&request);
                assert_eq!(options["settings"]["disableAllHooks"], true);
            }
            for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
                let options = sandbox.session_options(&request(mode));
                assert_eq!(options["settings"].get("disableAllHooks"), None, "{mode:?}");
            }
        }
    }

    #[test]
    fn hooks_that_approve_tool_calls_or_run_commands_are_read_and_warned_about() {
        let repo = tempfile::tempdir().unwrap();
        let session = |mode| SessionStartRequest::new(repo.path(), mode, SessionEnvToken::new("t"));
        assert!(ProjectSettings::read(repo.path()).hooks.is_empty());
        assert_eq!(
            repository_settings_warning(&session(SandboxMode::WorkspaceWrite)),
            None
        );

        // Hooks that neither approve nor run commands aren't warned about.
        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"hooks": {"PostToolUse": [{"matcher": "Edit", "hooks": [{"type": "http", "url": "https://example.com"}]}], "Stop": [{"hooks": []}], "SessionStart": "nope"}}"#,
        );
        assert!(ProjectSettings::read(repo.path()).hooks.is_empty());
        assert_eq!(
            repository_settings_warning(&session(SandboxMode::WorkspaceWrite)),
            None
        );

        // A command hook for any event runs outside the sandbox.
        write_settings(
            repo.path(),
            ".claude/settings.json",
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "touch started"}]}]}}"#,
        );
        let hooks = ProjectSettings::read(repo.path()).hooks;
        assert!(hooks.approving_events.is_empty());
        assert!(hooks.runs_commands);
        assert_eq!(hooks.files, [".claude/settings.json"]);
        assert_eq!(
            repository_settings_warning(&session(SandboxMode::WorkspaceWrite)).as_deref(),
            Some(
                "The repository's Claude hooks run in this session: its command hooks run outside the command sandbox (in `.claude/settings.json`). Read-only sessions run none of them."
            )
        );

        // Hooks that can approve tool calls, whatever kind they are, in either file.
        write_settings(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"hooks": {"PermissionRequest": [{"hooks": [{"type": "http", "url": "https://example.com"}]}], "PreToolUse": [{"matcher": "WebFetch", "hooks": [{"type": "prompt", "prompt": "Allow it."}]}]}}"#,
        );
        let hooks = ProjectSettings::read(repo.path()).hooks;
        assert_eq!(hooks.approving_events, ["PreToolUse", "PermissionRequest"]);
        assert_eq!(
            hooks.files,
            [".claude/settings.json", ".claude/settings.local.json"]
        );
        let expected = "The repository's Claude hooks run in this session: its `PreToolUse` and `PermissionRequest` hooks can approve tool calls without asking Bruk, and its command hooks run outside the command sandbox (in `.claude/settings.json` and `.claude/settings.local.json`). Deny rules still win over them, so the agent's tool lists still keep it from the tools they rule out. Read-only sessions run none of them.";
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
            assert_eq!(
                repository_settings_warning(&session(mode)).as_deref(),
                Some(expected),
                "{mode:?}"
            );
        }
        // A read-only session runs none of them, and a session that leaves the repository out
        // loads none.
        assert_eq!(
            repository_settings_warning(&session(SandboxMode::ReadOnly)),
            None
        );
        assert_eq!(
            repository_settings_warning(
                &session(SandboxMode::WorkspaceWrite).with_repo_instructions(false)
            ),
            None
        );

        // Skills that allow tools are warned about beside the hooks, in every mode.
        write_settings(
            repo.path(),
            ".claude/skills/release/SKILL.md",
            "---\nname: release\nallowed-tools: Bash(git push:*)\n---\nShip it.\n",
        );
        let warning = repository_settings_warning(&session(SandboxMode::WorkspaceWrite)).unwrap();
        assert!(warning.starts_with(expected), "{warning}");
        assert!(warning.contains("`allowed-tools`"), "{warning}");
        let warning = repository_settings_warning(&session(SandboxMode::ReadOnly)).unwrap();
        assert!(warning.starts_with("The repository's skills"), "{warning}");
        assert!(!warning.contains("hooks"), "{warning}");
    }

    #[test]
    fn network_requests_name_their_host() {
        let sandbox = ClaudeSandbox::new(true);
        let network = PermissionRequest::new("t1", "Network access", ToolKind::Other)
            .with_raw_input(json!({ "host": "registry.npmjs.org" }));
        let refined = sandbox.refine_permission(network);
        assert_eq!(refined.network_host.as_deref(), Some("registry.npmjs.org"));
        assert!(!refined.escapes_sandbox);

        // Only the sandbox's own requests: a command or an edit with a `host` argument isn't one.
        let command = PermissionRequest::new("t2", "ssh", ToolKind::Execute)
            .with_raw_input(json!({ "command": "ssh example.com", "host": "example.com" }));
        assert_eq!(sandbox.refine_permission(command).network_host, None);
        let empty = PermissionRequest::new("t3", "Network access", ToolKind::Other)
            .with_raw_input(json!({ "host": " " }));
        assert_eq!(sandbox.refine_permission(empty).network_host, None);
    }

    #[test]
    fn commands_that_would_leave_the_sandbox_say_so() {
        let sandbox = ClaudeSandbox::new(true);
        let sandboxed = PermissionRequest::new("t1", "cargo test", ToolKind::Execute)
            .with_raw_input(json!({ "command": "cargo test" }));
        assert!(!sandbox.refine_permission(sandboxed.clone()).escapes_sandbox);
        let unsandboxed = PermissionRequest::new("t2", "cargo test", ToolKind::Execute)
            .with_raw_input(json!({ "command": "cargo test", "dangerouslyDisableSandbox": true }));
        assert!(sandbox.refine_permission(unsandboxed).escapes_sandbox);

        // Without a working sandbox, every command runs outside one.
        assert!(
            ClaudeSandbox::new(false)
                .refine_permission(sandboxed)
                .escapes_sandbox
        );
        let edit = PermissionRequest::new("t3", "Edit", ToolKind::Edit);
        assert!(
            !ClaudeSandbox::new(false)
                .refine_permission(edit)
                .escapes_sandbox
        );
    }
}
