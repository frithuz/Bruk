use crate::server::Help;
use factory_storage::storage::inspection::Saved;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

const UNAVAILABLE: &str =
    "Saved data unavailable or unknown project. Check the installed version and project ID.";

pub fn register(help: &mut Help, saved: Saved) {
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
        .map(|p| json!({"id":p.id,"name":p.name}))
        .collect::<Vec<_>>();
    Ok(json!({"projects":projects,"next_after":next}))
}
