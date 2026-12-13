use super::*;
use factory_workflows::registry::{Site, parameter_port};

pub(super) fn inspector(editor: &Editor, panel: model::Panel) -> AnyElement {
    let mut body = view().p(px(14.)).gap(px(12.));
    let path = editor.selected().clone();
    let Ok(at) = editor.state_pointer(&path) else {
        return body
            .child(label("Repair the YAML to inspect this state."))
            .into_element();
    };
    let mut tabs = view().flex_row().gap(px(5.));
    for (id, caption, to) in [
        ("details", "Details", model::Panel::Details),
        ("transitions", "Transitions", model::Panel::Transitions),
        ("actions", "Actions", model::Panel::Actions),
        ("scope", "Scope", model::Panel::Scope),
    ] {
        let mut tab = action(&format!("wfe-tab-{id}"), caption, move || model::panel(to));
        if panel == to {
            tab = tab
                .bg(palette::card_selected_bg())
                .border_color(palette::card_selected_border());
        }
        tabs = tabs.child(tab);
    }
    body = body.child(title(path_name(&path))).child(tabs);
    match panel {
        model::Panel::Transitions => {
            return body.child(transitions::routes(editor, &at)).into_element();
        }
        model::Panel::Actions => {
            return body
                .child(transitions::state_actions(editor, &at))
                .into_element();
        }
        model::Panel::Scope => return body.child(regions::scope(editor)).into_element(),
        model::Panel::Details => {}
    }
    if path.is_empty() {
        body = body.child(workflow(editor));
    } else {
        let key = path.id().unwrap().to_owned();
        let target = path.clone();
        let initial = path.clone();
        let final_state = editor
            .projection()
            .state(&path)
            .is_some_and(|s| s.kind == StateKind::Final);
        let finish = path.clone();
        let delete = path.clone();
        body = body
            .child(label("State key"))
            .child(editor_input(
                "wfe-state-key",
                key,
                false,
                move |e, value| e.rename_state(&target, value),
            ))
            .child(field(
                editor,
                &format!("{at}/meta/bruk/name"),
                "Display name",
                Type::Text,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(5.))
                    .child(action("wfe-state-initial", "Make initial", move || {
                        model::edit(|e| e.set_initial(&initial))
                    }))
                    .child(action(
                        "wfe-state-final",
                        if final_state {
                            "Unset final"
                        } else {
                            "Mark final"
                        },
                        move || model::edit(|e| e.mark_final(&finish, !final_state)),
                    ))
                    .child(action("wfe-state-remove", "Remove", move || {
                        model::edit(|e| e.remove_state(&delete))
                    })),
            );
    }
    body = body.child(field(
        editor,
        &child(&at, "description"),
        "Description",
        Type::Text,
    ));
    for site in sites(editor.document().machine()) {
        if site.kind == Kind::Invoke && site.state == path {
            body = body.child(invocation(editor, &site));
        }
    }
    body.child(factory_ui_common::module_slots::module_inspector_panels())
        .into_element()
}

fn workflow(editor: &Editor) -> AnyElement {
    let meta = editor.document().metadata();
    let mut form = view()
        .gap(px(9.))
        .child(field(editor, "/meta/bruk/name", "Display name", Type::Text))
        .child(toggle("/meta/bruk/draft", "Draft", meta.draft));
    for (field_name, caption) in [
        ("max_parallel_steps", "Parallel steps"),
        ("max_concurrent_subagents", "Concurrent subagents"),
    ] {
        let at = format!("/meta/bruk/{field_name}");
        form = form.child(field(editor, &at, caption, Type::Integer));
        if editor.document().authored().pointer(&at).is_some() {
            form = form.child(remove(&at, "Use default limit"));
        }
    }
    form = form.child(title("Workflow inputs")).child(label(
        "string · boolean · integer · number · string_list · json · issue · pull_request",
    ));
    for (name, param) in &meta.inputs {
        let at = child("/meta/bruk/inputs", name);
        let ty = parameter_port(name, param)
            .map(|p| p.value_type)
            .unwrap_or(Type::Json);
        let mut input = view()
            .gap(px(7.))
            .child(title(name))
            .child(field(editor, &child(&at, "type"), "Type", Type::Text))
            .child(toggle(&child(&at, "required"), "Required", param.required))
            .child(field(
                editor,
                &child(&at, "description"),
                "Description",
                Type::Text,
            ))
            .child(field(editor, &child(&at, "default"), "Default", ty));
        if param.default.is_some() {
            input = input.child(remove(&child(&at, "default"), "Remove default"));
        }
        form = form.child(input.child(remove(&at, "Remove input")));
    }
    let name = signal(String::new());
    form.child(draft("wfe-input-name", "New input name", name))
        .child(action("wfe-add-input", "Add input", move || {
            model::edit(|e| {
                let name = name.get();
                let at = child("/meta/bruk/inputs", &name);
                if name.trim().is_empty() || e.document().authored().pointer(&at).is_some() {
                    return Err(e.document().diagnostic(&at, "Choose a distinct input name"));
                }
                e.set(&at, json!({"type":"string"}))
            })
        }))
        .into_element()
}

fn invocation(editor: &Editor, site: &Site<'_>) -> AnyElement {
    let pointer = &site.pointer;
    let src = site.value["src"].as_str().unwrap_or_default();
    let id = site.value["id"].as_str().unwrap_or_default().to_owned();
    let rename = pointer.clone();
    let mut body = view()
        .gap(px(8.))
        .pt(px(10.))
        .border_t_1()
        .border_color(palette::border_color())
        .child(title(src))
        .child(label("Invocation ID"))
        .child(editor_input(
            &format!("wfe-field{pointer}/id"),
            id,
            false,
            move |e, value| e.rename_invocation(&rename, value),
        ))
        .child(field(editor, &child(pointer, "src"), "Source", Type::Text))
        .child(field(
            editor,
            &child(pointer, "description"),
            "Description",
            Type::Text,
        ));
    let descriptor = editor.registry().resolve(src);
    let inputs = &site.value["input"];
    let input = child(pointer, "input");
    match descriptor {
        Ok(d) => {
            if let Operation::Composite(name) = &d.operation {
                body = body.child(regions::inspect_composite(pointer, name));
            }
            body = body.child(title("Arguments"));
            for (name, arg) in &d.inputs {
                let at = child(&input, name);
                let mut caption =
                    format!("{} · {}", arg.port.label, arg.port.value_type.describe());
                if arg.port.required {
                    caption.push_str(" · required");
                }
                if let Some(default) = &arg.default {
                    caption.push_str(&format!(" · default {default}"));
                }
                body = body.child(field(editor, &at, &caption, arg.port.value_type));
                if arg.binding == factory_workflows::registry::Binding::Expression {
                    body = body.child(regions::output_picker(editor, site, &at));
                }
                if !arg.port.description.is_empty() {
                    body = body.child(label(&arg.port.description));
                }
                if inputs.get(name).is_some() && !arg.port.required {
                    body = body.child(remove(&at, "Unset argument"));
                }
            }
            if !d.outputs.is_empty() {
                body = body.child(title("Outputs"));
                for (name, output) in &d.outputs {
                    body = body.child(label(format!(
                        "{} · {}",
                        name,
                        output.value_type.describe()
                    )));
                }
            }
        }
        Err(ref message) => {
            body = body.child(label(message));
        }
    }
    if let Some(args) = inputs.as_object() {
        for name in args.keys() {
            if descriptor
                .as_ref()
                .is_ok_and(|d| d.inputs.contains_key(name))
            {
                continue;
            }
            let at = child(&input, name);
            body = body
                .child(field(editor, &at, name, Type::Json))
                .child(remove(&at, "Remove argument"));
        }
    }
    body.child(remove(pointer, "Remove invocation"))
        .into_element()
}
