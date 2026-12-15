//! Scope changes are explicit. Moving a subtree repairs incoming and
//! outgoing links. Duplicating work leaves consumers of the original alone.

use super::*;
use factory_ui_common::controls::select;
use factory_workflows::{projection::Transition, registry::Site};
use nsh_base::{SelectItem, SelectValue};

fn destination(editor: &Editor, target: &str) -> Result<NodePath, Diagnostic> {
    let path = if target == "/" {
        NodePath::new()
    } else {
        target.parse().map_err(|_| {
            editor
                .document()
                .diagnostic("", "Choose a qualified destination path")
        })?
    };
    editor.state_pointer(&path)?;
    Ok(path)
}

fn destinations(editor: &Editor, id: &str, value: Signal<String>) -> AnyElement {
    let paths = editor
        .projection()
        .states
        .iter()
        .map(|s| {
            if s.path.is_empty() {
                "/".into()
            } else {
                s.path.to_string()
            }
        })
        .collect::<Vec<String>>();
    let options = paths.into_iter().map(|p| (p.clone(), p)).collect();
    picker(id, "Destination state", options, move |next| {
        value.set(next.to_owned())
    })
}

pub(super) fn picker(
    id: &str,
    caption: &str,
    options: Vec<(String, String)>,
    apply: impl Fn(&str) + 'static,
) -> AnyElement {
    if options.is_empty() {
        return view().into_element();
    }
    let accessible_name = caption.to_owned();
    let caption = caption.to_owned();
    let value = signal(String::new());
    let trigger = view()
        .p(px(6.))
        .rounded(px(5.))
        .bg(palette::control_bg())
        .flex_row()
        .gap(px(6.))
        .child(
            text(move || {
                if value.get().is_empty() {
                    caption.clone()
                } else {
                    value.get()
                }
            })
            .shrink_and_truncate()
            .text_size(px(12.))
            .text_color(palette::text_primary()),
        )
        .child(label("⌄"));
    select().test_id(id).accessibility_label(accessible_name).w_full()
        .items(move||options.iter().map(|(id,label)|SelectItem::new(id.clone(),label.clone())).collect::<Vec<_>>())
        .value(move||SelectValue::from(value.get()))
        .on_change(move|v:&Option<SharedString>|if let Some(key)=v.as_deref() {value.set(key.to_owned());apply(key)})
        .cover(false).placement(Placement::Bottom).align(Align::Start).offset(px(4.))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger).into_element()
}

pub(super) fn scope(editor: &Editor) -> AnyElement {
    let path = editor.selected().clone();
    let state = editor.projection().state(&path).unwrap();
    let parallel = state.kind == StateKind::Parallel;
    let key = signal(String::new());
    let mut form =
        view()
            .gap(px(9.))
            .child(title(if parallel { "Regions" } else { "Child states" }));
    if matches!(
        state.kind,
        StateKind::Atomic | StateKind::Compound | StateKind::Parallel
    ) {
        let group = path.clone();
        let add = |initial: bool| {
            let scope = path.clone();
            action(
                if initial {
                    "wfe-child-initial"
                } else {
                    "wfe-child"
                },
                if initial { "Add initial" } else { "Add child" },
                move || model::edit(|e| e.add_state(&scope, &key.get(), initial)),
            )
        };
        let mut buttons = view().flex_row().gap(px(6.)).child(add(false));
        if !parallel {
            buttons = buttons.child(add(true));
        }
        form = form
            .child(draft("wfe-child-name", "Child key", key))
            .child(buttons)
            .child(action(
                "wfe-parallel",
                if parallel {
                    "Convert to group"
                } else if state.initial.is_some() {
                    "Convert to parallel · clear initial"
                } else {
                    "Run children in parallel"
                },
                move || model::edit(|e| e.set_parallel(&group, !parallel)),
            ));
    }
    for child in editor.projection().children(&path) {
        let target = child.path.clone();
        let name = if Some(&target) == state.initial.as_ref() {
            format!("Initial · {target}")
        } else {
            target.to_string()
        };
        form = form.child(action(&format!("wfe-goto-{target}"), &name, move || {
            model::select(target.clone())
        }));
    }
    if !path.is_empty() {
        let dest = signal(String::new());
        let current = path.clone();
        form = form
            .child(title("Move state"))
            .child(destinations(editor, "wfe-move-to", dest))
            .child(action("wfe-move", "Move into destination", move || {
                model::edit(|e| {
                    let next = destination(e, &dest.get())?;
                    e.move_state(&current, &next)
                })
            }));
    }
    for s in sites(editor.document().machine()) {
        if s.kind != Kind::Invoke || s.state != path {
            continue;
        }
        let dest = signal(String::new());
        let new_id = signal(String::new());
        let owner = s.pointer;
        let id = s.value["id"].as_str().unwrap_or_default();
        form = form.child(title(format!("Copy {id}"))).child(label(
            "The copy includes its transitions. References to the original stay bound to it.",
        ));
        for reference in editor.consumers(id) {
            form = form.child(label(format!("Used at {reference}")));
        }
        form = form
            .child(destinations(editor, &format!("wfe-copy-to{owner}"), dest))
            .child(draft(
                &format!("wfe-copy-id{owner}"),
                "New invocation ID",
                new_id,
            ))
            .child(action(
                &format!("wfe-copy{owner}"),
                "Copy into destination",
                move || {
                    model::edit(|e| {
                        let target = destination(e, &dest.get())?;
                        e.copy_invocation(&owner, &target, &new_id.get())
                    })
                },
            ));
    }
    form.into_element()
}

pub(super) fn inspect_composite(at: &str, reference: &str) -> AnyElement {
    let show = signal(String::new());
    let name = reference.to_owned();
    view()
        .gap(px(6.))
        .child(action(
            &format!("wfe-composite{at}"),
            "Inspect composite",
            move || {
                if !show.get().is_empty() {
                    show.set(String::new());
                    return;
                }
                let catalog = store::active_chart_catalog();
                show.set(catalog.composite(&name).map_or_else(
                    || format!("Unavailable composite {name}"),
                    |entry| entry.document.source().to_owned(),
                ));
            },
        ))
        .child(when(
            move || !show.get().is_empty(),
            move || {
                scroll().max_h(px(260.)).child(
                    text(move || show.get())
                        .test_id("wfe-composite-preview")
                        .app_class("font-mono")
                        .text_size(px(11.))
                        .text_color(palette::text_secondary()),
                )
            },
        ))
        .into_element()
}

pub(super) fn output_picker(editor: &Editor, site: &Site<'_>, at: &str) -> AnyElement {
    let mut ports = Vec::new();
    for other in sites(editor.document().machine()) {
        if other.kind != Kind::Invoke || other.pointer == site.pointer {
            continue;
        }
        let Some(id) = other.value["id"].as_str() else {
            continue;
        };
        let Ok(d) = editor
            .registry()
            .resolve(other.value["src"].as_str().unwrap_or_default())
        else {
            continue;
        };
        for (key, port) in &d.outputs {
            ports.push((
                format!("{{{{ steps[{}][{}] }}}}", json!(id), json!(key)),
                format!("{id}.{key} · {}", port.value_type.describe()),
            ));
        }
    }
    let ptr = at.to_owned();
    picker(
        &format!("wfe-map{at}"),
        "Bind an invocation output",
        ports,
        move |value| model::edit(|e| e.set(&ptr, json!(value))),
    )
}

pub(super) fn lane_actions(editor: &Editor, at: &str) -> AnyElement {
    let mut form = view().gap(px(6.));
    let state = editor.projection().state(editor.selected()).unwrap();
    if state.kind == StateKind::Final
        && at.ends_with("/entry")
        && editor
            .projection()
            .states
            .iter()
            .any(|s| s.kind == StateKind::Parallel && state.path.is_within(&s.path))
    {
        let mut outcomes = view().flex_row().gap(px(6.));
        for (status, name) in [("ok", "Lane succeeded"), ("failed", "Lane failed")] {
            let ptr = at.to_owned();
            outcomes = outcomes.child(action(&format!("wfe-lane-{status}"), name, move || {
                model::edit(|e| {
                    e.add_policy_action(&ptr,
                json!({"type":"bruk.lane","params":{"status":status,"value":"{{ event.output }}"}}))
                })
            }));
        }
        form = form.child(outcomes);
    }
    form.into_element()
}

pub(super) fn policies(editor: &Editor, edge: &Transition) -> AnyElement {
    let ptr = &edge.pointer;
    let mut form = view().gap(px(5.));
    let state = editor.projection().state(&edge.from).unwrap();
    let action_at = child(ptr, "actions");
    let add = |id: &str, caption: &str, spec: Value| {
        let at = action_at.clone();
        action(&format!("wfe-{id}{ptr}"), caption, move || {
            model::edit(|e| e.add_policy_action(&at, spec.clone()))
        })
    };
    let guard = |name: &str, caption: &str, spec: Value| {
        let at = child(ptr, "guard");
        action(&format!("wfe-{name}{ptr}"), caption, move || {
            model::edit(|e| e.set(&at, spec.clone()))
        })
    };
    if state.kind == StateKind::Parallel && edge.invoke_id.is_none() {
        if edge.trigger == "always" && edge.guard.is_none() {
            form = form
                .child(guard(
                    "lane-success",
                    "On first success",
                    json!({"type":"bruk.lane_succeeded"}),
                ))
                .child(guard(
                    "lane-failed",
                    "On first failure",
                    json!({"type":"bruk.lane_failed"}),
                ));
        }
        if matches!(edge.trigger.as_str(), "always" | "onDone") {
            form = form.child(label("Publish joined lanes to a context field"));
            for (policy, caption) in [
                ("all", "Join all"),
                ("first", "Keep first success"),
                ("cancel", "Cancel on failure"),
                ("pick", "Pick after joining"),
            ] {
                form = form.child(add(
                    &format!("join-{policy}"),
                    caption,
                    json!({"type":"bruk.join","params":{"policy":policy,"field":"result"}}),
                ));
            }
        }
    }
    if let Some(id) = &edge.invoke_id
        && edge.trigger == "onDone"
    {
        let site = sites(editor.document().machine())
            .into_iter()
            .find(|s| s.kind == Kind::Invoke && s.value["id"] == *id);
        match site.and_then(|s| s.value["src"].as_str()) {
            Some("bruk.agent" | "bruk.gate") => {
                if edge.guard.is_none() {
                    form = form.child(guard(
                        "valid-pick",
                        "Check lane choice",
                        json!({"type":"bruk.valid_pick","params":{"field":"result"}}),
                    ));
                }
                form = form.child(add(
                    "pick",
                    "Keep selected lane",
                    json!({"type":"bruk.pick","params":{"field":"result"}}),
                ));
            }
            Some("bruk.merge") if edge.guard.is_none() => {
                form = form.child(guard(
                    "conflicts",
                    "Route merge conflicts",
                    json!({"type":"bruk.has_conflicts"}),
                ));
            }
            Some("bruk.verify_resolution") if edge.guard.is_none() => {
                form = form.child(guard(
                    "resolved",
                    "Continue if resolved",
                    json!({"type":"bruk.when","params":{"expr":"event.output.resolved == true"}}),
                ));
            }
            _ => {}
        }
    }
    form.into_element()
}
