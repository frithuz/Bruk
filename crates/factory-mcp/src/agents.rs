use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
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

use factory_workflows::BrukCatalog;
use std::sync::LazyLock;

static BUILTINS: LazyLock<BrukCatalog> = LazyLock::new(BrukCatalog::builtin_only);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn list(_: Empty) -> Result<Value, &'static str> {
    let agents = BUILTINS
        .effective_agents()
        .iter()
        .map(|a| {
            json!({
            "id":a.id,"canonical_id":a.canonical_id(),"name":a.name,"description":a.description,
            "sandbox":a.sandbox,"origin":a.origin.namespace()
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"agents":agents}))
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
    Ok(
        json!({"id":r.id,"canonical_id":r.canonical_id,"name":r.name,"description":r.description,
 "extends":raw.extends,"lineage":r.lineage,"instructions":r.instructions,"skills":r.skills,"tools":r.tools,
 "sandbox":r.sandbox,"mcp":r.mcp,"subagents":r.subagents,"include_repo_instructions":r.include_repo_instructions,
 "provider":r.provider,"model":r.model,"reasoning_effort":r.reasoning_effort,
 "defaults":"An unset provider or model is chosen by the project or step."}),
    )
}

fn skills(_: Empty) -> Result<Value, &'static str> {
    let skills=BUILTINS.effective_skills().iter().map(|s|json!({
 "id":s.id,"canonical_id":s.canonical_id(),"name":s.name,"description":s.description,"origin":s.origin.namespace()
 })).collect::<Vec<_>>();
    Ok(json!({"skills":skills}))
}

#[test]
fn skill_references_resolve() {
    for s in BUILTINS.effective_skills() {
        assert_eq!(BUILTINS.resolve_skill(&s.canonical_id()), Some(s));
    }
}
