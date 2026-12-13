use crate::server::Help;
use factory_workflows::{
    catalog::{Catalog, builtins},
    registry::{Operation, Registry},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub fn register(help: &mut Help) {
    help.add(
        "describe_operation",
        "Read an invocation contract, binding rules and possible effects.",
        describe,
    );
    help.add(
        "list_operations",
        "List shipped invoke.src names. Filter by kind (builtin, module, composite) or owner namespace.",
        list,
    );
}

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
            Some(json!({"src": d.src, "title": d.title, "kind": kind, "owner": owner}))
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "scope": "Shipped operations only. No installation or credential checks.",
        "operations": operations
    }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Source {
    src: String,
}

pub fn effects(d: &factory_workflows::registry::Descriptor) -> Value {
    let condition = match d.operation {
        Operation::Shell => {
            Some("writes defaults to true. Setting it false does not sandbox the command.")
        }
        Operation::VerifyResolution => Some("Writes when keep is supplied."),
        Operation::Composite(_) => Some("Depends on the operations reached inside the composite."),
        _ => None,
    };
    json!({
        "writes": d.writes,
        "condition": condition,
        "capabilities": d.capabilities,
        "operation": d.operation
    })
}

fn describe(a: Source) -> Result<Value, &'static str> {
    let d = OFFLINE.registry.resolve(&a.src).map_err(
        |_| "Unknown shipped source. Check list_operations or your project definitions.",
    )?;
    Ok(json!({
        "src": d.src,
        "title": d.title,
        "inputs": d.inputs,
        "outputs": d.outputs,
        "errors": d.error_fields(),
        "binding_rules": {
            "Literal": "No interpolation",
            "Expression": "Accepts literals and templates. A single expression retains its type.",
            "Command": "Use literal code or one trusted text input. Pass other values through env."
        },
        "effects": effects(d)
    }))
}
