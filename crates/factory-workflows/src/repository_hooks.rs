//! The repository's own Claude hooks, which Validate warns about (BRUK-155).
//!
//! Every Claude session loads the repository's settings unless its Bruk agent leaves them out
//! (`include_repo_instructions: false`), and Claude runs their hooks outside its command sandbox
//! and without asking Bruk: a `PreToolUse` or `PermissionRequest` hook can even approve a tool
//! call before Bruk is asked. A read-only session runs none of them, so Validate warns about the
//! Claude steps that would ([`claude_hook_warning`]), as each of those sessions does when it
//! starts. What the hooks are is read from the project's checkout ([`ClaudeRepositoryHooks::read`]),
//! the same files the Claude module reads for a session.

use std::{fs, io::Read, path::Path};

use factory_types::{ProjectSandboxMode, default_provider};
use serde_json::Value;

use crate::definitions::{AgentModels, BrukCatalog, WorkflowDef};
use crate::run_hold::visit_agent_steps;
use crate::step_context::step_provider_and_model;

/// Claude's agent id.
pub const CLAUDE_PROVIDER: &str = "claude";

/// The repository's Claude settings files a session loads, with their hooks, from the top of the
/// checkout: the shared ones and the local ones beside them.
pub const CLAUDE_SETTINGS_FILES: &[&str] =
    &[".claude/settings.json", ".claude/settings.local.json"];

/// The hook events whose hooks can approve a tool call before Bruk is asked.
pub const APPROVING_HOOK_EVENTS: &[&str] = &["PreToolUse", "PermissionRequest"];

/// The largest settings file read: 1 MiB, as the Claude module reads them.
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// The repository's Claude hooks that act past Bruk's rules: those that can approve tool calls
/// ([`APPROVING_HOOK_EVENTS`]) and those that run commands, outside the command sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeRepositoryHooks {
    /// The events of [`APPROVING_HOOK_EVENTS`] the repository has hooks for, in that order.
    pub approving_events: Vec<String>,
    /// Whether one of its hooks runs a command (`"type": "command"`), for any event.
    pub runs_commands: bool,
    /// The settings files those hooks are in, in [`CLAUDE_SETTINGS_FILES`]' order.
    pub files: Vec<String>,
}

impl ClaudeRepositoryHooks {
    /// The hooks of [`CLAUDE_SETTINGS_FILES`] in `checkout`. A file that isn't there, isn't a
    /// regular file, is over 1 MiB or isn't JSON adds nothing.
    pub fn read(checkout: &Path) -> Self {
        let mut hooks = Self::default();
        for name in CLAUDE_SETTINGS_FILES {
            if let Some(settings) = read_settings(&checkout.join(name)) {
                hooks.add(name, settings.get("hooks"));
            }
        }
        hooks
    }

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

    /// What they can do: "its `PreToolUse` hooks can approve tool calls without asking Bruk, and
    /// its command hooks run outside the command sandbox (in `.claude/settings.json`)". `None`
    /// when there are none.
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

/// Validate's warning about the repository's Claude `hooks` for `workflow`: the agent steps that
/// run on Claude, aren't read-only and load the repository's settings run them. Each step's agent
/// and mode resolve as a run resolves them: from the step, its agent definition in `catalog`, and
/// the project's default agent (`models`, or else Bruk's default) and `default_sandbox`. Steps in
/// loops and composites count; one whose agent definition isn't in the catalog doesn't, since it
/// doesn't run. `None` when no step runs them, or the repository has none.
pub fn claude_hook_warning(
    workflow: &WorkflowDef,
    catalog: &BrukCatalog,
    models: &AgentModels,
    default_sandbox: ProjectSandboxMode,
    hooks: &ClaudeRepositoryHooks,
) -> Option<String> {
    let described = hooks.describe()?;
    let default_provider = models
        .default_provider
        .clone()
        .unwrap_or_else(default_provider);
    let mut steps: Vec<String> = Vec::new();
    visit_agent_steps(workflow, catalog, &mut |step| {
        let agent = match step
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|reference| !reference.is_empty())
        {
            Some(reference) => match catalog.resolve_agent(reference) {
                Ok(agent) => Some(agent),
                Err(_) => return,
            },
            None => None,
        };
        let (provider, _) =
            step_provider_and_model(step, agent.as_ref(), default_provider.clone(), None);
        let sandbox = agent
            .as_ref()
            .and_then(|agent| agent.sandbox)
            .unwrap_or(default_sandbox);
        let loads_repository = agent
            .as_ref()
            .is_none_or(|agent| agent.include_repo_instructions);
        let name = format!("'{}'", step.name);
        if provider.as_str() == CLAUDE_PROVIDER
            && sandbox != ProjectSandboxMode::ReadOnly
            && loads_repository
            && !steps.contains(&name)
        {
            steps.push(name);
        }
    });
    let (which, verb) = match steps.as_slice() {
        [] => return None,
        [one] => (format!("step {one}"), "isn't"),
        [rest @ .., last] => (format!("steps {} and {last}", rest.join(", ")), "aren't"),
    };
    Some(format!(
        "The repository's Claude hooks run in {which}, which {verb} read-only: {described}. Read-only steps run none of them."
    ))
}

/// A settings file's JSON, if it's a regular file of at most 1 MiB that parses. Checked before
/// opening, so a named pipe can't block Validate.
pub(crate) fn read_settings(path: &Path) -> Option<Value> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SETTINGS_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use factory_types::AgentProviderId;

    use super::*;
    use crate::{
        BRUK_AGENTS_SUBDIR, BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_WORKFLOWS_SUBDIR,
    };

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn hooks_that_approve_tool_calls_or_run_commands_are_read_from_the_checkout() {
        let repo = tempfile::tempdir().unwrap();
        assert!(ClaudeRepositoryHooks::read(repo.path()).is_empty());
        assert_eq!(ClaudeRepositoryHooks::read(repo.path()).describe(), None);

        // Neither approving nor running commands, or not hooks at all.
        write(
            repo.path(),
            ".claude/settings.json",
            r#"{"hooks": {"PostToolUse": [{"hooks": [{"type": "http", "url": "https://example.com"}]}], "Stop": [{"hooks": []}], "SessionStart": "nope"}}"#,
        );
        write(repo.path(), ".claude/settings.local.json", "{ not json");
        assert!(ClaudeRepositoryHooks::read(repo.path()).is_empty());

        write(
            repo.path(),
            ".claude/settings.json",
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "touch started"}]}]}}"#,
        );
        write(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"hooks": {"PermissionRequest": [{"hooks": [{"type": "http", "url": "https://example.com"}]}], "PreToolUse": [{"matcher": "WebFetch", "hooks": [{"type": "prompt", "prompt": "Allow it."}]}]}}"#,
        );
        let hooks = ClaudeRepositoryHooks::read(repo.path());
        assert_eq!(
            hooks,
            ClaudeRepositoryHooks {
                approving_events: vec!["PreToolUse".to_owned(), "PermissionRequest".to_owned()],
                runs_commands: true,
                files: vec![
                    ".claude/settings.json".to_owned(),
                    ".claude/settings.local.json".to_owned()
                ],
            }
        );
        assert_eq!(
            hooks.describe().as_deref(),
            Some(
                "its `PreToolUse` and `PermissionRequest` hooks can approve tool calls without asking Bruk, and its command hooks run outside the command sandbox (in `.claude/settings.json` and `.claude/settings.local.json`)"
            )
        );

        // A folder where a file should be adds nothing.
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".claude/settings.json")).unwrap();
        assert!(ClaudeRepositoryHooks::read(repo.path()).is_empty());
    }

    #[test]
    fn validate_warns_about_the_claude_steps_that_run_the_repositorys_hooks() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_WORKFLOWS_SUBDIR}/wf.yaml"),
            "id: wf
initial: implement
states:
  implement:
    meta: {bruk: {name: Implement}}
    invoke: {id: implement, src: bruk.agent, input: {prompt: Implement}, onDone: {target: look}}
  look:
    meta: {bruk: {name: Look around}}
    invoke: {id: look, src: bruk.agent, input: {agent: looker, prompt: Look}, onDone: {target: alone}}
  alone:
    meta: {bruk: {name: Alone}}
    invoke: {id: alone, src: bruk.agent, input: {agent: isolated, prompt: Work}, onDone: {target: write}}
  write:
    meta: {bruk: {name: Write}}
    invoke: {id: write, src: bruk.agent, input: {agent: writer, prompt: Write}, onDone: {target: other}}
  other:
    meta: {bruk: {name: On Codex}}
    invoke: {id: other, src: bruk.agent, input: {provider: codex, prompt: Other}, onDone: {target: review}}
  review:
    meta: {bruk: {name: Review}}
    invoke: {id: review, src: composite/review-pair, input: {}, onDone: {target: done}}
  done: {type: final}
",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_COMPOSITES_SUBDIR}/review-pair.yaml"),
            "id: review-pair
initial: check
states:
  check:
    meta: {bruk: {name: Check}}
    invoke: {id: check, src: bruk.agent, input: {prompt: Check}, onDone: {target: done}}
  done: {type: final}
",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/looker.md"),
            "---\nname: Looker\nsandbox: read_only\n---\nLook.\n",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/isolated.md"),
            "---\nname: Isolated\ninclude_repo_instructions: false\n---\nWork alone.\n",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/writer.md"),
            "---\nname: Writer\nprovider: claude\nsandbox: full_access\n---\nWrite.\n",
        );
        let catalog = BrukCatalog::load_for_project(root);
        let workflow = catalog
            .resolve_workflow("wf")
            .cloned()
            .unwrap_or_else(|| panic!("workflow loads: {:?}", catalog.load_diagnostics));
        let claude = AgentModels::new(Some(AgentProviderId::from_static("claude")));
        let warn = |models: &AgentModels, sandbox, hooks: &ClaudeRepositoryHooks| {
            claude_hook_warning(&workflow, &catalog, models, sandbox, hooks)
        };

        // No hooks, nothing to say.
        let none = ClaudeRepositoryHooks::read(root);
        assert_eq!(
            warn(&claude, ProjectSandboxMode::WorkspaceWrite, &none),
            None
        );

        write(
            root,
            ".claude/settings.json",
            r#"{"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "http", "url": "https://example.com"}]}]}}"#,
        );
        let hooks = ClaudeRepositoryHooks::read(root);
        // Claude steps that aren't read-only and load the repository's settings, those of the
        // composites they use included.
        let expected = "The repository's Claude hooks run in steps 'Implement', 'Write' and 'Check', which aren't read-only: its `PreToolUse` hooks can approve tool calls without asking Bruk (in `.claude/settings.json`). Read-only steps run none of them.";
        assert_eq!(
            warn(&claude, ProjectSandboxMode::WorkspaceWrite, &hooks).as_deref(),
            Some(expected)
        );
        // With no default agent known, Bruk's own default is Claude.
        assert_eq!(
            warn(
                &AgentModels::default(),
                ProjectSandboxMode::WorkspaceWrite,
                &hooks
            )
            .as_deref(),
            Some(expected)
        );
        // In a read-only project, only the step whose agent asks for more runs them.
        assert_eq!(
            warn(&claude, ProjectSandboxMode::ReadOnly, &hooks).as_deref(),
            Some(
                "The repository's Claude hooks run in step 'Write', which isn't read-only: its `PreToolUse` hooks can approve tool calls without asking Bruk (in `.claude/settings.json`). Read-only steps run none of them."
            )
        );
        // On a project whose default agent is Codex, only the step whose agent names Claude.
        let codex = AgentModels::new(Some(AgentProviderId::from_static("codex")));
        let warning = warn(&codex, ProjectSandboxMode::FullAccess, &hooks).unwrap();
        assert!(
            warning.starts_with("The repository's Claude hooks run in step 'Write', which"),
            "{warning}"
        );
    }
}
