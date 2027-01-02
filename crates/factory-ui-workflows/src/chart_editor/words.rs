//! Display-only state and route text shares the editor's pending form.
use super::*;
use factory_ui_common::controls::choice_select;
use factory_workflows::run_description::story::doing_example;
use nsh_base::SelectItem;

const PHRASES: [(&str, &str); 3] = [("doing", "Doing"), ("done", "Done"), ("next", "Next")];

pub(super) fn message(editor: &Editor, issue: &Diagnostic) -> String {
    let path = &issue.pointer;
    let caption = if path.ends_with("/meta/bruk/part") {
        Some("Part")
    } else if let Some((_, key)) = path.rsplit_once("/meta/bruk/story/") {
        PHRASES
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, label)| *label)
    } else if let Some(owner) = path.strip_suffix("/description")
        && editor
            .projection()
            .transitions
            .iter()
            .any(|t| t.pointer == owner)
    {
        Some("When this happens")
    } else {
        None
    };
    let prefix = caption.map_or_else(String::new, |name| format!("{name} · "));
    format!("Line {} · {prefix}{}", issue.line, issue.message)
}

fn shown(editor: &Editor, at: &str) -> String {
    match editor.document().authored().pointer(at) {
        Some(Value::String(v)) => v.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

fn problem(issue: &Diagnostic) -> AnyElement {
    text(issue.message.clone())
        .test_id(&format!("wfe-problem{}", issue.pointer))
        .text_size(px(12.))
        .text_color(palette::warning_text())
        .into_element()
}

pub(super) fn field(editor: &Editor, at: &str, caption: &str) -> AnyElement {
    let value = shown(editor, at);
    let multiline = value.contains('\n');
    let path = at.to_owned();
    let mut control = editor_input(
        &format!("wfe-field{at}"),
        caption,
        value,
        multiline,
        move |e, next| e.set_display_text(&path, next),
    );
    let issues = editor
        .errors()
        .iter()
        .chain(editor.warnings())
        .filter(|d| d.pointer == at);
    if let Some(first) = issues.clone().next() {
        control = control.accessibility_description(first.message.clone());
    }
    let mut group = view().gap(px(4.)).child(label(caption)).child(control);
    for issue in issues {
        group = group.child(problem(issue));
    }
    group.into_element()
}

pub(super) fn section(editor: &Editor, state: &str) -> AnyElement {
    let base = format!("{state}/meta/bruk");
    let story = child(&base, "story");
    let part = child(&base, "part");
    let mut panel = view()
        .pt(px(10.))
        .border_t_1()
        .border_color(palette::border_color())
        .gap(px(8.))
        .child(title("How people see this"));
    for issue in editor.errors() {
        if issue.pointer == story
            || issue
                .pointer
                .strip_prefix(&format!("{story}/"))
                .is_some_and(|key| !PHRASES.iter().any(|(k, _)| *k == key))
        {
            panel = panel.child(problem(issue));
        }
    }

    let name = child(&base, "name");
    let doing = child(&story, "doing");
    let key = editor.selected().id().unwrap_or_default().to_owned();
    let initial = shown(editor, &name);
    let words = shown(editor, &doing);
    let preview = text(move || {
        let title = model::field(&format!("wfe-field{name}"), &initial);
        let title = if title.trim().is_empty() {
            &key
        } else {
            &title
        };
        let phrase = model::field(&format!("wfe-field{doing}"), &words);
        doing_example(title, &phrase)
    })
    .test_id("wfe-story-example")
    .shrink_and_truncate()
    .text_size(px(12.))
    .text_color(palette::text_secondary());
    panel = panel
        .child(label("Example while this step runs"))
        .child(preview);
    for (key, caption) in PHRASES {
        panel = panel.child(field(editor, &child(&story, key), caption));
    }
    panel = panel.child(field(editor, &part, "Part"));
    let names = editor.part_names();
    if !names.is_empty() {
        let current = shown(editor, &part);
        let id = format!("wfe-field{part}");
        let choices = names
            .into_iter()
            .map(|s| SelectItem::new(s.clone(), s))
            .collect();
        panel = panel.child(
            choice_select(
                "Use an existing part",
                "Use an existing part",
                choices,
                || None,
            )
            .test_id("wfe-part-names")
            .on_change(move |v: &Option<SharedString>| {
                if let Some(name) = v.as_deref() {
                    let path = part.clone();
                    model::stage(
                        &id,
                        &current,
                        name,
                        Rc::new(move |e, next| e.set_display_text(&path, next)),
                    );
                }
            }),
        );
    }
    panel.into_element()
}
