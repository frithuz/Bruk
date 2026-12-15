//! These private emissions run only on selected alternatives. Never feed
//! a binding error into the interpreter's ordinary expression failure path.
use super::{
    compile::code,
    scope::{Scope, with_action},
};
use crate::{
    events::{BindingPolicy, OccurrenceKind},
    machine::Bindings,
    projection::Projection,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

pub(super) fn instrument(
    kind: OccurrenceKind,
    policy: &Arc<dyn BindingPolicy>,
    view: &Arc<Projection>,
    scopes: &BTreeMap<String, Scope>,
    chart: &mut Value,
    bindings: &mut Bindings,
) {
    // Prepending in reverse preserves the author's order.
    for (index, attachment) in view
        .attachments
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, a)| a.kind == kind)
    {
        let key = format!("observation/{index}");
        let action = json!({"type":"@xstate.emit","event":code(&key)});
        let scope = scopes[&attachment.state.to_string()].clone();
        let target = chart.pointer_mut(&attachment.target).unwrap();
        match kind {
            OccurrenceKind::Transition => with_action(&mut target["actions"], &action, true),
            OccurrenceKind::Completion => {
                // scope::instrument has supplied a fallback for the case
                // where no authored guard accepted the result.
                let done = &mut target["onDone"];
                if let Some(items) = done.as_array_mut() {
                    for item in items {
                        with_action(&mut item["actions"], &action, true);
                    }
                } else {
                    with_action(&mut done["actions"], &action, true);
                }
            }
        }
        let view = view.clone();
        let policy = policy.clone();
        bindings.expr(key, move |raw, event, _| {
            let attachment = &view.attachments[index];
            if !policy.allows(&attachment.name) {
                return Ok(Value::Null);
            }
            let fields = attachment.evaluate(&scope.read(raw, event));
            // A transition can leave and immediately re-enter a parallel
            // state. Read this occurrence's visit before the next entry.
            Ok(
                json!({"type":"bruk.observation","index":index,"fields":fields,
                "visit":scope.lane_visit(raw)}),
            )
        });
    }
}
