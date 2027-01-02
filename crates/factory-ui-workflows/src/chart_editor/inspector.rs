use super::*;
use factory_config::PreferencesTab;
use factory_ui_common::settings_form::{SettingsForm, SettingsFormState};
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
                "Selected state key",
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
            )
            .child(words::section(editor, &at));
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
        .child(toggle("/meta/bruk/draft", "Draft", Some(meta.draft)))
        .child(events::workflow(editor));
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
            .child(
                toggle(&child(&at, "required"), "Required", Some(param.required))
                    .accessibility_label(format!("Required for {name}")),
            )
            .child(field(
                editor,
                &child(&at, "description"),
                "Description",
                Type::Text,
            ))
            .child(field(
                editor,
                &child(&at, "default"),
                &format!("Default for {name}"),
                ty,
            ));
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
            &format!("Invocation ID · {id}"),
            id.clone(),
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
            let module = src
                .strip_prefix("module/")
                .and_then(store::module_step_type);
            let prefix = format!("wfe-module-step-{id}");
            if let Some(info) = &module {
                body = body.child(label(format!("Module · {}", info.module_name)));
                if !info.schema.is_empty() {
                    let args = inputs.as_object().cloned().unwrap_or_default();
                    let step = id.clone();
                    let site_pointer = pointer.clone();
                    let source = src.to_owned();
                    body = body.child(
                        SettingsForm::new(
                            &prefix,
                            info.schema.clone(),
                            args.into_iter().collect(),
                            SettingsFormState::new(),
                        )
                        .stacked()
                        .secret_choices(store::pickable_secrets())
                        .on_manage_secrets(|| store::open_preferences_tab(PreferencesTab::Secrets))
                        .on_change(move |name, change| {
                            model::change_module_input(&site_pointer, &source, &step, name, change);
                        })
                        .render(),
                    );
                }
            }
            let mut heading = false;
            for (name, arg) in &d.inputs {
                if d.accepts_artifacts() && name == "artifacts" {
                    continue;
                }
                if module
                    .as_ref()
                    .is_some_and(|info| info.schema.field(name).is_some())
                {
                    continue;
                }
                if !heading {
                    body = body.child(title("Arguments"));
                    heading = true;
                }
                let at = child(&input, name);
                let mut caption =
                    format!("{} · {}", arg.port.label, arg.port.value_type.describe());
                if arg.port.required {
                    caption.push_str(" · required");
                }
                if let Some(default) = &arg.default {
                    caption.push_str(&format!(" · default {default}"));
                }
                let expression = arg.binding == factory_workflows::registry::Binding::Expression;
                body = body.child(typed_field(
                    editor,
                    &at,
                    &caption,
                    arg.port.value_type,
                    expression,
                ));
                if expression {
                    body = body.child(regions::output_picker(editor, site, &at));
                }
                if !arg.port.description.is_empty() {
                    body = body.child(label(&arg.port.description));
                }
                if inputs.get(name).is_some() && !arg.port.required {
                    body = body.child(remove(&at, "Unset argument"));
                }
            }
            if d.accepts_artifacts() {
                body = body.child(artifacts(editor, site, &child(&input, "artifacts"), d));
            }
            if !d.outputs.is_empty() {
                body = body.child(title("Outputs"));
                let mut outputs = view()
                    .test_id(&format!("wfe-outputs-{id}"))
                    .min_w(px(0.))
                    .gap(px(4.));
                for (name, output) in &d.outputs {
                    outputs = outputs.child(
                        text(format!(
                            "steps.{id}.{name} · {}",
                            output.value_type.describe()
                        ))
                        .shrink_and_truncate_middle()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                    );
                }
                body = body.child(outputs);
            }
        }
        Err(ref message) => {
            body = body.child(
                view()
                    .test_id(&format!("wfe-missing-{id}"))
                    .child(label(message)),
            );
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
    body.child(events::invocation(editor, site))
        .child(remove(pointer, "Remove invocation"))
        .into_element()
}

fn artifacts(
    editor: &Editor,
    site: &Site<'_>,
    at: &str,
    descriptor: &factory_workflows::registry::Descriptor,
) -> AnyElement {
    let gate = descriptor.operation == Operation::Gate;
    let pathless = gate || descriptor.composite_artifacts.is_some();
    let mut body = view().gap(px(6.)).child(title("Local files"));
    for (kind, heading, variable, hint, add) in [
        (
            "outputs",
            "Output files",
            "BRUK_OUTPUT_DIR",
            "Output name",
            "Add output file",
        ),
        (
            "inputs",
            "Input files",
            "BRUK_INPUT_DIR",
            "Input name",
            "Add input file",
        ),
    ] {
        let base = child(at, kind);
        if gate {
            if kind == "outputs" {
                continue;
            }
            body = body.child(label("Files for review"));
        } else if let Some(interface) = &descriptor.composite_artifacts {
            let names = if kind == "outputs" {
                &interface.outputs
            } else {
                &interface.inputs
            };
            for (name, port) in names {
                body = body.child(label(format!("{heading} · {name} · {}", port.media_type)));
            }
            if kind == "outputs" || names.is_empty() {
                continue;
            }
        } else {
            body = body.child(label(format!("{heading} · ${variable}")));
        }
        if let Some(files) = site.value["input"]["artifacts"][kind].as_object() {
            for (name, spec) in files {
                let file = child(&base, name);
                let mut group = view().gap(px(6.)).child(title(name));
                if kind == "inputs" {
                    group = group
                        .child(artifact_picker(editor, site, &file))
                        .child(field(editor, &child(&file, "from"), "Source", Type::Text))
                        .child(field(
                            editor,
                            &child(&file, "version"),
                            "Saved version (optional) · context.field",
                            Type::Text,
                        ));
                    if spec.get("version").is_some() {
                        group = group.child(remove(
                            &child(&file, "version"),
                            "Use latest visible version",
                        ));
                    }
                } else if descriptor.operation == Operation::Agent {
                    let mut replacement = spec.clone();
                    let path = file.clone();
                    let reply = spec["from"] == "reply";
                    let caption = if reply {
                        "Use output file"
                    } else {
                        "Save reply instead"
                    };
                    if let Some(map) = replacement.as_object_mut() {
                        if reply {
                            map.remove("from");
                            map.insert("path".into(), json!(name));
                        } else {
                            map.remove("path");
                            map.insert("from".into(), json!("reply"));
                        }
                        group = group.child(action(
                            &format!("wfe-file-reply{file}"),
                            caption,
                            move || model::edit(|editor| editor.set(&path, replacement.clone())),
                        ));
                    }
                    if reply {
                        group = group.child(label("Reply stays out of telemetry"));
                    }
                }
                if !pathless && spec["from"] != "reply" {
                    group = group.child(field(
                        editor,
                        &child(&file, "path"),
                        "File name",
                        Type::Text,
                    ));
                }
                group = group
                    .child(field(
                        editor,
                        &child(&file, "media_type"),
                        "Media type",
                        Type::Text,
                    ))
                    .child(toggle(
                        &child(&file, "required"),
                        "Required",
                        Some(spec["required"].as_bool().unwrap_or(true)),
                    ))
                    .child(field(
                        editor,
                        &child(&file, "max_bytes"),
                        "Maximum bytes (default 8388608)",
                        Type::Integer,
                    ));
                if spec.get("max_bytes").is_some() {
                    group =
                        group.child(remove(&child(&file, "max_bytes"), "Use default size limit"));
                }
                if spec.get("schema").is_some()
                    || spec["media_type"]
                        .as_str()
                        .is_some_and(|m| m.to_ascii_lowercase().ends_with("json"))
                {
                    group = group.child(field(
                        editor,
                        &child(&file, "schema"),
                        "JSON schema (optional)",
                        Type::Json,
                    ));
                    if spec.get("schema").is_some() {
                        group = group.child(remove(&child(&file, "schema"), "Remove schema"));
                    }
                }
                body = body.child(group.child(remove(&file, "Remove file")));
            }
        }
        let name = signal(String::new());
        body = body
            .child(draft(&format!("wfe-file-name{base}"), hint, name))
            .child(action(&format!("wfe-file-add{base}"), add, move || {
                model::edit(|editor| {
                    let name = name.get();
                    let ptr = child(&base, &name);
                    if factory_workflows::validate_identifier(&name).is_err()
                        || editor.document().authored().pointer(&ptr).is_some()
                    {
                        return Err(editor.document().diagnostic(
                            &ptr,
                            "Choose a distinct file name using lowercase letters, digits, _ or -",
                        ));
                    }
                    let mut file = json!({"media_type": "application/octet-stream"});
                    if !pathless {
                        file["path"] = json!(name);
                    }
                    if kind == "inputs" {
                        file["from"] = json!("");
                    }
                    editor.set(&ptr, file)
                })
            }));
    }
    body.into_element()
}

fn artifact_picker(editor: &Editor, site: &Site<'_>, file: &str) -> AnyElement {
    let mut types = BTreeMap::new();
    let mut options = Vec::new();
    if let Some(interface) = &editor.document().metadata().artifacts {
        for (name, input) in &interface.inputs {
            let source = format!("inputs.artifacts[{}]", json!(name));
            types.insert(source.clone(), input.media_type.clone());
            options.push((source, format!("Input {name} · {}", input.media_type)));
        }
    }
    for other in sites(editor.document().machine()) {
        if other.kind != Kind::Invoke || other.pointer == site.pointer {
            continue;
        }
        let Some(id) = other.value["id"].as_str() else {
            continue;
        };
        let Some(files) = other.value["src"]
            .as_str()
            .and_then(|src| editor.registry().resolve(src).ok())
            .and_then(|desc| desc.artifacts(&other.value["input"]).ok().flatten())
        else {
            continue;
        };
        for (name, output) in files.outputs {
            let media = output.media_type;
            let source = format!("steps[{}].artifacts[{}]", json!(id), json!(name));
            types.insert(source.clone(), media.to_owned());
            options.push((source, format!("{id}.{name} · {media}")));
        }
    }
    let at = file.to_owned();
    regions::picker(
        &format!("wfe-file-source{file}"),
        "Choose an output file",
        options,
        move |source| {
            model::edit(|e| {
                e.edit(|doc| {
                    doc.set(&child(&at, "from"), json!(source))?
                        .set(&child(&at, "media_type"), json!(types[source]))
                })
            })
        },
    )
}
