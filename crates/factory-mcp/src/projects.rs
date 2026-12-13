use crate::label;
use crate::server::Help;
use factory_storage::storage::inspection::Saved;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

const UNAVAILABLE: &str =
    "Saved data unavailable or unknown project. Check the installed version and project ID.";

pub fn register(help: &mut Help, saved: Saved) {
    let routing = saved.clone();
    help.add(
        "describe_intakes",
        "Explain saved intake evaluation order, assignments and automatic start.",
        move |a: ProjectId| intakes(&routing, a),
    );
    let settings = saved.clone();
    help.add(
        "describe_project",
        "Read project defaults, sandbox, limits and module settings.",
        move |a: ProjectId| describe(&settings, a),
    );
    help.add(
        "list_projects",
        "List registered IDs and names only. Resume after next_after.",
        move |a: List| list(&saved, a),
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    #[schemars(range(min = 0))]
    after: Option<i64>,
}
fn list(saved: &Saved, a: List) -> Result<Value, &'static str> {
    let after = a.after.unwrap_or_default();
    if after < 0 {
        return Err("Use a nonnegative project ID.");
    }
    let rows = saved.projects(after).map_err(|_| UNAVAILABLE)?;
    let next = (rows.len() > 50).then(|| rows[49].id);
    let projects = rows
        .iter()
        .take(50)
        .map(|p| json!({"id": p.id, "name": p.name}))
        .collect::<Vec<_>>();
    Ok(json!({"projects": projects, "next_after": next}))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectId {
    pub project_id: i64,
}

fn describe(saved: &Saved, a: ProjectId) -> Result<Value, &'static str> {
    use factory_config::{ProjectSettings, parallel_steps_at_once, subagents_at_once};
    let s = saved.summary(a.project_id).map_err(|_| UNAVAILABLE)?;
    let defaults = ProjectSettings::empty("", "", "");
    let p = s.settings.as_ref();
    let provider = p.map_or(defaults.default_provider.as_str(), |p| &p.default_provider);
    let parallel = p.and_then(|p| p.max_parallel_steps);
    let subagents = p.and_then(|p| p.max_concurrent_subagents);
    let modules = factory_modules::BUILTIN_MODULE_IDS
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "enabled": s.disabled.as_ref().map(|d| !d.iter().any(|name| name == id))
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "project_id": s.project.id,
        "name": s.project.name,
        "source": if p.is_some() { "saved project" } else { "initial defaults" },
        "provider": matches!(provider, "claude" | "codex" | "antigravity").then_some(provider),
        "sandbox": p.map_or(defaults.sandbox_mode, |p| p.sandbox_mode),
        "isolated_worktrees": p.map_or(defaults.use_isolated_worktrees, |p| p.use_isolated_worktrees),
        "auto_cleanup": p.map_or(defaults.auto_cleanup_worktrees, |p| p.auto_cleanup_worktrees),
        "max_concurrent_runs": p.map_or(defaults.max_concurrent_runs, |p| p.max_concurrent_runs),
        "step_timeout_minutes": p.map_or(defaults.step_timeout_minutes, |p| p.step_timeout_minutes),
        "parallel_steps": {
            "override": parallel,
            "effective": parallel.or(s.app_parallel).map(|n| parallel_steps_at_once(None, None, n))
        },
        "subagents": {
            "override": subagents,
            "effective": subagents.or(s.app_subagents).map(|n| subagents_at_once(None, None, n))
        },
        "modules": modules,
        "locations": ["Project Settings › General","Project Settings › Providers","Project Settings › Agents & limits","Settings › Modules"],
        "scope": "Unset overrides inherit Settings › General. Null effective values and module states are unavailable. Workflow limits can override project limits."
    }))
}

fn intakes(saved: &Saved, a: ProjectId) -> Result<Value, &'static str> {
    let routing = saved.routing(a.project_id).map_err(|_| UNAVAILABLE)?;
    let automatic = routing.auto_start_matching_work && !routing.archived;
    let rules = routing.intakes.iter().enumerate().map(|(i, r)| {
        let assigned = r.assignment();
        json!({
            "order": i + 1,
            "name": label(&r.name),
            "source": routing.source(r),
            "kind": r.kind,
            "enabled": r.enabled,
            "filters": r.filter_count(),
            "workflow": assigned.map(label),
            "suspended": r.suspended,
            "automatic_start_enabled": automatic && r.enabled && !r.suspended && assigned.is_some()
        })
    }).collect::<Vec<_>>();
    Ok(json!({
        "intakes": rules,
        "automatic_start": automatic,
        "archived": routing.archived,
        "location": "Project Settings › Issues & intake",
        "routing": "First eligible enabled match wins for each source and kind. All filters must match. An unassigned match stops routing without a workflow. Suspension and the project switch affect automatic starts. No tracker was queried."
    }))
}
