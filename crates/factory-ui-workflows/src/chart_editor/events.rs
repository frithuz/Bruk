//! Edit the same YAML members as the source view. Read the raw declarations
//! so a malformed draft stays repairable, but only preview a valid graph.
use super::*;
use factory_workflows::events::{self, DECLARATIONS};

pub(super) fn workflow(editor: &Editor) -> AnyElement {
    let mut form = view().gap(px(7.)).child(title("Workflow events"));
    let Some(schema) = editor.document().authored().pointer(DECLARATIONS) else {
        return form
            .child(action("wfe-events-add", "Declare workflow events", || {
                model::edit(|e| {
                    e.set(
                        DECLARATIONS,
                        json!({"schema_version":events::SCHEMA_VERSION,"events":{}}),
                    )
                })
            }))
            .into_element();
    };
    let shared = child(DECLARATIONS, "workflow_id");
    form = form
        .child(label(
            "Use stable public IDs for comparisons. Display names stay local.",
        ))
        .child(label("Declaring events grants no delivery permissions."))
        .child(field(editor, &shared, "Shared workflow ID", Type::Text));
    if schema.get("workflow_id").is_some() {
        form = form.child(remove(&shared, "Unset shared workflow ID"));
    }
    let path = child(DECLARATIONS, "events");
    if let Some(declarations) = schema["events"].as_object() {
        for (name, spec) in declarations {
            let at = child(&path, name);
            let fields = child(&at, "fields");
            form = form.child(title(name));
            if let Some(declared) = spec["fields"].as_object() {
                for (key, spec) in declared {
                    let ptr = child(&fields, key);
                    form = form
                        .child(title(key))
                        .child(field(
                            editor,
                            &child(&ptr, "type"),
                            "Type · category, count, boolean, reference, artifact_version",
                            Type::Text,
                        ))
                        .child(toggle(
                            &child(&ptr, "optional"),
                            "Optional",
                            Some(spec["optional"] == true),
                        ));
                    if spec["type"] == "category" || spec.get("values").is_some() {
                        form = form.child(field(
                            editor,
                            &child(&ptr, "values"),
                            "Shared category IDs · JSON list",
                            Type::StringList,
                        ));
                        if spec.get("values").is_some() {
                            form =
                                form.child(remove(&child(&ptr, "values"), "Remove category IDs"));
                        }
                    }
                    form = form.child(remove(&ptr, "Remove field"));
                }
            }
            form = form
                .child(add(&fields, false))
                .child(remove(&at, "Remove event declaration"));
        }
    }
    form.child(add(&path, true))
        .child(remove(DECLARATIONS, "Remove declarations"))
        .into_element()
}

fn add(at: &str, event: bool) -> AnyElement {
    let name = signal(String::new());
    let path = at.to_owned();
    let (hint, caption) = if event {
        ("Event name · team.reviewed", "Add event")
    } else {
        ("New field name", "Add field")
    };
    view()
        .gap(px(5.))
        .child(draft(&format!("wfe-events-name{at}"), hint, name))
        .child(action(&format!("wfe-events-add{at}"), caption, move || {
            model::edit(|e| {
                let key = name.get();
                let at = child(&path, &key);
                let (valid, value) = if event {
                    (events::event_name(&key), json!({"fields":{}}))
                } else {
                    (events::field_name(&key), json!({"type":"count"}))
                };
                if !valid || e.document().authored().pointer(&at).is_some() {
                    return Err(e.document().diagnostic(
                        &at,
                        "Choose a distinct, valid public name outside the reserved names",
                    ));
                }
                e.set(&at, value)
            })
        }))
        .into_element()
}

pub(super) fn invocation(
    editor: &Editor,
    site: &factory_workflows::registry::Site<'_>,
) -> AnyElement {
    let mut form = view().gap(px(6.));
    let Some(id) = site.value["id"].as_str() else {
        return form.into_element();
    };
    let Some(state) = editor.projection().state(&site.state) else {
        return form.into_element();
    };
    let shared = child(
        &child(DECLARATIONS, "steps"),
        &site.state.child(id).to_string(),
    );
    if editor.document().authored().pointer(DECLARATIONS).is_some() {
        form = form.child(field(editor, &shared, "Shared step ID", Type::Text));
        if editor.document().authored().pointer(&shared).is_some() {
            form = form.child(remove(&shared, "Unset shared step ID"));
        }
    }
    let at = child(&format!("{}/meta/bruk/on_completion", state.pointer), id);
    form.child(attachments(editor, &at, "On completion"))
        .into_element()
}

pub(super) fn attachments(editor: &Editor, at: &str, heading: &str) -> AnyElement {
    let mut form = view().gap(px(6.));
    let raw = editor
        .document()
        .authored()
        .pointer(at)
        .and_then(Value::as_object);
    let schema = editor.document().metadata().telemetry.as_ref();
    let options: Vec<_> = schema
        .into_iter()
        .flat_map(|s| s.events.keys())
        .filter(|name| raw.is_none_or(|m| !m.contains_key(*name)))
        .map(|name| (name.clone(), name.clone()))
        .collect();
    if options.is_empty() && raw.is_none_or(|m| m.is_empty()) {
        return form.into_element();
    }
    let path = at.to_owned();
    form = form.child(title(heading)).child(regions::picker(
        &format!("wfe-events-pick{at}"),
        "Attach declared event",
        options,
        move |name| model::edit(|e| e.set(&child(&path, name), json!({}))),
    ));
    let previews = editor.projection().event_previews(editor.document());
    for (name, values) in raw.into_iter().flatten() {
        let ptr = child(at, name);
        form = form.child(title(name));
        if let Some(declaration) = schema.and_then(|s| s.events.get(name)) {
            for (key, spec) in &declaration.fields {
                let input = child(&ptr, key);
                let ty = match spec.kind {
                    events::FieldType::Boolean => Type::Bool,
                    events::FieldType::Count => Type::Integer,
                    _ => Type::Text,
                };
                let hint = if spec.values.is_empty() {
                    format!("{:?}", spec.kind)
                } else {
                    spec.values.join(", ")
                };
                form = form.child(typed_field(
                    editor,
                    &input,
                    &format!("{key} · {hint}"),
                    ty,
                    true,
                ));
                if spec.optional && values.get(key).is_some() {
                    form = form.child(remove(&input, "Omit optional value"));
                }
            }
        } else {
            form = form.child(field(editor, &ptr, "Event bindings", Type::Json));
        }
        if let Some(sample) = previews.get(&ptr) {
            let mut preview = view()
                .test_id(&format!("wfe-events-preview{ptr}"))
                .gap(px(3.))
                .child(title("Synthetic preview"))
                .child(label(format!("Event · {}", sample.name)));
            if let Some(id) = &sample.workflow_id {
                preview = preview.child(label(format!("Workflow · {id}")));
            }
            if let Some(id) = &sample.step_id {
                preview = preview.child(label(format!("Step · {id}")));
            }
            for (name, value) in &sample.fields {
                let rendered = match value {
                    events::Attribute::Category(s)
                    | events::Attribute::Reference(s)
                    | events::Attribute::ArtifactVersion(s) => s.to_owned(),
                    events::Attribute::Count(n) => n.to_string(),
                    events::Attribute::Boolean(b) => b.to_string(),
                };
                preview = preview.child(label(format!("{name} · {rendered}")));
            }
            form = form.child(preview);
        }
        form = form.child(remove(&ptr, "Detach event"));
    }
    form.into_element()
}
