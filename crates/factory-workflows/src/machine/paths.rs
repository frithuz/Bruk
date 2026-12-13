use std::collections::BTreeMap;

use serde_json::Value;

use crate::NodePath;

/// Index a single machine's declarations, independent of reachability or
/// actor creation order. Errors carry the offending YAML field's JSON pointer.
pub fn invocation_paths(chart: &Value) -> Result<BTreeMap<String, NodePath>, (String, String)> {
    let mut index = BTreeMap::new();
    visit(chart, "", &NodePath::new(), &mut index)?;
    Ok(index
        .into_iter()
        .map(|(id, (path, _))| (id, path))
        .collect())
}

fn visit(
    state: &Value,
    pointer: &str,
    path: &NodePath,
    index: &mut BTreeMap<String, (NodePath, String)>,
) -> Result<(), (String, String)> {
    if let Some(invoke) = state.get("invoke") {
        let items = invoke
            .as_array()
            .map_or(std::slice::from_ref(invoke), Vec::as_slice);
        for (i, item) in items.iter().enumerate() {
            let field = if invoke.is_array() {
                format!("{pointer}/invoke/{i}/id")
            } else {
                format!("{pointer}/invoke/id")
            };
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return Err((
                    field,
                    "Each invocation needs an explicit nonempty string id".into(),
                ));
            };
            if id.contains('/') {
                return Err((field, "An invocation id cannot contain '/'".into()));
            }
            if let Some((_, first)) = index.get(id) {
                return Err((
                    field,
                    format!("Duplicate invocation id '{id}', first declared at {first}"),
                ));
            }
            index.insert(id.into(), (path.child(id), field));
        }
    }
    if let Some(states) = state.get("states").and_then(Value::as_object) {
        for (key, child) in states {
            let pointer = format!(
                "{pointer}/states/{}",
                key.replace('~', "~0").replace('/', "~1")
            );
            if key.trim().is_empty() || key.contains('/') {
                return Err((
                    pointer,
                    "A state key must be nonempty and cannot contain '/'".into(),
                ));
            }
            visit(child, &pointer, &path.child(key), index)?;
        }
    }
    Ok(())
}
