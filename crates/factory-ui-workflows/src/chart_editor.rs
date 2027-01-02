//! Statechart editor. The palette, diagram and inspector all use the same
//! selected path, registered implementations and source revision.

use std::{collections::BTreeMap, rc::Rc};

use factory_module_api::steps::StepValueType as Type;
use factory_store::{self as store, chart_editor as model};
use factory_ui_common::controls::{button, checkbox, form_sheet, input};
use factory_ui_common::{
    held_back::{held_back_banner, notice_banner},
    run_form::run_form_card,
};
use factory_ui_kit::{long_text::TextInRow, palette};
use factory_workflows::{
    NodePath,
    chart::{Diagnostic, ExportFormat, child, editor::Editor},
    projection::StateKind,
    registry::{Kind, Operation, sites},
};
use nsh_base::ButtonElement;
use nsh_core::prelude::*;
use serde_json::{Value, json};

use crate::chart_diagram::canvas;

mod events;
mod inspector;
mod regions;
mod transitions;
mod words;

pub fn workflow_editor_header() -> impl IntoElement {
    let exporting = signal(false);
    // Leave toolbar items mounted as the selection changes and undo/redo become available.
    #[derive(Clone, Copy, PartialEq)]
    struct Actions {
        yaml: bool,
        undo: bool,
        redo: bool,
        run: bool,
    }
    let actions = computed(|| {
        let session = model::active()?;
        let editor = &session.editor;
        let pending = model::pending();
        Some(Actions {
            yaml: session.yaml,
            undo: pending || editor.can_undo(),
            redo: !pending && editor.can_redo(),
            run: !pending
                && session.can_run()
                && store::active_workflow_editor_hold().is_none()
                && !store::workflow_switched_off(editor.document().id()),
        })
    });
    nsh_base::title_bar()
        .test_id("wfe-header")
        .h(px(54.))
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .child(
            nsh_base::toolbar()
                .flex_1()
                .min_w(px(0.))
                .px(px(14.))
                .items_center()
                .gap(px(8.))
                .accessibility_label("Workflow editor")
                .child(action(
                    "wfe-header-back",
                    "‹ Workflows",
                    store::close_workflow_editor,
                ))
                .child(dynamic(|| {
                    let Some(session) = model::active() else {
                        return view().into_element();
                    };
                    let editor = &session.editor;
                    let doc = editor.document();
                    let pending = model::pending();
                    let mut row = view()
                        .flex_row()
                        .flex_1()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(
                            view()
                                .test_id("wfe-breadcrumb-project")
                                .max_w(px(200.))
                                .flex_row()
                                .min_w(px(0.))
                                .child(
                                    text(
                                        store::selected_project()
                                            .map(|p| p.name)
                                            .unwrap_or_default(),
                                    )
                                    .shrink_and_truncate()
                                    .text_size(px(12.))
                                    .text_color(palette::text_muted()),
                                ),
                        )
                        .child(
                            text(doc.metadata().name.clone())
                                .test_id("wfe-breadcrumb-workflow")
                                .shrink_and_truncate()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        );
                    if let Some(origin) = editor.origin() {
                        row = row.child(
                            view()
                                .test_id("wfe-origin-badge")
                                .flex_shrink_0()
                                .child(label(origin.badge_label())),
                        );
                    }
                    if doc.metadata().draft {
                        row = row.child(label("Draft"));
                    }
                    if editor.origin().is_some_and(|origin| origin.is_read_only()) {
                        row = row.child(label("Save as project override"));
                    }
                    if pending || editor.dirty() {
                        row = row.child(
                            text("Unsaved changes")
                                .test_id("wfe-unsaved-badge")
                                .text_size(px(11.))
                                .text_color(palette::editor_unsaved_text()),
                        );
                    }
                    row.into_element()
                }))
                .child(when(
                    move || actions.get().is_some(),
                    move || {
                        nsh_base::toolbar_group()
                            .accessibility_label("Edit workflow")
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(editor_action(
                                "wfe-toggle-source",
                                move || {
                                    if actions.get().is_some_and(|s| s.yaml) {
                                        "Canvas"
                                    } else {
                                        "YAML"
                                    }
                                    .to_owned()
                                },
                                model::toggle_source,
                            ))
                            .child(
                                action("wfe-undo", "Undo", model::undo)
                                    .disabled(move || !actions.get().is_some_and(|s| s.undo)),
                            )
                            .child(
                                action("wfe-redo", "Redo", model::redo)
                                    .disabled(move || !actions.get().is_some_and(|s| s.redo)),
                            )
                            .child(action("wfe-header-validate", "Validate", model::validate))
                            .child(action("wfe-header-export", "Export JSON…", move || {
                                exporting.set(true)
                            }))
                            .child(action("wfe-header-save", "Save", model::save))
                            .child(
                                action("wfe-header-run", "Run…", || {
                                    if store::workflow_editor_run_open() {
                                        store::close_workflow_editor_run_form();
                                    } else {
                                        store::open_workflow_editor_run_form();
                                    }
                                })
                                .disabled(move || !actions.get().is_some_and(|s| s.run))
                                .bg(palette::card_selected_bg()),
                            )
                    },
                )),
        )
        .child(export_sheet(exporting))
}

fn export_sheet(open: Signal<bool>) -> impl IntoElement {
    let dismiss = move || open.set(false);
    let export = move |format| {
        dismiss();
        model::export_json(format);
    };
    let body = crate::workflows::sheet_body(
        "Export workflow JSON",
        "Save a copy of the current workflow, including unsaved edits.",
    )
    .items_start()
    .child(title("XState diagram"))
    .child(label(
        "Explore routes with manual events in XState. The diagram uses numbered states \
         and leaves out commands, prompts and run data.",
    ))
    .child(action(
        "wfe-export-xstate",
        "Export XState diagram…",
        move || export(ExportFormat::XState),
    ))
    .child(title("Full definition"))
    .child(label(
        "Includes the original state names, commands, prompts, descriptions and defaults. \
         Check for secrets before sharing this file.",
    ))
    .child(action(
        "wfe-export-full",
        "Export full definition…",
        move || export(ExportFormat::Full),
    ))
    .child(action("wfe-export-cancel", "Cancel", dismiss));
    form_sheet("Export workflow JSON", move || open.get(), dismiss)
        .child(scroll().flex_1().min_h(px(0.)).child(body))
}

pub fn workflow_editor_view() -> impl IntoElement {
    view()
        .test_id("wfe-root")
        .flex_1()
        .min_h(px(0.))
        .child(dynamic(|| {
            let Some(session) = model::active() else {
                return label("Choose a workflow to edit.").into_element();
            };
            let editor = &session.editor;
            let mut body = view().flex_1().min_h(px(0.));
            if !session.yaml {
                let mut badges = BTreeMap::<NodePath, String>::new();
                for issue in editor.errors().iter().chain(editor.warnings()) {
                    let messages = badges
                        .entry(editor.owner(&issue.pointer).clone())
                        .or_default();
                    if !messages.is_empty() {
                        messages.push('\n');
                    }
                    messages.push_str(&words::message(editor, issue));
                }
                let diagram = canvas(
                    "wfe",
                    &session.diagram,
                    editor.selected(),
                    model::select,
                    &badges,
                    Some(model::move_card),
                );
                body = body
                    .flex_row()
                    .child(
                        scroll()
                            .test_id("wfe-palette")
                            .w(px(216.))
                            .flex_shrink_0()
                            .bg(palette::card_bg())
                            .child(palette_view(editor)),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            // Background availability probes update the banners. Keep them
                            // from remounting the canvas or discarding palette input.
                            .child(dynamic(|| match model::active() {
                                Some(session) => notices(&session),
                                None => view().into_element(),
                            }))
                            .child(diagram),
                    );
                if store::workflow_editor_inspector_visible() {
                    body = body.child(
                        scroll()
                            .test_id("wfe-inspector")
                            .w(px(332.))
                            .flex_shrink_0()
                            .bg(palette::card_bg())
                            .child(inspector::inspector(editor, session.panel)),
                    );
                }
            } else {
                let mut sources = view()
                    .flex_1()
                    .flex_row()
                    .gap(px(12.))
                    .p(px(12.))
                    .min_h(px(0.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(6.))
                            .child(title("Editing YAML"))
                            .child(
                                editor_input(
                                    "wfe-yaml",
                                    "Workflow YAML",
                                    editor.source().to_owned(),
                                    true,
                                    Editor::replace_source,
                                )
                                .flex_1()
                                .app_class("font-mono"),
                            ),
                    );
                if let Some(external) = session.external_source {
                    sources = sources.child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(6.))
                            .child(title("On disk"))
                            .child(
                                scroll().flex_1().child(
                                    text((*external).clone())
                                        .test_id("wfe-external")
                                        .app_class("font-mono")
                                        .text_size(px(12.))
                                        .text_color(palette::text_secondary()),
                                ),
                            ),
                    );
                }
                body = body
                    .child(notices_for_source(editor, session.message.as_deref()))
                    .child(sources);
            }
            body.into_element()
        }))
}

fn notices(session: &model::Session) -> AnyElement {
    let editor = &session.editor;
    let doc = editor.document();
    let hold = store::active_workflow_editor_hold();
    let off = store::workflow_switched_off_message(doc.id());
    let blocked = hold.is_some() || off.is_some() || !session.can_run();
    let mut banners = view()
        .gap(px(6.))
        .child(notices_for_source(editor, session.message.as_deref()));
    if let Some(message) = off {
        banners = banners.child(notice_banner(
            "wfe-off-banner",
            if doc.metadata().draft { "Draft" } else { "Off" },
            message,
        ));
    }
    if let Some(hold) = &hold {
        banners = banners.child(held_back_banner("wfe", hold, None));
    }
    let branch_holds = store::active_workflow_editor_branch_holds();
    if !branch_holds.is_empty() {
        banners = banners.child(notice_banner(
            "wfe-branch-held-banner",
            "Held if taken",
            store::BranchHold::messages(&branch_holds),
        ));
    }
    if store::workflow_editor_run_open() {
        banners = banners.child(scroll().max_h(px(360.)).child(run_form_card(
            "wfe",
            doc.id(),
            &doc.metadata().name,
            blocked,
            store::close_workflow_editor_run_form,
        )));
    }
    banners.into_element()
}

fn notices_for_source(editor: &Editor, message: Option<&str>) -> AnyElement {
    let mut list = view().gap(px(4.)).px(px(12.));
    if let Some(message) = message {
        let mut notices = view().test_id("wfe-message").gap(px(4.));
        for line in message.lines() {
            notices = notices.child(label(line));
        }
        list = list.child(notices);
    }
    for (i, d) in editor.errors().iter().chain(editor.warnings()).enumerate() {
        let owner = editor.owner(&d.pointer).clone();
        let ptr = d.pointer.clone();
        let line = d.to_string();
        list = list.child(
            button()
                .test_id(&format!("wfe-diagnostic-{i}"))
                .accessibility_label(line.clone())
                .on_press(move || model::inspect(owner.clone(), &ptr))
                .child(
                    text(line)
                        .text_size(px(12.))
                        .text_color(palette::warning_text()),
                ),
        );
    }
    view()
        .child(when(model::pending, || {
            nsh_base::toolbar()
                .accessibility_label("Unapplied fields")
                .flex_row()
                .items_center()
                .gap(px(6.))
                .p(px(8.))
                .child(label("Unapplied fields"))
                .child(action("wfe-apply", "Apply", model::apply))
                .child(action(
                    "wfe-discard",
                    "Revert fields",
                    model::discard_fields,
                ))
        }))
        .child(scroll().max_h(px(120.)).child(list))
        .into_element()
}

fn palette_view(editor: &Editor) -> AnyElement {
    let key = signal(String::new());
    let invocation = signal(String::new());
    let query = signal(String::new());
    let registry = editor.registry().clone();
    let mut scope = editor.selected().clone();
    scope.pop();
    let parent = scope.clone();
    view().gap(px(8.)).p(px(12.))
        .child(title("New state"))
        .child(label(format!("Inside {}",path_name(&scope))))
        .child(draft("wfe-new-key","State key",key))
        .child(nsh_base::toolbar().accessibility_label("Add state").gap(px(6.))
            .child(action("wfe-add-state","Add",move ||model::edit(|e|e.add_state(&scope,&key.get(),false))))
            .child(action("wfe-add-initial","Add initial",move ||model::edit(|e|e.add_state(&parent,&key.get(),true)))))
        .child(title("Invoke work"))
        .child(label(format!("In {}",path_name(editor.selected()))))
        .child(draft("wfe-new-invoke-id","Unique invocation ID",invocation))
        .child(draft("wfe-palette-search","Find an operation",query))
        .child(dynamic(move ||{
            let q=query.get().to_lowercase();
            let mut list=nsh_base::toolbar().axis(nsh_core::geometry::Axis::Vertical).accessibility_label("Invoke work").gap(px(6.));
            for entry in registry.iter() {
                // Always create explicit qualified references. Existing short
                // references remain unchanged until the author edits them.
                if matches!(&entry.operation,Operation::Composite(c) if entry.src!=format!("composite/{c}")) {continue;}
                let src=entry.src.clone();
                if !format!("{} {src}",entry.title).to_lowercase().contains(&q){continue;}
                let label_=format!("{}\n{src}",entry.title);
                list=list.child(action(&format!("wfe-add-{src}"),&label_,move ||{
                    model::edit(|e|e.add_invocation(&e.selected().clone(),&src,&invocation.get()));
                }));
            }
            list
        })).into_element()
}

fn path_name(path: &NodePath) -> String {
    if path.is_empty() {
        "Workflow".to_owned()
    } else {
        path.to_string()
    }
}

fn action(id: &str, caption: &str, pressed: impl Fn() + 'static) -> ButtonElement {
    let caption = caption.to_owned();
    editor_action(id, move || caption.clone(), pressed)
}

fn editor_action(
    id: &str,
    caption: impl Fn() -> String + 'static,
    pressed: impl Fn() + 'static,
) -> ButtonElement {
    let caption = computed(caption);
    button()
        .test_id(id)
        .accessibility_label(move || Some(SharedString::from(caption.get())))
        .on_press(pressed)
        .rounded(px(6.))
        .bg(palette::control_bg())
        .border_1()
        .border_color(palette::border_color())
        .px(px(9.))
        .py(px(6.))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.42))
        .child(
            text(move || caption.get())
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

fn title(caption: impl Into<String>) -> AnyElement {
    text(caption.into())
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary())
        .into_element()
}
fn label(caption: impl Into<String>) -> AnyElement {
    text(caption.into())
        .text_size(px(12.))
        .text_color(palette::text_secondary())
        .into_element()
}

fn draft(id: &str, hint: &'static str, value: Signal<String>) -> AnyElement {
    input(hint)
        .test_id(id)
        .placeholder(hint)
        .on_change(move |v: &str| value.set(v.into()))
        .value(move || value.get())
        .text_color(palette::text_primary())
        .text_size(px(12.))
        .bg(palette::card_inset_bg())
        .rounded(px(6.))
        .p(px(7.))
        .into_element()
}

fn editor_input(
    id: &str,
    caption: &str,
    initial: String,
    multiline: bool,
    apply: impl Fn(&mut Editor, &str) -> Result<(), Diagnostic> + 'static,
) -> nsh_core::element::Input {
    let key = id.to_owned();
    let shown = initial.clone();
    let change_id = key.clone();
    let apply = Rc::new(apply);
    let field = input(caption.to_owned())
        .test_id(id)
        .value(move || model::field(&key, &shown))
        .on_change(move |next: &str| model::stage(&change_id, &initial, next, apply.clone()))
        .multiline(multiline)
        .text_size(px(12.))
        .text_color(palette::text_primary())
        .p(px(8.))
        .min_w(px(0.))
        .rounded(px(6.))
        .bg(palette::card_inset_bg());
    if multiline {
        field.min_h(px(76.))
    } else {
        field.on_submit(|_: &str| model::apply())
    }
}

fn field(editor: &Editor, at: &str, caption: &str, ty: Type) -> AnyElement {
    typed_field(editor, at, caption, ty, false)
}

fn typed_field(editor: &Editor, at: &str, caption: &str, ty: Type, expression: bool) -> AnyElement {
    let value = editor.document().authored().pointer(at);
    let mut group = view().gap(px(4.));
    if ty == Type::Bool && value.is_none_or(Value::is_boolean) {
        // Unset is distinct from an explicit false, including for arguments
        // whose default is true. Expressions remain editable as text.
        let on = value.and_then(Value::as_bool);
        let invalid = editor.errors().iter().any(|d| d.pointer == at);
        if expression {
            let editing = signal(false);
            let at = at.to_owned();
            let caption = caption.to_owned();
            let key = at.clone();
            let name = caption.clone();
            group = group.child(
                when(
                    move || editing.get(),
                    move || typed_input(&key, &name, ty, on.map(Value::Bool).as_ref()),
                )
                .otherwise(move || {
                    view()
                        .gap(px(4.))
                        .child(toggle(&at, &caption, on).invalid(invalid))
                        .child(action(
                            &format!("wfe-expression{at}"),
                            "Edit as expression",
                            move || editing.set(true),
                        ))
                }),
            );
        } else {
            group = group.child(toggle(at, caption, on).invalid(invalid));
        }
    } else {
        group = group.child(typed_input(at, caption, ty, value));
    }
    for d in editor.errors().iter().filter(|d| d.pointer == at) {
        group = group.child(
            text(d.message.clone())
                .text_size(px(11.))
                .text_color(palette::warning_text()),
        );
    }
    group.into_element()
}

fn typed_input(at: &str, caption: &str, ty: Type, value: Option<&Value>) -> AnyElement {
    let shown = match value {
        None => String::new(),
        Some(Value::String(s)) if ty != Type::Json || s.starts_with("{{") => s.clone(),
        Some(v) => v.to_string(),
    };
    let id = format!("wfe-field{at}");
    let key = at.to_owned();
    let multiline = caption.starts_with("Prompt")
        || at.ends_with("/prompt")
        || shown.contains('\n')
        || matches!(ty, Type::Json | Type::StringList);
    view()
        .gap(px(4.))
        .child(label(caption))
        .child(editor_input(
            &id,
            caption,
            shown,
            multiline,
            move |e, next| {
                let value = if ty == Type::Text || next.trim().starts_with("{{") {
                    json!(next)
                } else {
                    serde_json::from_str(next).unwrap_or_else(|_| json!(next))
                };
                e.set(&key, value)
            },
        ))
        .into_element()
}

fn remove(at: &str, caption: &str) -> ButtonElement {
    let ptr = at.to_owned();
    action(&format!("wfe-remove{at}"), caption, move || {
        model::edit(|e| e.remove_item(&ptr))
    })
}

fn toggle(at: &str, caption: &str, value: Option<bool>) -> nsh_base::CheckboxElement {
    let ptr = at.to_owned();
    let on = value.unwrap_or(false);
    let state = match value {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Not set",
    };
    checkbox(move || on, move || model::edit(|e| e.set(&ptr, json!(!on))))
        .indeterminate(value.is_none())
        .test_id(&format!("wfe-toggle{at}"))
        .accessibility_label(caption.to_owned())
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            text(format!("{caption} · {state}"))
                .shrink_and_wrap()
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
}
