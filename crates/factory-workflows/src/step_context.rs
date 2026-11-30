//! Just-in-time per-step context bundler.
//!
//! Ensures every agent step receives **only** the context required for the action at hand:
//! - Only the step's resolved agent (with additive `extends` applied)
//! - Only the skills explicitly referenced by that agent or step
//! - Only the subagents explicitly declared by that agent
//! - Only the project's MCP servers the agent and step allow, checked before the session opens,
//!   less any the agent's tool lists keep it from entirely
//!
//! The agent's module opens the session with what the bundle holds; the module keeps the user's
//! own agent configuration out of it.

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_config::mcp::{
    ProjectMcpState, ResolvedMcpSet, preflight_mcp_servers, preflight_mcp_servers_with_secrets,
    resolve_mcp_servers,
};
use factory_module_api::agent::ToolPolicy;
use factory_secrets::{ResolvedSecrets, SecretProblem};
use factory_types::{ProjectId, ProjectSandboxMode, ProviderKind};

use crate::definitions::{
    AgentTaskStepDef, AgentToolsPolicy, BrukCatalog, CatalogError, ResolvedAgent,
};

/// Errors returned while compiling a step context bundle.
#[derive(Debug, Error)]
pub enum StepContextError {
    #[error("catalog resolution failed: {0}")]
    Catalog(#[from] CatalogError),
    #[error("referenced skill '{0}' was not found in catalog")]
    SkillNotFound(String),
    #[error("referenced subagent '{0}' was not found in catalog")]
    SubagentNotFound(String),
}

/// Template variable values available when rendering a workflow step prompt or command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateContext {
    pub inputs: BTreeMap<String, String>,
    /// Keyed as `<step_id>.<field>` (e.g. `read_plan.output`, `run_tests.stderr`).
    pub step_outputs: BTreeMap<String, String>,
    /// Current loop attempt (1-indexed) if inside a loop.
    pub loop_attempt: Option<u32>,
    /// Previous loop attempt outputs keyed as `<step_id>.<field>`.
    pub loop_previous: BTreeMap<String, String>,
}

impl TemplateContext {
    /// Substitutes `{{ key }}` expressions (supporting `inputs.*`, `steps.*`, `loop.attempt`,
    /// and `loop.previous.*`). Unknown keys expand to an empty string so prompts stay clean.
    pub fn render(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find("}}") else {
                out.push_str(&rest[start..]);
                return out;
            };
            let expr = after_open[..end].trim();
            if let Some(value) = self.lookup(expr) {
                out.push_str(&value);
            }
            rest = &after_open[end + 2..];
        }
        out.push_str(rest);
        out
    }

    fn lookup(&self, expr: &str) -> Option<String> {
        if let Some(key) = expr.strip_prefix("inputs.") {
            return self.inputs.get(key.trim()).cloned();
        }
        if let Some(key) = expr.strip_prefix("steps.") {
            return self.step_outputs.get(key.trim()).cloned();
        }
        if expr == "loop.attempt" {
            return self.loop_attempt.map(|n| n.to_string());
        }
        if let Some(key) = expr.strip_prefix("loop.previous.") {
            return self.loop_previous.get(key.trim()).cloned();
        }
        self.inputs.get(expr).cloned()
    }
}

/// One resolved subagent exposed strictly to the step that declared it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentContextSpec {
    pub id: String,
    pub canonical_id: String,
    pub description: String,
    pub prompt: String,
    pub model: Option<String>,
    pub tools: AgentToolsPolicy,
}

/// Minimal, self-contained context compiled for a single [`AgentTaskStepDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepContextBundle {
    pub step_id: String,
    pub step_name: String,
    pub agent: Option<ResolvedAgent>,
    pub provider: ProviderKind,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub sandbox: ProjectSandboxMode,
    pub tools: AgentToolsPolicy,
    pub include_repo_instructions: bool,
    pub included_skill_ids: Vec<String>,
    pub subagents: Vec<SubagentContextSpec>,
    /// Combined system/developer instructions (agent body + ONLY declared skills).
    pub system_instructions: String,
    /// Rendered task prompt for this single step.
    pub rendered_prompt: String,
    /// The MCP servers this step gets, and every problem keeping one from it.
    pub mcp: ResolvedMcpSet,
    /// Dedicated blocking secret problems encountered during MCP preflight.
    pub secret_problems: Vec<SecretProblem>,
}

/// What a step chooses MCP servers from.
#[derive(Debug, Clone, Copy)]
pub struct StepMcpScope<'a> {
    /// The project's MCP file, read from the step's or chat turn's working directory.
    pub project: &'a ProjectMcpState,
    /// Plain project environment variables (including `PATH`).
    pub env: &'a BTreeMap<String, String>,
    /// Optional resolved secrets from [`crate::secrets::SecretResolver`].
    pub resolved_secrets: Option<&'a ResolvedSecrets>,
    /// Project id for attaching to [`SecretProblem`]s.
    pub project_id: Option<ProjectId>,
    /// Servers the user chose to start without (a chat's "Start without it"): left out as if
    /// the file didn't have them, even when the agent names them.
    pub left_out: &'a [String],
    /// The sandbox mode the session runs in whatever the agent definition says (a chat's own
    /// access setting), or `None` for the agent's mode, or else the default. A read-only session
    /// only gets the servers its agent or step names.
    pub sandbox: Option<ProjectSandboxMode>,
}

impl StepMcpScope<'static> {
    /// No MCP servers at all (tests and callers without a project).
    pub fn none() -> Self {
        static PROJECT: ProjectMcpState = ProjectMcpState::Absent;
        static ENV: BTreeMap<String, String> = BTreeMap::new();
        Self {
            project: &PROJECT,
            env: &ENV,
            resolved_secrets: None,
            project_id: None,
            left_out: &[],
            sandbox: None,
        }
    }
}

/// Compiles the minimal [`StepContextBundle`] for one [`AgentTaskStepDef`].
///
/// Only the step's resolved agent, declared skills (agent + step), and declared subagents
/// are included—never unrelated agents or skills from the catalog.
pub fn compile_step_context(
    catalog: &BrukCatalog,
    step: &AgentTaskStepDef,
    template_ctx: &TemplateContext,
    default_provider: ProviderKind,
    default_sandbox: ProjectSandboxMode,
    project_model_override: Option<&str>,
    mcp_scope: StepMcpScope<'_>,
) -> Result<StepContextBundle, StepContextError> {
    let resolved_agent = match step
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(agent_ref) => Some(catalog.resolve_agent(agent_ref)?),
        None => None,
    };

    let provider = step
        .provider
        .or_else(|| resolved_agent.as_ref().and_then(|a| a.provider))
        .unwrap_or(default_provider);

    let model = step
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            resolved_agent
                .as_ref()
                .and_then(|a| a.model.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            project_model_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let reasoning_effort = resolved_agent
        .as_ref()
        .and_then(|a| a.reasoning_effort.clone());

    let sandbox = mcp_scope
        .sandbox
        .or_else(|| resolved_agent.as_ref().and_then(|a| a.sandbox))
        .unwrap_or(default_sandbox);

    let tools = resolved_agent
        .as_ref()
        .map(|a| a.tools.clone())
        .unwrap_or_default();

    let include_repo_instructions = resolved_agent
        .as_ref()
        .map(|a| a.include_repo_instructions)
        .unwrap_or(true);

    // Collect ONLY skills explicitly referenced by this agent + this step (deduplicated, ordered).
    let mut skill_refs = Vec::new();
    if let Some(agent) = resolved_agent.as_ref() {
        for s in &agent.skills {
            if !skill_refs.contains(s) {
                skill_refs.push(s.clone());
            }
        }
    }
    for s in &step.skills {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !skill_refs.iter().any(|existing| existing == trimmed) {
            skill_refs.push(trimmed.to_owned());
        }
    }

    let mut sections = Vec::new();
    if let Some(agent) = resolved_agent.as_ref()
        && !agent.instructions.trim().is_empty()
    {
        sections.push(agent.instructions.trim().to_owned());
    }

    let mut included_skill_ids = Vec::new();
    for skill_ref in &skill_refs {
        let skill = catalog
            .resolve_skill(skill_ref)
            .ok_or_else(|| StepContextError::SkillNotFound(skill_ref.clone()))?;
        included_skill_ids.push(skill.canonical_id());
        if !skill.instructions.trim().is_empty() {
            sections.push(format!(
                "## Skill: {}\n\n{}",
                skill.name,
                skill.instructions.trim()
            ));
        }
    }

    // Collect ONLY subagents explicitly declared by this agent.
    let mut subagents = Vec::new();
    if let Some(agent) = resolved_agent.as_ref() {
        for sub_ref in &agent.subagents {
            let resolved_sub = catalog
                .resolve_agent(sub_ref)
                .map_err(|_| StepContextError::SubagentNotFound(sub_ref.clone()))?;
            let mut sub_sections = Vec::new();
            if !resolved_sub.instructions.trim().is_empty() {
                sub_sections.push(resolved_sub.instructions.trim().to_owned());
            }
            for sub_skill_ref in &resolved_sub.skills {
                if let Some(sk) = catalog.resolve_skill(sub_skill_ref)
                    && !sk.instructions.trim().is_empty()
                {
                    sub_sections.push(format!(
                        "## Skill: {}\n\n{}",
                        sk.name,
                        sk.instructions.trim()
                    ));
                }
            }
            subagents.push(SubagentContextSpec {
                id: resolved_sub.id.clone(),
                canonical_id: resolved_sub.canonical_id,
                description: if resolved_sub.description.is_empty() {
                    resolved_sub.name.clone()
                } else {
                    resolved_sub.description
                },
                prompt: sub_sections.join("\n\n"),
                model: resolved_sub.model,
                tools: resolved_sub.tools,
            });
        }
    }

    // Render step prompt with bound step inputs merged on top of workflow inputs.
    let mut step_ctx = template_ctx.clone();
    for (k, v) in &step.inputs {
        let rendered_val = template_ctx.render(v);
        step_ctx.inputs.insert(k.clone(), rendered_val);
    }
    let rendered_prompt = step_ctx.render(&step.prompt);

    // MCP servers: the project's file, narrowed by the agent's and step's `mcp:` lists to the
    // servers they name.
    let mut allowlist: Vec<String> = resolved_agent
        .as_ref()
        .map(|a| a.mcp.clone())
        .unwrap_or_default();
    for name in step.mcp.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if !allowlist.iter().any(|existing| existing == name) {
            allowlist.push(name.to_owned());
        }
    }
    let mut mcp = resolve_mcp_servers(mcp_scope.project, &allowlist);
    mcp.leave_out(mcp_scope.left_out);
    // A read-only step or chat only gets the servers its agent or step names: MCP tools can
    // change things, and not every agent asks before calling one (BRUK-93).
    if sandbox == ProjectSandboxMode::ReadOnly {
        mcp.keep_named_only();
    }
    // A server whose every tool the agent's tool lists rule out doesn't start, whatever the agent:
    // that's how agents that don't name their MCP tools are kept from them (BRUK-92).
    let policy = ToolPolicy::from(&tools);
    let ruled_out: Vec<String> = mcp
        .servers
        .iter()
        .map(|server| server.def.name.clone())
        .filter(|name| policy.excludes_mcp_server(name))
        .collect();
    mcp.leave_out(&ruled_out);
    let mut secret_problems = Vec::new();
    if let Some(resolved) = mcp_scope.resolved_secrets {
        secret_problems =
            preflight_mcp_servers_with_secrets(&mut mcp, resolved, mcp_scope.project_id);
    }
    // The module host fills in `${VAR}`s from the session's environment alone (names match
    // case-insensitively), so a variable only Bruk's own environment has doesn't count.
    let agent_env = mcp_scope
        .resolved_secrets
        .map(ResolvedSecrets::agent_and_steps_env)
        .unwrap_or_default();
    let find = |env: &BTreeMap<String, String>, key: &str| {
        env.get(key).cloned().or_else(|| {
            env.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.clone())
        })
    };
    let session_lookup = |key: &str| find(&agent_env, key).or_else(|| find(mcp_scope.env, key));
    preflight_mcp_servers(&mut mcp, &session_lookup);

    Ok(StepContextBundle {
        step_id: step.id.clone(),
        step_name: step.name.clone(),
        agent: resolved_agent,
        provider,
        model,
        reasoning_effort,
        sandbox,
        tools,
        include_repo_instructions,
        included_skill_ids,
        subagents,
        system_instructions: sections.join("\n\n"),
        rendered_prompt,
        mcp,
        secret_problems,
    })
}

/// Default out-of-repo runtime directory for a workflow run step: `<Bruk folder>/runs/<run-id>/`,
/// or the system temp directory when no Bruk folder has been set up.
pub fn default_step_runtime_dir(run_id: &str, step_index: usize) -> PathBuf {
    let base = factory_config::bruk_home::resolve_system_home()
        .map(|home| home.run_dir(run_id))
        .unwrap_or_else(|| std::env::temp_dir().join("bruk-runs").join(run_id));
    base.join(format!("step-{step_index:03}"))
}

/// Effort levels Claude takes.
pub const CLAUDE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Effort levels Codex's `model_reasoning_effort` takes.
pub const CODEX_EFFORT_LEVELS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

/// The reasoning effort levels a provider accepts as a separate setting, lowest first.
///
/// Antigravity encodes effort in the model identifier itself (for example `gemini-4-neon-high`),
/// so it exposes no separate effort levels.
pub fn provider_effort_levels(provider: ProviderKind) -> &'static [&'static str] {
    match provider {
        ProviderKind::Claude => &CLAUDE_EFFORT_LEVELS,
        ProviderKind::Codex => &CODEX_EFFORT_LEVELS,
        ProviderKind::Antigravity => &[],
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use tempfile::TempDir;

    use super::*;
    use crate::definitions::BRUK_CONFIG_DIR;

    #[test]
    fn compiles_minimal_step_context_excluding_unrelated_agents_and_skills() {
        let catalog = BrukCatalog::builtin_only();
        let step = AgentTaskStepDef {
            id: "plan".to_owned(),
            name: "Plan".to_owned(),
            agent: Some("planner".to_owned()),
            provider: Some(ProviderKind::Claude),
            model: None,
            skills: Vec::new(),
            prompt: "Plan fix for {{ inputs.prompt }}".to_owned(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: Vec::new(),
        };
        let mut ctx = TemplateContext::default();
        ctx.inputs
            .insert("prompt".to_owned(), "Issue #42 timeout".to_owned());

        let bundle = compile_step_context(
            &catalog,
            &step,
            &ctx,
            ProviderKind::Claude,
            ProjectSandboxMode::WorkspaceWrite,
            None,
            StepMcpScope::none(),
        )
        .unwrap();

        assert_eq!(bundle.rendered_prompt, "Plan fix for Issue #42 timeout");
        assert_eq!(bundle.sandbox, ProjectSandboxMode::ReadOnly);
        assert_eq!(bundle.included_skill_ids, vec!["builtin/minimal-diffs"]);
        assert!(bundle.subagents.is_empty());
        assert!(
            bundle
                .system_instructions
                .contains("software architect and planner")
        );
        assert!(
            bundle
                .system_instructions
                .contains("## Skill: Minimal Diffs")
        );
        // Unrelated agent & skill context MUST NOT leak into this step!
        assert!(!bundle.system_instructions.contains("Test Verification"));
        assert!(!bundle.system_instructions.contains("thorough code review"));
        assert!(!bundle.system_instructions.contains("isolated git worktree"));
    }

    fn scope<'a>(
        project: &'a ProjectMcpState,
        env: &'a BTreeMap<String, String>,
    ) -> StepMcpScope<'a> {
        StepMcpScope {
            project,
            env,
            resolved_secrets: None,
            project_id: None,
            left_out: &[],
            sandbox: None,
        }
    }

    fn mcp_repo(temp: &TempDir) -> PathBuf {
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".agents")).unwrap();
        fs::write(
            repo.join(".agents/mcp_config.json"),
            r#"{"mcpServers":{
                "proj":{"command":"sh","args":["-c","true"],"env":{"TOKEN":"${PROJ_TOKEN}"}},
                "web":{"serverUrl":"https://example.com/mcp","headers":{"Authorization":"Bearer ${WEB_TOKEN}"}}
            }}"#,
        )
        .unwrap();
        repo
    }

    fn agent_step(provider: ProviderKind) -> AgentTaskStepDef {
        AgentTaskStepDef {
            id: "s".to_owned(),
            name: "S".to_owned(),
            agent: None,
            provider: Some(provider),
            model: None,
            skills: Vec::new(),
            prompt: "Go".to_owned(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: Vec::new(),
        }
    }

    fn mcp_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PROJ_TOKEN".to_owned(), "p-secret".to_owned()),
            ("WEB_TOKEN".to_owned(), "w-secret".to_owned()),
            ("PATH".to_owned(), "/bin:/usr/bin".to_owned()),
        ])
    }

    #[test]
    fn steps_get_every_agents_servers_and_count_only_the_sessions_variables() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".agents")).unwrap();
        // HOME is in Bruk's own environment, but not the session's.
        fs::write(
            repo.join(".agents/mcp_config.json"),
            r#"{"mcpServers":{
                "proj":{"command":"sh","args":["-c","true"],"env":{"TOKEN":"${proj_token}"}},
                "home":{"command":"sh","env":{"H":"${HOME}"}},
                "web":{"serverUrl":"https://example.com/mcp"}
            }}"#,
        )
        .unwrap();
        assert!(std::env::var("HOME").is_ok());
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let catalog = BrukCatalog::load_for_project(&repo);
        for provider in ProviderKind::ALL.iter().copied() {
            let bundle = compile_step_context(
                &catalog,
                &agent_step(provider),
                &TemplateContext::default(),
                provider,
                ProjectSandboxMode::WorkspaceWrite,
                None,
                scope(&project, &env),
            )
            .unwrap();
            let names: Vec<&str> = bundle
                .mcp
                .servers
                .iter()
                .map(|server| server.def.name.as_str())
                .collect();
            assert_eq!(names, ["proj", "web"], "{provider:?}");
            let problems: Vec<String> = bundle
                .mcp
                .problems
                .iter()
                .map(factory_types::McpProblem::title)
                .collect();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].contains("'home'") && problems[0].contains("HOME"));
        }
    }

    #[test]
    fn servers_the_agents_tool_lists_rule_out_are_left_out() {
        let temp = TempDir::new().unwrap();
        let repo = mcp_repo(&temp);
        fs::create_dir_all(repo.join(BRUK_CONFIG_DIR).join("agents")).unwrap();
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/reader.md"),
            "---
id: reader
tools:
  allow:
    - Read
    - mcp__web__fetch
---
Read.
",
        )
        .unwrap();
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/no-web.md"),
            "---
id: no-web
tools:
  deny:
    - mcp__web
---
Work.
",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(&repo);
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let names = |agent: &str| {
            let mut step = agent_step(ProviderKind::Codex);
            step.agent = Some(agent.to_owned());
            let bundle = compile_step_context(
                &catalog,
                &step,
                &TemplateContext::default(),
                ProviderKind::Codex,
                ProjectSandboxMode::WorkspaceWrite,
                None,
                scope(&project, &env),
            )
            .unwrap();
            assert_eq!(
                bundle.tools,
                catalog.resolve_agent(agent).unwrap().tools,
                "the bundle keeps the lists for the session"
            );
            bundle
                .mcp
                .servers
                .iter()
                .map(|server| server.def.name.clone())
                .collect::<Vec<_>>()
        };
        // The allow list names one of `web`'s tools and none of `proj`'s.
        assert_eq!(names("reader"), ["web"]);
        assert_eq!(names("no-web"), ["proj"]);
    }

    #[test]
    fn read_only_steps_and_chats_get_only_the_servers_their_agent_or_step_names() {
        let temp = TempDir::new().unwrap();
        let repo = mcp_repo(&temp);
        fs::create_dir_all(repo.join(BRUK_CONFIG_DIR).join("agents")).unwrap();
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/looker.md"),
            "---\nid: looker\nsandbox: read_only\n---\nLook.\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(&repo);
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let compile = |step: &AgentTaskStepDef,
                       default: ProjectSandboxMode,
                       chat: Option<ProjectSandboxMode>| {
            let bundle = compile_step_context(
                &catalog,
                step,
                &TemplateContext::default(),
                ProviderKind::Antigravity,
                default,
                None,
                StepMcpScope {
                    sandbox: chat,
                    ..scope(&project, &env)
                },
            )
            .unwrap();
            let names: Vec<String> = bundle
                .mcp
                .servers
                .iter()
                .map(|server| server.def.name.clone())
                .collect();
            (bundle.sandbox, names, bundle.mcp.unnamed_left_out)
        };
        let step = agent_step(ProviderKind::Antigravity);

        // Workspace write gets every server.
        let (_, names, left_out) = compile(&step, ProjectSandboxMode::WorkspaceWrite, None);
        assert_eq!(names, ["proj", "web"]);
        assert!(left_out.is_empty());
        // Read-only gets none without an `mcp:` list...
        let (sandbox, names, left_out) = compile(&step, ProjectSandboxMode::ReadOnly, None);
        assert_eq!(sandbox, ProjectSandboxMode::ReadOnly);
        assert!(names.is_empty(), "{names:?}");
        assert_eq!(left_out, ["proj", "web"]);
        // ...and the ones it names with one.
        let mut naming = step.clone();
        naming.mcp = vec!["web".to_owned()];
        let (_, names, left_out) = compile(&naming, ProjectSandboxMode::ReadOnly, None);
        assert_eq!(names, ["web"]);
        assert!(left_out.is_empty());

        // An agent that runs read-only gets none either.
        let mut looker = step.clone();
        looker.agent = Some("looker".to_owned());
        let (sandbox, names, _) = compile(&looker, ProjectSandboxMode::WorkspaceWrite, None);
        assert_eq!(sandbox, ProjectSandboxMode::ReadOnly);
        assert!(names.is_empty(), "{names:?}");
        // A chat's own access wins over the agent's, either way.
        let (sandbox, names, _) = compile(
            &looker,
            ProjectSandboxMode::WorkspaceWrite,
            Some(ProjectSandboxMode::WorkspaceWrite),
        );
        assert_eq!(sandbox, ProjectSandboxMode::WorkspaceWrite);
        assert_eq!(names, ["proj", "web"]);
        let (sandbox, names, _) = compile(
            &step,
            ProjectSandboxMode::ReadOnly,
            Some(ProjectSandboxMode::ReadOnly),
        );
        assert_eq!(sandbox, ProjectSandboxMode::ReadOnly);
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn agent_frontmatter_narrows_servers() {
        let temp = TempDir::new().unwrap();
        let repo = mcp_repo(&temp);
        fs::create_dir_all(repo.join(BRUK_CONFIG_DIR).join("agents")).unwrap();
        // `mcp_sources` is from before the project's file became the only source; it's ignored.
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/web.md"),
            "---\nid: web\nmcp:\n  - web\nmcp_sources: project\n---\nBrowse.\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(&repo);
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let mut step = agent_step(ProviderKind::Claude);
        step.agent = Some("web".to_owned());
        let bundle = compile_step_context(
            &catalog,
            &step,
            &TemplateContext::default(),
            ProviderKind::Claude,
            ProjectSandboxMode::WorkspaceWrite,
            None,
            scope(&project, &env),
        )
        .unwrap();
        let names: Vec<&str> = bundle
            .mcp
            .servers
            .iter()
            .map(|s| s.def.name.as_str())
            .collect();
        assert_eq!(names, ["web"]);
        assert!(bundle.mcp.servers[0].required);
    }
}
