//! Just-in-time per-step context bundler.
//!
//! Ensures every agent step receives **only** the context required for the action at hand:
//! - Only the step's resolved agent (with additive `extends` applied)
//! - Only the skills explicitly referenced by that agent or step
//! - Only the subagents explicitly declared by that agent, each with what its own session needs
//! - Only the project's MCP servers the agent and step allow, checked before the session opens,
//!   less any the agent's tool lists keep it from entirely (a server the agent or step names counts
//!   as allowed, so only a deny rule keeps one of those out)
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
use factory_types::{AgentProviderId, ProjectId, ProjectSandboxMode};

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
    /// A declared subagent's `skills:` names a skill the catalog doesn't have: it fails the step
    /// or chat turn as one of the agent's or step's own would.
    #[error("skill '{skill}' referenced by subagent '{subagent}' was not found in catalog")]
    SubagentSkillNotFound { subagent: String, skill: String },
}

/// Template variable values available when rendering a workflow step prompt or command. A run
/// that stops before a step saves it, so it renders the same once the run resumes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateContext {
    /// The statechart has already evaluated every input. Never interpret its
    /// result as more expressions.
    #[serde(skip)]
    pub bound: bool,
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
        if self.bound {
            return template.to_owned();
        }
        let mut out = String::with_capacity(template.len());
        for piece in TemplatePieces::new(template) {
            match piece {
                TemplatePiece::Text(text) => out.push_str(text),
                TemplatePiece::Expression(expr) => {
                    if let Some(value) = self.lookup(expr) {
                        out.push_str(&value);
                    }
                }
            }
        }
        out
    }

    fn lookup(&self, expr: &str) -> Option<String> {
        match TemplateRef::parse(expr) {
            TemplateRef::Input(key) => self.inputs.get(key).cloned(),
            TemplateRef::StepOutput(key) => self.step_outputs.get(key).cloned(),
            TemplateRef::LoopAttempt => self.loop_attempt.map(|n| n.to_string()),
            TemplateRef::LoopPrevious(key) => self.loop_previous.get(key).cloned(),
        }
    }
}

/// What a `{{ }}` expression reads, as [`TemplateContext::render`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateRef<'a> {
    /// A run or composite input: `inputs.<key>`, or a bare `<key>`.
    Input(&'a str),
    /// `steps.<step>.<field>`.
    StepOutput(&'a str),
    /// `loop.attempt`.
    LoopAttempt,
    /// `loop.previous.<step>.<field>`.
    LoopPrevious(&'a str),
}

impl<'a> TemplateRef<'a> {
    /// Reads `expr`, the trimmed text between `{{` and `}}`. Anything that isn't a step, a loop or
    /// an `inputs.` reference looks up the input with that whole name.
    pub fn parse(expr: &'a str) -> Self {
        if let Some(key) = expr.strip_prefix("inputs.") {
            return Self::Input(key.trim());
        }
        if let Some(key) = expr.strip_prefix("steps.") {
            return Self::StepOutput(key.trim());
        }
        if expr == "loop.attempt" {
            return Self::LoopAttempt;
        }
        if let Some(key) = expr.strip_prefix("loop.previous.") {
            return Self::LoopPrevious(key.trim());
        }
        Self::Input(expr)
    }
}

/// Whether the run input `key` holds text from outside the workflow: the run's prompt and the
/// task's title (`run.title`), which carry the issue's title when the run is for an issue, or
/// anything about the issue.
pub fn is_untrusted_run_input(key: &str) -> bool {
    key == "prompt" || key == "run.title" || key == "issue" || key.starts_with("issue.")
}

/// The trimmed expressions between `{{` and `}}` in `template`, in order, as
/// [`TemplateContext::render`] finds them.
pub fn template_expressions(template: &str) -> impl Iterator<Item = &str> {
    TemplatePieces::new(template).filter_map(|piece| match piece {
        TemplatePiece::Expression(expr) => Some(expr),
        TemplatePiece::Text(_) => None,
    })
}

/// A run of literal text, or the trimmed expression of one `{{ }}`.
enum TemplatePiece<'a> {
    Text(&'a str),
    Expression(&'a str),
}

/// Splits a template into [`TemplatePiece`]s. A `{{` with no `}}` after it is literal text.
struct TemplatePieces<'a> {
    rest: &'a str,
}

impl<'a> TemplatePieces<'a> {
    fn new(template: &'a str) -> Self {
        Self { rest: template }
    }
}

impl<'a> Iterator for TemplatePieces<'a> {
    type Item = TemplatePiece<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let text_len = match self.rest.find("{{") {
            Some(0) => match self.rest[2..].find("}}") {
                Some(end) => {
                    let expr = self.rest[2..2 + end].trim();
                    self.rest = &self.rest[2 + end + 2..];
                    return Some(TemplatePiece::Expression(expr));
                }
                None => self.rest.len(),
            },
            Some(start) => start,
            None => self.rest.len(),
        };
        let (text, rest) = self.rest.split_at(text_len);
        self.rest = rest;
        Some(TemplatePiece::Text(text))
    }
}

/// One resolved subagent exposed strictly to the step that declared it, with what a session of
/// its own needs (BRUK-111): it runs on the step's agent, in the step's working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentContextSpec {
    pub id: String,
    pub canonical_id: String,
    /// Its name, for people (`Reviewer`).
    pub name: String,
    /// What it's for: its description, or else its name.
    pub description: String,
    /// Its instructions and its skills'.
    pub prompt: String,
    /// The model it asks for, which it gets when the step's agent offers it.
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub tools: AgentToolsPolicy,
    /// The step's mode, or the subagent's own when that's narrower: never a wider one.
    pub sandbox: ProjectSandboxMode,
    pub include_repo_instructions: bool,
    /// The MCP servers its `mcp:` list gives it, chosen as a step's are with its own tool lists
    /// and mode.
    #[serde(skip)]
    pub mcp: ResolvedMcpSet,
}

/// Minimal, self-contained context compiled for a single [`AgentTaskStepDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepContextBundle {
    pub step_id: String,
    pub step_name: String,
    pub agent: Option<ResolvedAgent>,
    pub provider: AgentProviderId,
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

/// The agent and model an agent step runs with: the step's own, else its agent definition's
/// (`agent`), else the project's default agent and model override. `None` for the model leaves it
/// to the agent.
pub fn step_provider_and_model(
    step: &AgentTaskStepDef,
    agent: Option<&ResolvedAgent>,
    default_provider: AgentProviderId,
    project_model_override: Option<&str>,
) -> (AgentProviderId, Option<String>) {
    let provider = step
        .provider
        .clone()
        .or_else(|| agent.and_then(|a| a.provider.clone()))
        .unwrap_or(default_provider);
    let model = step
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            agent
                .and_then(|a| a.model.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            project_model_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    (provider, model)
}

/// Compiles the minimal [`StepContextBundle`] for one [`AgentTaskStepDef`].
///
/// Only the step's resolved agent, declared skills (agent + step), and declared subagents
/// are included—never unrelated agents or skills from the catalog.
pub fn compile_step_context(
    catalog: &BrukCatalog,
    step: &AgentTaskStepDef,
    template_ctx: &TemplateContext,
    default_provider: AgentProviderId,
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

    let (provider, model) = step_provider_and_model(
        step,
        resolved_agent.as_ref(),
        default_provider,
        project_model_override,
    );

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
            let sub_sandbox = resolved_sub
                .sandbox
                .map_or(sandbox, |own| sandbox.narrowest(own));
            // Its secret problems show up as the child's own failure, should it be started.
            let (sub_mcp, _) = session_mcp(
                &mcp_scope,
                &resolved_sub.mcp,
                &resolved_sub.tools,
                sub_sandbox,
            );
            let mut sub_sections = Vec::new();
            if !resolved_sub.instructions.trim().is_empty() {
                sub_sections.push(resolved_sub.instructions.trim().to_owned());
            }
            for sub_skill_ref in &resolved_sub.skills {
                let sk = catalog.resolve_skill(sub_skill_ref).ok_or_else(|| {
                    StepContextError::SubagentSkillNotFound {
                        subagent: sub_ref.clone(),
                        skill: sub_skill_ref.clone(),
                    }
                })?;
                if !sk.instructions.trim().is_empty() {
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
                name: resolved_sub.name.clone(),
                description: if resolved_sub.description.is_empty() {
                    resolved_sub.name.clone()
                } else {
                    resolved_sub.description
                },
                prompt: sub_sections.join("\n\n"),
                model: resolved_sub.model,
                reasoning_effort: resolved_sub.reasoning_effort,
                tools: resolved_sub.tools,
                sandbox: sub_sandbox,
                include_repo_instructions: resolved_sub.include_repo_instructions,
                mcp: sub_mcp,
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
    let (mcp, secret_problems) = session_mcp(&mcp_scope, &allowlist, &tools, sandbox);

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

/// The MCP servers a session gets from `mcp_scope`: the project's file, narrowed to the servers
/// `allowlist` (the agent's and step's `mcp:` lists) names when it names any, only the named ones
/// in read-only mode, and less those `tools` keeps the agent from, each checked against the
/// session's environment. Also returns the secret problems found on the way.
fn session_mcp(
    mcp_scope: &StepMcpScope<'_>,
    allowlist: &[String],
    tools: &AgentToolsPolicy,
    sandbox: ProjectSandboxMode,
) -> (ResolvedMcpSet, Vec<SecretProblem>) {
    let mut mcp = resolve_mcp_servers(mcp_scope.project, allowlist);
    mcp.leave_out(mcp_scope.left_out);
    // A read-only step or chat only gets the servers its agent or step names: MCP tools can
    // change things, and not every agent asks before calling one (BRUK-93).
    if sandbox == ProjectSandboxMode::ReadOnly {
        mcp.keep_named_only();
    }
    // A server whose every tool the agent's tool lists rule out doesn't start, whatever the agent:
    // that's how agents that call MCP tools without asking are kept from them (BRUK-92). A server the
    // agent or step names counts as allowed, so only a deny rule keeps it out (BRUK-108). The
    // servers the allow list leaves out, and the named ones a deny rule keeps out, are noted for
    // the session to say so.
    let policy = ToolPolicy::from(tools).allowing_mcp_servers(allowlist);
    let mut denied: Vec<(String, String)> = Vec::new();
    let mut not_allowed: Vec<String> = Vec::new();
    for name in mcp.servers.iter().map(|server| &server.def.name) {
        if let Some(rule) = policy.mcp_server_deny_rule(name) {
            denied.push((name.clone(), rule));
        } else if policy.excludes_mcp_server(name) {
            not_allowed.push(name.clone());
        }
    }
    mcp.leave_out_denied(&denied);
    mcp.leave_out_not_allowed(&not_allowed);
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
    (mcp, secret_problems)
}

/// Default out-of-repo runtime directory for a workflow run step: `<Bruk folder>/runs/<run-id>/`,
/// or the system temp directory when no Bruk folder has been set up.
pub fn default_step_runtime_dir(run_id: &str, step_index: usize) -> PathBuf {
    let base = factory_config::bruk_home::resolve_system_home()
        .map(|home| home.run_dir(run_id))
        .unwrap_or_else(|| std::env::temp_dir().join("bruk-runs").join(run_id));
    base.join(format!("step-{step_index:03}"))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use tempfile::TempDir;

    use super::*;
    use crate::definitions::BRUK_CONFIG_DIR;

    #[test]
    fn render_substitutes_each_kind_of_expression_and_leaves_unclosed_braces() {
        let ctx = TemplateContext {
            bound: false,
            inputs: BTreeMap::from([
                ("prompt".to_owned(), "Fix it".to_owned()),
                ("issue.number".to_owned(), "42".to_owned()),
            ]),
            step_outputs: BTreeMap::from([("plan.output".to_owned(), "Plan".to_owned())]),
            loop_attempt: Some(2),
            loop_previous: BTreeMap::from([("run.stderr".to_owned(), "boom".to_owned())]),
        };
        assert_eq!(
            ctx.render(
                "{{ inputs.prompt }}|{{prompt}}|{{ inputs. prompt }}|{{ issue.number }}|{{ steps.plan.output }}|{{ loop.attempt }}|{{ loop.previous.run.stderr }}|{{ missing }}|{{ inputs.prompt"
            ),
            "Fix it|Fix it|Fix it|42|Plan|2|boom||{{ inputs.prompt"
        );
        assert_eq!(ctx.render("no expressions"), "no expressions");
        assert_eq!(ctx.render(""), "");
    }

    #[test]
    fn template_expressions_are_what_render_substitutes() {
        let found: Vec<&str> =
            template_expressions("a {{ inputs.prompt }} b {{steps.x.output}}{{ }} {{ open")
                .collect();
        assert_eq!(found, ["inputs.prompt", "steps.x.output", ""]);
        assert_eq!(
            TemplateRef::parse("inputs. issue.number"),
            TemplateRef::Input("issue.number")
        );
        assert_eq!(
            TemplateRef::parse("issue.number"),
            TemplateRef::Input("issue.number")
        );
        assert_eq!(
            TemplateRef::parse("steps.a.output"),
            TemplateRef::StepOutput("a.output")
        );
        assert_eq!(TemplateRef::parse("loop.attempt"), TemplateRef::LoopAttempt);
        assert_eq!(
            TemplateRef::parse("loop.previous.a.stdout"),
            TemplateRef::LoopPrevious("a.stdout")
        );
    }

    #[test]
    fn compiles_minimal_step_context_excluding_unrelated_agents_and_skills() {
        let catalog = BrukCatalog::builtin_only();
        let step = AgentTaskStepDef {
            id: "plan".to_owned(),
            name: "Plan".to_owned(),
            agent: Some("planner".to_owned()),
            provider: Some(AgentProviderId::from_static("claude")),
            model: None,
            skills: Vec::new(),
            prompt: "Plan fix for {{ inputs.prompt }}".to_owned(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            mcp: Vec::new(),
            on_failure: None,
        };
        let mut ctx = TemplateContext::default();
        ctx.inputs
            .insert("prompt".to_owned(), "Issue #42 timeout".to_owned());

        let bundle = compile_step_context(
            &catalog,
            &step,
            &ctx,
            AgentProviderId::from_static("claude"),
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

    #[test]
    fn each_declared_subagent_gets_what_its_own_session_needs_never_wider_than_the_step() {
        let temp = TempDir::new().unwrap();
        let repo = mcp_repo(&temp);
        let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("lead.md"),
            "---\nname: Lead\nsandbox: workspace_write\nsubagents: [helper, scout]\nmcp: [web]\n---\nLead.\n",
        )
        .unwrap();
        fs::write(
            agents.join("helper.md"),
            "---\nname: Helper\ndescription: Helps.\nmodel: haiku\nreasoning_effort: low\nsandbox: read_only\ninclude_repo_instructions: false\ntools:\n  allow: [Read]\nmcp: [proj]\nskills: [minimal-diffs]\n---\nYou help.\n",
        )
        .unwrap();
        fs::write(
            agents.join("scout.md"),
            "---\nname: Scout\nsandbox: full_access\n---\nYou scout.\n",
        )
        .unwrap();
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let catalog = BrukCatalog::load_for_project(&repo);
        let mut step = agent_step(AgentProviderId::from_static("claude"));
        step.agent = Some("lead".to_owned());
        let bundle = compile_step_context(
            &catalog,
            &step,
            &TemplateContext::default(),
            AgentProviderId::from_static("claude"),
            ProjectSandboxMode::WorkspaceWrite,
            None,
            scope(&project, &env),
        )
        .unwrap();
        let [helper, scout] = &bundle.subagents[..] else {
            panic!("{:?}", bundle.subagents);
        };
        assert_eq!(helper.name, "Helper");
        assert_eq!(helper.description, "Helps.");
        assert_eq!(helper.model.as_deref(), Some("haiku"));
        assert_eq!(helper.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(helper.sandbox, ProjectSandboxMode::ReadOnly);
        assert!(!helper.include_repo_instructions);
        assert_eq!(helper.tools.allow, ["Read"]);
        assert!(helper.prompt.starts_with("You help."));
        assert!(helper.prompt.contains("## Skill: Minimal Diffs"));
        // Its own `mcp:` list, not the step's.
        let servers: Vec<&str> = helper
            .mcp
            .servers
            .iter()
            .map(|s| s.def.name.as_str())
            .collect();
        assert_eq!(servers, ["proj"]);
        let step_servers: Vec<&str> = bundle
            .mcp
            .servers
            .iter()
            .map(|s| s.def.name.as_str())
            .collect();
        assert_eq!(step_servers, ["web"]);
        // Asked for full access, it gets the step's mode; its description falls back to its name.
        assert_eq!(scout.sandbox, ProjectSandboxMode::WorkspaceWrite);
        assert_eq!(scout.description, "Scout");
        assert!(scout.include_repo_instructions);
    }

    #[test]
    fn a_subagents_unknown_skill_fails_the_step_as_its_parents_own_does() {
        let temp = TempDir::new().unwrap();
        let agents = temp.path().join(BRUK_CONFIG_DIR).join("agents");
        fs::create_dir_all(&agents).unwrap();
        for (id, raw) in [
            ("lead", "---\nname: Lead\nsubagents: [helper]\n---\nLead.\n"),
            (
                "helper",
                "---\nname: Helper\nskills: [minimal-diffs, ghost]\n---\nYou help.\n",
            ),
            (
                "careless",
                "---\nname: Careless\nskills: [ghost]\n---\nCareless.\n",
            ),
        ] {
            fs::write(agents.join(format!("{id}.md")), raw).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(temp.path());
        let compile = |agent: &str| {
            let mut step = agent_step(AgentProviderId::from_static("claude"));
            step.agent = Some(agent.to_owned());
            compile_step_context(
                &catalog,
                &step,
                &TemplateContext::default(),
                AgentProviderId::from_static("claude"),
                ProjectSandboxMode::WorkspaceWrite,
                None,
                StepMcpScope::none(),
            )
        };

        let err = compile("lead").unwrap_err();
        assert!(
            matches!(
                &err,
                StepContextError::SubagentSkillNotFound { subagent, skill }
                    if subagent == "helper" && skill == "ghost"
            ),
            "{err:?}"
        );
        assert_eq!(
            err.to_string(),
            "skill 'ghost' referenced by subagent 'helper' was not found in catalog"
        );
        // The same as the step's agent's own unknown skill.
        assert!(matches!(
            compile("careless").unwrap_err(),
            StepContextError::SkillNotFound(skill) if skill == "ghost"
        ));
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

    fn agent_step(provider: AgentProviderId) -> AgentTaskStepDef {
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
            on_failure: None,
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
        for provider in ["claude", "codex", "antigravity"].map(AgentProviderId::from_static) {
            let bundle = compile_step_context(
                &catalog,
                &agent_step(provider.clone()),
                &TemplateContext::default(),
                provider.clone(),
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
            let mut step = agent_step(AgentProviderId::from_static("codex"));
            step.agent = Some(agent.to_owned());
            let bundle = compile_step_context(
                &catalog,
                &step,
                &TemplateContext::default(),
                AgentProviderId::from_static("codex"),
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
    fn servers_the_agent_or_step_names_start_despite_the_allow_list_unless_denied() {
        let temp = TempDir::new().unwrap();
        let repo = mcp_repo(&temp);
        fs::create_dir_all(repo.join(BRUK_CONFIG_DIR).join("agents")).unwrap();
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/web-reader.md"),
            "---\nid: web-reader\nmcp:\n  - web\ntools:\n  allow:\n    - Read\n---\nRead.\n",
        )
        .unwrap();
        fs::write(
            repo.join(BRUK_CONFIG_DIR).join("agents/no-web.md"),
            "---\nid: no-web\ntools:\n  allow:\n    - Read\n  deny:\n    - mcp__web\n---\nRead.\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(&repo);
        let project = factory_config::mcp::load_project_mcp(&repo);
        let env = mcp_env();
        let compile = |agent: &str, mcp: &[&str]| {
            let mut step = agent_step(AgentProviderId::from_static("claude"));
            step.agent = Some(agent.to_owned());
            step.mcp = mcp.iter().map(|name| (*name).to_owned()).collect();
            let bundle = compile_step_context(
                &catalog,
                &step,
                &TemplateContext::default(),
                AgentProviderId::from_static("claude"),
                ProjectSandboxMode::WorkspaceWrite,
                None,
                scope(&project, &env),
            )
            .unwrap();
            assert_eq!(
                bundle.tools,
                catalog.resolve_agent(agent).unwrap().tools,
                "the bundle keeps the agent's own lists"
            );
            let names: Vec<String> = bundle
                .mcp
                .servers
                .iter()
                .map(|server| server.def.name.clone())
                .collect();
            (
                names,
                bundle.mcp.not_allowed_left_out,
                bundle.mcp.denied_left_out,
            )
        };

        // The built-in implementer's allow list mentions no MCP server, but the step names one.
        let (names, left_out, denied) = compile("implementer", &["proj"]);
        assert_eq!(names, ["proj"]);
        assert!(left_out.is_empty(), "{left_out:?}");
        assert!(denied.is_empty(), "{denied:?}");
        // The agent's own `mcp:` list counts too.
        let (names, left_out, _) = compile("web-reader", &[]);
        assert_eq!(names, ["web"]);
        assert!(left_out.is_empty(), "{left_out:?}");
        // A deny rule about the whole server still keeps it out, named or not, and the session is
        // told which named server it left out, and by which rule.
        let (names, left_out, denied) = compile("no-web", &["web", "proj"]);
        assert_eq!(names, ["proj"]);
        assert!(left_out.is_empty(), "{left_out:?}");
        assert_eq!(
            denied,
            [factory_config::mcp::DeniedMcpServer {
                server: "web".to_owned(),
                rule: "mcp__web".to_owned(),
            }]
        );
        // Without an `mcp:` list, the allow list still leaves out the servers it doesn't
        // mention, and the session is told which.
        let (names, left_out, _) = compile("implementer", &[]);
        assert!(names.is_empty(), "{names:?}");
        assert_eq!(left_out, ["proj", "web"]);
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
                AgentProviderId::from_static("antigravity"),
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
        let step = agent_step(AgentProviderId::from_static("antigravity"));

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
        let mut step = agent_step(AgentProviderId::from_static("claude"));
        step.agent = Some("web".to_owned());
        let bundle = compile_step_context(
            &catalog,
            &step,
            &TemplateContext::default(),
            AgentProviderId::from_static("claude"),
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
