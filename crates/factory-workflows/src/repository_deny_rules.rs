//! The repository's own Claude deny rules that cover Bruk's own tools, which Validate warns about
//! (BRUK-156).
//!
//! Claude checks deny rules before allow rules, whichever settings file has them, so a deny rule
//! in the repository's settings that covers Bruk's own MCP server (`mcp__bruk`, `mcp__*`) would
//! refuse the start and wait tools of a session's subagents, and Bruk can't allow them over it. A
//! Claude session that loads those settings starts without Bruk's own tools instead, and so without
//! its subagents, and says so. Validate warns about the Claude steps whose agents declare subagents
//! and load the repository's settings ([`claude_bruk_denial_warning`]). The rules are read from the
//! project's checkout ([`ClaudeBrukDenials::read`]), the same files the Claude module reads for a
//! session.

use std::path::Path;

use factory_module_api::agent::{BRUK_MCP_SERVER, ToolRule};
use factory_types::default_provider;
use serde_json::Value;

use crate::definitions::{AgentModels, BrukCatalog, WorkflowDef};
use crate::repository_hooks::{CLAUDE_PROVIDER, CLAUDE_SETTINGS_FILES, read_settings};
use crate::run_hold::visit_agent_steps;
use crate::step_context::step_provider_and_model;

/// The repository's Claude deny rules (`permissions.deny`) that cover Bruk's own MCP server's
/// tools: one of them (`mcp__bruk__wait_for_subagents`), all of them (`mcp__bruk`), or a wildcard
/// that takes them in (`mcp__*`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeBrukDenials {
    /// The rules, in the order written, each once.
    pub rules: Vec<String>,
    /// The settings files they're in, in [`CLAUDE_SETTINGS_FILES`]' order.
    pub files: Vec<String>,
}

impl ClaudeBrukDenials {
    /// The deny rules of [`CLAUDE_SETTINGS_FILES`] in `checkout` that cover Bruk's own tools. A
    /// file that isn't there, isn't a regular file, is over 1 MiB or isn't JSON adds nothing.
    pub fn read(checkout: &Path) -> Self {
        let mut denials = Self::default();
        for name in CLAUDE_SETTINGS_FILES {
            let Some(settings) = read_settings(&checkout.join(name)) else {
                continue;
            };
            let rules = settings
                .pointer("/permissions/deny")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|rule| {
                    ToolRule::parse(rule)
                        .is_some_and(|rule| rule.touches_mcp_server(BRUK_MCP_SERVER))
                });
            let mut found = false;
            for rule in rules {
                found = true;
                if !denials.rules.iter().any(|known| known == rule) {
                    denials.rules.push(rule.to_owned());
                }
            }
            if found {
                denials.files.push((*name).to_owned());
            }
        }
        denials
    }

    /// Whether the repository has none.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rules and where they are: "`mcp__*` in `.claude/settings.json`". `None` when there are
    /// none.
    pub fn describe(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let quote = |items: &[String]| -> String {
            let quoted: Vec<String> = items.iter().map(|item| format!("`{item}`")).collect();
            match quoted.split_last() {
                Some((last, rest)) if !rest.is_empty() => {
                    format!("{} and {last}", rest.join(", "))
                }
                _ => quoted.concat(),
            }
        };
        Some(format!("{} in {}", quote(&self.rules), quote(&self.files)))
    }
}

/// Validate's warning about the repository's Claude deny rules that cover Bruk's own tools
/// (`denials`) for `workflow`: the agent steps that run on Claude, load the repository's settings
/// and declare subagents start without Bruk's own tools, and so without their subagents. Each
/// step's agent resolves as a run resolves it: from the step, its agent definition in `catalog`,
/// and the project's default agent (`models`, or else Bruk's default). Steps in loops and
/// composites count; one whose agent definition isn't in the catalog doesn't, since it doesn't
/// run, and nor does one with no agent definition, which declares no subagents. `None` when no
/// step is affected, or the repository has no such rules.
pub fn claude_bruk_denial_warning(
    workflow: &WorkflowDef,
    catalog: &BrukCatalog,
    models: &AgentModels,
    denials: &ClaudeBrukDenials,
) -> Option<String> {
    let described = denials.describe()?;
    let default_provider = models
        .default_provider
        .clone()
        .unwrap_or_else(default_provider);
    let mut steps: Vec<String> = Vec::new();
    visit_agent_steps(workflow, catalog, &mut |step| {
        let Some(reference) = step
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|reference| !reference.is_empty())
        else {
            return;
        };
        let Ok(agent) = catalog.resolve_agent(reference) else {
            return;
        };
        let (provider, _) =
            step_provider_and_model(step, Some(&agent), default_provider.clone(), None);
        let name = format!("'{}'", step.name);
        if provider.as_str() == CLAUDE_PROVIDER
            && agent.include_repo_instructions
            && !agent.subagents.is_empty()
            && !steps.contains(&name)
        {
            steps.push(name);
        }
    });
    let (which, verb, whose) = match steps.as_slice() {
        [] => return None,
        [one] => (format!("step {one}"), "starts", "its"),
        [rest @ .., last] => (
            format!("steps {} and {last}", rest.join(", ")),
            "start",
            "their",
        ),
    };
    Some(format!(
        "The repository's Claude settings deny Bruk's own tools ({described}), and a deny rule wins over Bruk's, so {which} {verb} without {whose} subagents."
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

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
    fn deny_rules_that_cover_bruks_own_tools_are_read_from_the_checkout() {
        let repo = tempfile::tempdir().unwrap();
        assert!(ClaudeBrukDenials::read(repo.path()).is_empty());
        assert_eq!(ClaudeBrukDenials::read(repo.path()).describe(), None);

        // Rules about other tools, or not rules at all.
        write(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"deny": ["Bash(rm:*)", "mcp__linear", "mcp__linear__*", 3]}}"#,
        );
        write(repo.path(), ".claude/settings.local.json", "{ not json");
        assert!(ClaudeBrukDenials::read(repo.path()).is_empty());

        write(
            repo.path(),
            ".claude/settings.json",
            r#"{"permissions": {"deny": ["Bash(rm:*)", "mcp__*"]}}"#,
        );
        write(
            repo.path(),
            ".claude/settings.local.json",
            r#"{"permissions": {"deny": [" mcp__bruk__wait_for_subagents ", "mcp__*"]}}"#,
        );
        let denials = ClaudeBrukDenials::read(repo.path());
        assert_eq!(
            denials,
            ClaudeBrukDenials {
                rules: vec![
                    "mcp__*".to_owned(),
                    "mcp__bruk__wait_for_subagents".to_owned()
                ],
                files: vec![
                    ".claude/settings.json".to_owned(),
                    ".claude/settings.local.json".to_owned()
                ],
            }
        );
        assert_eq!(
            denials.describe().as_deref(),
            Some(
                "`mcp__*` and `mcp__bruk__wait_for_subagents` in `.claude/settings.json` and `.claude/settings.local.json`"
            )
        );

        // A folder where a file should be adds nothing.
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".claude/settings.json")).unwrap();
        assert!(ClaudeBrukDenials::read(repo.path()).is_empty());
    }

    #[test]
    fn validate_warns_about_the_claude_steps_whose_subagents_the_repository_keeps_out() {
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
    meta: {bruk: {name: Plan}}
    invoke: {id: plan, src: bruk.agent, input: {agent: lead, prompt: Plan}, onDone: {target: alone}}
  alone:
    meta: {bruk: {name: Alone}}
    invoke: {id: alone, src: bruk.agent, input: {agent: isolated, prompt: Work}, onDone: {target: solo}}
  solo:
    meta: {bruk: {name: Solo}}
    invoke: {id: solo, src: bruk.agent, input: {agent: helper, prompt: Help}, onDone: {target: other}}
  other:
    meta: {bruk: {name: On Codex}}
    invoke: {id: other, src: bruk.agent, input: {agent: lead, provider: codex, prompt: Other}, onDone: {target: review}}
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
    invoke: {id: check, src: bruk.agent, input: {agent: lead, prompt: Check}, onDone: {target: done}}
  done: {type: final}
",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/lead.md"),
            "---\nname: Lead\nsubagents: [helper]\n---\nLead.\n",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/helper.md"),
            "---\nname: Helper\n---\nHelp.\n",
        );
        write(
            root,
            &format!("{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/isolated.md"),
            "---\nname: Isolated\nsubagents: [helper]\ninclude_repo_instructions: false\n---\nWork alone.\n",
        );
        let catalog = BrukCatalog::load_for_project(root);
        let workflow = catalog
            .resolve_workflow("wf")
            .cloned()
            .unwrap_or_else(|| panic!("workflow loads: {:?}", catalog.load_diagnostics));
        let claude = AgentModels::new(Some(AgentProviderId::from_static("claude")));
        let warn = |models: &AgentModels, denials: &ClaudeBrukDenials| {
            claude_bruk_denial_warning(&workflow, &catalog, models, denials)
        };

        // No such rules, nothing to say.
        assert_eq!(warn(&claude, &ClaudeBrukDenials::read(root)), None);

        write(
            root,
            ".claude/settings.json",
            r#"{"permissions": {"deny": ["mcp__*"]}}"#,
        );
        let denials = ClaudeBrukDenials::read(root);
        // The Claude steps whose agents declare subagents and load the repository's settings,
        // those of the composites they use included.
        let expected = "The repository's Claude settings deny Bruk's own tools (`mcp__*` in `.claude/settings.json`), and a deny rule wins over Bruk's, so steps 'Plan' and 'Check' start without their subagents.";
        assert_eq!(warn(&claude, &denials).as_deref(), Some(expected));
        // With no default agent known, Bruk's own default is Claude.
        assert_eq!(
            warn(&AgentModels::default(), &denials).as_deref(),
            Some(expected)
        );
        // On a project whose default agent is Codex, none of them runs on Claude.
        let codex = AgentModels::new(Some(AgentProviderId::from_static("codex")));
        assert_eq!(warn(&codex, &denials), None);
    }
}
