use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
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
