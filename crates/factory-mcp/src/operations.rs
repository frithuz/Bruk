use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add("list_operations","List shipped invoke.src names. Filter by kind (builtin, module, composite) or owner namespace.",list);
}

use factory_workflows::{
    catalog::{Catalog, builtins},
    registry::{Operation, Registry},
};
use std::sync::LazyLock;

pub fn registry() -> Registry {
    let mut registry = Registry::default();
    for module in factory_modules::offline_builtin_modules() {
        let manifest = module.manifest();
        for step in module.step_handlers() {
            registry
                .module(
                    manifest.id.clone(),
                    &step.descriptor(),
                    &manifest.capabilities,
                )
                .expect("valid shipped step");
        }
    }
    registry
}

pub static OFFLINE: LazyLock<Catalog> =
    LazyLock::new(|| Catalog::load(None, &builtins(), &[], registry()));

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Filter {
    kind: Option<String>,
    namespace: Option<String>,
}
fn list(a: Filter) -> Result<Value, &'static str> {
    let operations = OFFLINE
        .registry
        .iter()
        .filter_map(|d| {
            let (kind, owner) = match &d.operation {
                Operation::Module(id, _) => ("module", id.as_str()),
                Operation::Composite(id) => {
                    if d.src.strip_prefix("composite/") == Some(id.as_str()) {
                        return None;
                    }
                    ("composite", id.split('/').next()?)
                }
                _ => ("builtin", "bruk"),
            };
            if a.kind.as_deref().is_some_and(|k| k != kind)
                || a.namespace.as_deref().is_some_and(|n| n != owner)
            {
                return None;
            }
            Some(json!({"src":d.src,"title":d.title,"kind":kind,"owner":owner}))
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"scope":"Shipped operations only. No installation or credential checks.","operations":operations}),
    )
}
