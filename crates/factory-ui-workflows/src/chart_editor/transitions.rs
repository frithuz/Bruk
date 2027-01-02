//! Ordered transition alternatives at each state or invocation site.
//! Narrow, typed controls are shared by event, completion and timer edges.

use super::*;

pub(super) fn routes(editor: &Editor, state: &str) -> AnyElement {
    let mut form = view()
        .gap(px(14.))
        .child(label(
            "Use a sibling key or a qualified #id as the target. Alternatives run in order.",
        ))
        .child(add_route(editor, state, false));
    for site in sites(editor.document().machine()) {
        if site.kind == Kind::Invoke && &site.state == editor.selected() {
            form = form
                .child(title(format!(
                    "Invocation · {}",
                    site.value["id"].as_str().unwrap_or("missing ID")
                )))
                .child(add_route(editor, &site.pointer, true));
        }
    }
    for edge in &editor.projection().transitions {
        if &edge.from == editor.selected() {
            form = form.child(alternative(editor, edge));
        }
    }
    form.into_element()
}

fn add_route(editor: &Editor, owner: &str, invocation: bool) -> AnyElement {
    let target = signal(String::new());
    let name = signal(String::new());
    let add = |trigger: &'static str, caption: &str| {
        let pointer = owner.to_owned();
        action(&format!("wfe-add{owner}/{trigger}"), caption, move || {
            let trigger = if matches!(trigger, "on" | "after") {
                format!("{trigger}/{}", name.get())
            } else {
                trigger.to_owned()
            };
            model::edit(|e| e.add_transition(&pointer, &trigger, &target.get()))
        })
    };
    let mut form = view()
        .gap(px(7.))
        .child(draft(
            &format!("wfe-target{owner}"),
            "New transition target",
            target,
        ))
        .child(
            view()
                .flex_row()
                .gap(px(5.))
                .child(add("onDone", "Done"))
                .child(add("onError", "Error"))
                .child(add("onTimeout", "Timeout")),
        );
    if !invocation {
        form = form
            .child(draft(
                &format!("wfe-trigger{owner}"),
                "Event name or delay (2s, 1m, named)",
                name,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(5.))
                    .child(add("on", "Event"))
                    .child(add("after", "After"))
                    .child(add("always", "Automatic")),
            );
    }
    let timeout = child(owner, "timeout");
    form = form.child(field(
        editor,
        &timeout,
        "Timeout duration · e.g. 2m",
        Type::Text,
    ));
    if editor.document().authored().pointer(&timeout).is_some() {
        form = form.child(remove(&timeout, "Remove timeout"));
    }
    form.into_element()
}

fn alternative(editor: &Editor, edge: &factory_workflows::projection::Transition) -> AnyElement {
    let at = &edge.pointer;
    let mut form = view()
        .gap(px(7.))
        .pt(px(12.))
        .border_t_1()
        .border_color(palette::border_color())
        .child(title(match &edge.invoke_id {
            Some(id) => format!("{id} · {}", edge.trigger),
            None => edge.trigger.clone(),
        }));
    let mut group = at.as_str();
    let mut first = true;
    if let Some((parent, id)) = at.rsplit_once('/')
        && let Some(array) = editor
            .document()
            .machine()
            .pointer(parent)
            .and_then(Value::as_array)
        && let Ok(index) = id.parse::<usize>()
    {
        group = parent;
        first = index == 0;
        let position = |caption: &str, to: usize| {
            let ptr = at.clone();
            action(&format!("wfe-order{at}/{to}"), caption, move || {
                model::edit(|e| e.reorder_transition(&ptr, to))
            })
        };
        let mut order = view()
            .flex_row()
            .items_center()
            .gap(px(7.))
            .child(label(format!("{} / {}", index + 1, array.len())));
        if index > 0 {
            order = order.child(position("Earlier", index - 1));
        }
        if index + 1 < array.len() {
            order = order.child(position("Later", index + 1));
        }
        form = form.child(order);
    }
    if first
        && let Some((kind, name)) = edge.trigger.split_once('/')
        && matches!(kind, "after" | "on")
    {
        let old = group.to_owned();
        let caption = if kind == "after" {
            "Delay · literal or named"
        } else {
            "Event name"
        };
        form = form.child(label(caption)).child(editor_input(
            &format!("wfe-trigger-key{group}"),
            &format!("{caption} · {name}"),
            name.to_owned(),
            false,
            move |e, next| {
                if next.trim().is_empty() {
                    return Err(e.document().diagnostic(&old, "Enter a trigger name"));
                }
                e.edit(|d| d.rename(&old, next))
            },
        ));
    }
    let target = child(at, "target");
    let target_type = if editor
        .document()
        .machine()
        .pointer(&target)
        .is_some_and(Value::is_array)
    {
        Type::Json
    } else {
        Type::Text
    };
    if let Some(shorthand) = editor
        .document()
        .authored()
        .pointer(at)
        .and_then(Value::as_str)
    {
        let path = at.clone();
        form = form.child(label("Target")).child(editor_input(
            &format!("wfe-field{target}"),
            "Target",
            shorthand.to_owned(),
            false,
            move |e, next| e.set_route_target(&path, next),
        ));
    } else {
        form = form.child(field(editor, &target, "Target", target_type));
    }
    form = form.child(words::field(
        editor,
        &child(at, "description"),
        "When this happens",
    ));
    if !matches!(edge.trigger.as_str(), "choice" | "history") {
        form = form.child(events::attachments(
            editor,
            &format!("{at}/meta/bruk/emit"),
            "On this transition",
        ));
    }
    for problem in editor
        .errors()
        .iter()
        .chain(editor.warnings())
        .filter(|p| p.pointer == *at || p.pointer == group)
    {
        form = form.child(
            text(problem.message.clone())
                .text_size(px(12.))
                .text_color(palette::warning_text()),
        );
    }
    let guard = child(at, "guard");
    if let Some(spec) = editor.document().machine().pointer(&guard) {
        form = form.child(title(spec["type"].as_str().unwrap_or("Guard")));
        match spec["type"].as_str() {
            Some("bruk.when") => {
                form = form.child(field(
                    editor,
                    &format!("{guard}/params/expr"),
                    "Condition · use parentheses to group",
                    Type::Text,
                ));
            }
            Some("bruk.attempts_left") => {
                form = form
                    .child(field(
                        editor,
                        &format!("{guard}/params/field"),
                        "Counter",
                        Type::Text,
                    ))
                    .child(field(
                        editor,
                        &format!("{guard}/params/limit"),
                        "Attempt limit",
                        Type::Integer,
                    ));
            }
            Some("bruk.valid_pick") => {
                form = form.child(field(
                    editor,
                    &format!("{guard}/params/field"),
                    "Result field",
                    Type::Text,
                ));
            }
            Some("bruk.lane_succeeded" | "bruk.lane_failed" | "bruk.has_conflicts") => {}
            _ => {
                form = form.child(field(editor, &guard, "Named guard", Type::Json));
            }
        }
        form = form.child(remove(&guard, "Make fallback"));
    } else {
        let bind = |name: &str, caption: &str, spec: Value| {
            let ptr = guard.clone();
            action(&format!("wfe-{name}{at}"), caption, move || {
                model::edit(|e| e.set(&ptr, spec.clone()))
            })
        };
        form = form.child(label("Fallback · no guard")).child(
            view()
                .flex_row()
                .gap(px(6.))
                .child(bind(
                    "when",
                    "Add condition",
                    json!({"type":"bruk.when","params":{"expr":""}}),
                ))
                .child(bind(
                    "attempts",
                    "Attempts left",
                    json!({"type":"bruk.attempts_left","params":{"field":"attempt","limit":3}}),
                )),
        );
    }
    form.child(regions::policies(editor, edge))
        .child(actions(editor, &child(at, "actions"), "Transition actions"))
        .child(remove(at, "Delete transition"))
        .into_element()
}

fn actions(editor: &Editor, at: &str, heading: &str) -> AnyElement {
    let mut form = view().gap(px(6.)).child(title(heading));
    let key = signal(String::new());
    for site in sites(editor.document().machine()) {
        if site.kind != Kind::Action
            || !(site.pointer == at
                || site
                    .pointer
                    .strip_prefix(at)
                    .is_some_and(|tail| tail.starts_with('/')))
        {
            continue;
        }
        let ptr = &site.pointer;
        let kind = site.value["type"].as_str().unwrap_or("Action");
        form = form.child(label(kind));
        if kind == "bruk.lane" {
            form = form.child(field(
                editor,
                &format!("{ptr}/params/status"),
                "Lane status · ok or failed",
                Type::Text,
            ));
        } else {
            form = form.child(field(
                editor,
                &format!("{ptr}/params/field"),
                "Context field",
                Type::Text,
            ));
        }
        if kind == "bruk.join" {
            form = form.child(field(
                editor,
                &format!("{ptr}/params/policy"),
                "Join policy · all, first, cancel or pick",
                Type::Text,
            ));
        }
        if matches!(kind, "bruk.assign" | "bruk.lane") {
            form = form.child(field(
                editor,
                &format!("{ptr}/params/value"),
                "Value or expression",
                Type::Json,
            ));
        }
        form = form.child(remove(ptr, "Remove action"));
    }
    let mut choices = view().flex_row().gap(px(5.));
    for (action_name, caption) in [
        ("increment", "Increment"),
        ("reset", "Reset"),
        ("assign", "Assign"),
    ] {
        let ptr = at.to_owned();
        choices = choices.child(action(
            &format!("wfe-{action_name}{at}"),
            caption,
            move || model::edit(|e| e.add_action(&ptr, &format!("bruk.{action_name}"), &key.get())),
        ));
    }
    form.child(draft(
        &format!("wfe-action-field{at}"),
        "Context field, e.g. attempt",
        key,
    ))
    .child(choices)
    .child(regions::lane_actions(editor, at))
    .into_element()
}

pub(super) fn state_actions(editor: &Editor, state: &str) -> AnyElement {
    let mut form = view()
        .gap(px(14.))
        .child(actions(editor, &child(state, "entry"), "On entry"))
        .child(actions(editor, &child(state, "exit"), "On exit"))
        .child(title("Workflow delays"));
    for name in editor.document().metadata().delays.keys() {
        let at = child("/meta/bruk/delays", name);
        let mut params = view().gap(px(6.)).child(title(name));
        for (key, caption, ty) in [
            ("field", "Attempt counter", Type::Text),
            ("base_ms", "First retry · ms", Type::Integer),
            ("max_ms", "Maximum · ms", Type::Integer),
            ("jitter", "Jitter · 0 to 1", Type::Number),
        ] {
            params = params.child(field(editor, &format!("{at}/params/{key}"), caption, ty));
        }
        form = form.child(params.child(remove(&at, "Remove delay")));
    }
    let name = signal(String::new());
    let counter = signal(String::new());
    form.child(label(
        "Exponential backoff uses a counter initialized before the first attempt.",
    ))
    .child(draft("wfe-delay-name", "New delay name", name))
    .child(draft("wfe-delay-counter", "Attempt counter", counter))
    .child(action("wfe-delay-add", "Add backoff", move || {
        model::edit(|e| e.add_backoff(&name.get(), &counter.get()))
    }))
    .into_element()
}
