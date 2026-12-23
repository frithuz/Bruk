use crate::server::Help;
use factory_workflows::BrukCatalog;
use factory_workflows::included_files::normalize_included_path;
use factory_workflows::{AgentDef, CatalogError, DefinitionOrigin, validate_identifier};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub fn register(help: &mut Help) {
    help.add(
        "validate_agent",
        "Validate agent Markdown and ignored keys. fallback_id is an identifier, never a file.",
        validate,
    );
    help.add(
        "list_builtin_skills",
        "List canonical and short skill IDs from Bruk's embedded catalog.",
        skills,
    );
    help.add(
        "describe_agent",
        "Read a shipped agent's resolved instructions and policy by short or builtin/ ID.",
        describe,
    );
    help.add(
        "list_builtin_agents",
        "List embedded agent definitions, independent of installed providers.",
        list,
    );
}

pub static BUILTINS: LazyLock<BrukCatalog> = LazyLock::new(BrukCatalog::builtin_only);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn list(_: Empty) -> Result<Value, &'static str> {
    let agents = BUILTINS
        .effective_agents()
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "canonical_id": a.canonical_id(),
                "name": a.name,
                "description": a.description,
                "sandbox": a.sandbox,
                "origin": a.origin.namespace()
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"agents": agents}))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Agent {
    id: String,
}

fn describe(a: Agent) -> Result<Value, &'static str> {
    let raw = BUILTINS
        .raw_agent(&a.id)
        .ok_or("Unknown built-in agent. Use list_builtin_agents.")?;
    let r = BUILTINS
        .resolve_agent(&raw.canonical_id())
        .map_err(|_| "Cannot resolve built-in inheritance.")?;
    Ok(json!({
        "id": r.id,
        "canonical_id": r.canonical_id,
        "name": r.name,
        "description": r.description,
        "extends": raw.extends,
        "lineage": r.lineage,
        "instructions": r.instructions,
        "include_files": r.include_files,
        "skills": r.skills,
        "tools": r.tools,
        "sandbox": r.sandbox,
        "mcp": r.mcp,
        "subagents": r.subagents,
        "include_repo_instructions": r.include_repo_instructions,
        "provider": r.provider,
        "model": r.model,
        "reasoning_effort": r.reasoning_effort,
        "defaults": "An unset provider or model is chosen by the project or step."
    }))
}

fn skills(_: Empty) -> Result<Value, &'static str> {
    let skills = BUILTINS
        .effective_skills()
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "canonical_id": s.canonical_id(),
                "name": s.name,
                "description": s.description,
                "origin": s.origin.namespace()
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"skills": skills}))
}

#[test]
fn skill_references_resolve() {
    for s in BUILTINS.effective_skills() {
        assert_eq!(BUILTINS.resolve_skill(&s.canonical_id()), Some(s));
    }
}

#[test]
fn included_files_are_only_checked_for_their_paths() {
    let check = |path: &str| {
        validate(Draft {
            markdown: format!("---\ninclude_files: [{path}]\n---\nText."),
            fallback_id: None,
        })
        .unwrap()
    };
    let fine = check("docs/style.md");
    assert_eq!(fine["valid"], true);
    assert_eq!(fine["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(check("../style.md")["valid"], false);
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Draft {
    markdown: String,
    fallback_id: Option<String>,
}

pub fn parse(
    markdown: &str,
    fallback: Option<&str>,
) -> Result<(AgentDef, Vec<String>), &'static str> {
    let id = fallback.unwrap_or("draft");
    validate_identifier(id)
        .map_err(|_| "Use a lowercase fallback ID with letters, digits, hyphens or underscores.")?;
    if markdown.len() > 65536 {
        return Err("Agent exceeds 65536 bytes.");
    }
    AgentDef::parse_markdown_and_unknown_keys(
        id,
        markdown,
        DefinitionOrigin::Project {
            file_path: Default::default(),
        },
        "draft",
    )
    .map_err(|e| match e {
        CatalogError::InvalidIdentifier(_) => {
            "Use a lowercase agent ID with letters, digits, hyphens or underscores."
        }
        CatalogError::Frontmatter { .. } => "Close the front matter with --- on its own line.",
        CatalogError::YamlParse { .. } => {
            let (yaml, _) = factory_workflows::definitions::split_frontmatter(markdown, "draft")
                .unwrap_or_default();
            if serde_saphyr::from_str::<Value>(&yaml).is_err() {
                "Invalid YAML syntax in front matter."
            } else {
                "Invalid agent fields. Check sandbox, provider, tool lists and field types."
            }
        }
        _ => "Invalid agent definition.",
    })
}

fn validate(a: Draft) -> Result<Value, &'static str> {
    let (agent, unknown) = match parse(&a.markdown, a.fallback_id.as_deref()) {
        Ok(result) => result,
        Err(message) => return Ok(json!({"valid": false, "errors": [message], "warnings": []})),
    };
    let mut warnings = unknown
        .iter()
        .map(|k| format!("Ignored key: {k}"))
        .collect::<Vec<_>>();
    let mut errors = vec![];
    for (name, exists) in agent
        .skills
        .iter()
        .map(|s| (s, BUILTINS.resolve_skill(s).is_some()))
        .chain(
            agent
                .extends
                .iter()
                .chain(&agent.subagents)
                .map(|s| (s, BUILTINS.raw_agent(s).is_some())),
        )
    {
        if !exists {
            if name.starts_with("builtin/") {
                errors.push("Unknown built-in reference. Check the agent and skill directories.");
            } else {
                warnings.push("Reference needs project context.".into())
            }
        }
    }
    if !agent.include_files.is_empty() {
        warnings.push("Included files are read from the project and weren't checked here.".into());
        if agent
            .include_files
            .iter()
            .any(|path| normalize_included_path(path).is_err())
        {
            errors.push("Included files need paths from the project folder, like docs/style.md.");
        }
    }
    if let Ok(r) = BUILTINS.resolve_agent_draft(&agent) {
        warnings.extend(r.notices);
    }
    Ok(json!({
        "valid": errors.is_empty(),
        "id": agent.id,
        "errors": errors,
        "warnings": warnings
    }))
}
