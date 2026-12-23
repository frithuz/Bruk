//! The page that creates and edits one of a project's agents: its fields, a preview of the
//! instructions Bruk puts together for it, and the Context panel beside either.
//!
//! The fields stay mounted while the preview covers them, and while the panel opens, closes or
//! moves below, so what's typed, selected and scrolled to stays as it was.

use std::{ops::Range, sync::Arc};

use factory_store::agent_editor::{self as model, EstimateStatus, OpenAgent};
use factory_ui_common::{
    context::{CONTEXT_PANEL_WIDTH, panes},
    controls::{button, segment},
    held_back::notice_banner,
    settings_form::{action_button, primary_button, secondary_button},
};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::agent_draft::DiskState;
use nsh_base::editor::{Editor, EditorApi};
use nsh_core::prelude::*;

mod context;
mod form;
mod tokens;

/// The narrowest the page gets beside the panel.
const BESIDE_PANEL_WIDTH: f32 = CONTEXT_PANEL_WIDTH + 380.0;

/// Follows something about the agent in the editor.
fn read<T: Clone + Default + PartialEq + 'static>(
    pick: impl Fn(&OpenAgent) -> T + 'static,
) -> Memo<T> {
    computed(move || model::with_agent_editor(&pick).unwrap_or_default())
}

pub fn agent_editor_view() -> impl IntoElement {
    let opened = read(|open| Some(open.form().0));
    view()
        .test_id("agent-editor")
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        // Another agent gets fields of its own, with nothing to undo.
        .child(dynamic(move || match opened.get() {
            Some(_) => editor().into_element(),
            None => view()
                .p(px(18.0))
                .gap(px(10.0))
                .items_start()
                .child(
                    text("No agent is open here.")
                        .text_size(px(12.5))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    secondary_button("Show Agents".to_owned(), model::leave_agent_editor)
                        .test_id("agent-editor-list"),
                )
                .into_element(),
        }))
}

fn editor() -> impl IntoElement {
    let stacked = signal(false);
    let context_button = element_ref();
    let instructions = component_ref::<Editor>();
    let previewing = read(|open| open.preview_open);
    let context_open = read(|open| open.context_open);
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(header(context_button))
        .child(banners())
        .child(
            panes(stacked, BESIDE_PANEL_WIDTH)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(
                            scroll()
                                .test_id("agent-form-scroll")
                                .flex_1()
                                .min_h(px(0.0))
                                .style_when(move || previewing.get(), |s| s.hidden())
                                .child(form::form(instructions)),
                        )
                        .child(when(
                            move || previewing.get(),
                            move || preview(instructions),
                        )),
                )
                .child(when(
                    move || context_open.get(),
                    move || context::panel(stacked, context_button),
                )),
        )
}

fn header(context_button: ElementRef) -> impl IntoElement {
    let unsaved = read(|open| open.draft.has_edits());
    let saving = read(|open| open.saving);
    let previewing = read(|open| open.preview_open);
    let narrow = signal(false);
    let mode = move |id: &str, words: &'static str, preview: bool| {
        segment(words, move || previewing.get() == preview)
            .test_id(id)
            .accessibility_label(words)
            .on_change(move |_: &bool| show_preview(preview))
    };
    nsh_base::toolbar()
        .accessibility_label("Agent actions")
        .test_id("agent-editor-header")
        .on_layout(move |bounds: &Bounds<Points>| narrow.set(bounds.size.width < px(620.0)))
        .style_when(narrow, |s| s.flex_wrap().justify_start())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(18.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .child(
                    button()
                        .test_id("agent-editor-back")
                        .accessibility_label("Back to Agents. Edits are kept")
                        .on_press(model::leave_agent_editor)
                        .flex_row()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(3.0))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::chevron_left(palette::text_secondary()))
                        .child(
                            text("Agents")
                                .text_size(px(12.5))
                                .text_color(palette::text_secondary()),
                        ),
                )
                .child(when(
                    move || unsaved.get(),
                    || {
                        text("Unsaved changes")
                            .test_id("agent-editor-unsaved")
                            .shrink_and_truncate()
                            .text_size(px(11.5))
                            .text_color(palette::editor_unsaved_text())
                    },
                )),
        )
        .child(
            nsh_base::toggle_group()
                .axis(nsh_core::geometry::Axis::Horizontal)
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .h(px(28.0))
                .p(px(2.5))
                .rounded(px(8.0))
                .bg(palette::segmented_track_bg())
                .gap(px(2.0))
                .child(mode("agent-mode-edit", "Edit", false))
                .child(mode("agent-mode-preview", "Preview", true)),
        )
        .child(context::control(context_button))
        .child(
            secondary_button("Cancel".to_owned(), model::cancel_agent_edits)
                .test_id("agent-cancel"),
        )
        .child(
            primary_button("Save".to_owned(), model::save_agent)
                .test_id("agent-save")
                .disabled(move || saving.get() || !unsaved.get()),
        )
}

fn show_preview(shown: bool) {
    model::update_agent_view(|open| {
        open.preview_open = shown;
        if !shown {
            open.shown_part = None;
        }
    });
}

// --- Banners ----------------------------------------------------------------------------

/// What needs an answer, or happened: a file changed by something else, edits about to go, and
/// how the last save went.
fn banners() -> impl IntoElement {
    let conflict = read(|open| open.conflict);
    let asking = read(|open| open.asking_to_discard);
    let message = read(|open| open.message.clone());
    view()
        .child(dynamic(move || conflict.get().and_then(conflict_banner)))
        .child(when(
            move || asking.get(),
            || {
                banner(notice_banner(
                    "agent-discard-banner",
                    "Unsaved changes",
                    "Discard the changes to this agent? Its file stays as it is.".to_owned(),
                ))
                .child(actions([
                    action_button(
                        "Discard Changes".to_owned(),
                        true,
                        model::discard_agent_edits,
                    )
                    .test_id("agent-discard"),
                    secondary_button("Keep Editing".to_owned(), || {
                        model::update_agent_view(|open| open.asking_to_discard = false);
                    })
                    .test_id("agent-keep-editing"),
                ]))
            },
        ))
        .child(dynamic(move || {
            message.get().map(|message| {
                let line = text(message.text)
                    .test_id("agent-editor-message")
                    .selectable(true)
                    .shrink_and_wrap()
                    .px(px(18.0))
                    .pt(px(10.0))
                    .text_size(px(12.5));
                if message.is_error {
                    line.role(AccessibilityRole::Alert)
                        .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                        .text_color(palette::destructive_text())
                } else {
                    line.accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                        .text_color(palette::success_text())
                }
            })
        }))
}

fn banner(notice: impl IntoElement) -> View {
    view().px(px(18.0)).pt(px(12.0)).gap(px(8.0)).child(notice)
}

fn actions<const N: usize>(buttons: [nsh_base::ButtonElement; N]) -> View {
    let mut row = view().flex_row().flex_wrap().gap(px(8.0));
    for button in buttons {
        row = row.child(button);
    }
    row
}

fn conflict_banner(conflict: DiskState) -> Option<View> {
    let path = model::with_agent_editor(|open| open.draft.shown_path())?;
    match conflict {
        DiskState::Same => None,
        DiskState::Changed => Some(
            banner(notice_banner(
                "agent-conflict-banner",
                "Changed on disk",
                format!(
                    "{path} changed while you were editing. Your changes are still here, and \
                     nothing was written over."
                ),
            ))
            .child(actions([
                secondary_button("Put My Changes on Top".to_owned(), model::keep_agent_edits)
                    .test_id("agent-conflict-keep"),
                secondary_button("Use the File".to_owned(), model::take_agent_from_disk)
                    .test_id("agent-conflict-take"),
            ])),
        ),
        DiskState::Deleted => Some(
            banner(notice_banner(
                "agent-conflict-banner",
                "Deleted on disk",
                format!(
                    "{path} was deleted while you were editing. Your changes are still here. Keep \
                     them as a new agent to save them again, or discard them with Cancel."
                ),
            ))
            .child(actions([secondary_button(
                "Keep as a New Agent".to_owned(),
                model::keep_deleted_agent,
            )
            .test_id("agent-conflict-keep")])),
        ),
    }
}

// --- Preview ----------------------------------------------------------------------------

/// The assembled instructions, as Bruk would give them to a session now. They can be selected and
/// copied. Changing them is for the fields.
fn preview(instructions: ComponentRef<Editor>) -> impl IntoElement {
    let estimate = read(|open| open.estimate().cloned());
    let status = read(|open| Some(open.status()));
    let part = read(|open| {
        let part = open
            .estimate()?
            .instructions
            .parts()
            .get(open.shown_part?)?;
        Some((context::source_name(&part.source), part.range.clone()))
    });
    let text_view = tokens::TokenText {
        id: "agent-preview-text",
        label: "Assembled instructions, read-only",
        text: computed(move || {
            estimate.with(|estimate| {
                estimate
                    .as_ref()
                    .map(|estimate| SharedString::from(estimate.assembled.text.clone()))
                    .unwrap_or_default()
            })
        }),
        tokens: computed(move || {
            estimate.with(|estimate| {
                estimate
                    .as_ref()
                    .map(|estimate| Arc::clone(&estimate.assembled))
            })
        }),
        show_tokens: read(|open| open.show_tokens),
        part: Some(computed(move || {
            part.get().map(|(_, range): (String, Range<usize>)| range)
        })),
        rows: None,
        on_change: None,
        handle: component_ref::<Editor>(),
    };
    view()
        .test_id("agent-preview")
        .flex_1()
        .min_h(px(0.0))
        .p(px(18.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(160.0))
                        .gap(px(2.0))
                        .child(
                            text("Assembled instructions")
                                .role(AccessibilityRole::Header)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(move || {
                                if status.get() == Some(EstimateStatus::Updating) {
                                    return "Updating…".to_owned();
                                }
                                match part.get() {
                                    Some((name, _)) => format!("Showing {name}"),
                                    None => "Read-only. Pick a source in Context to find its \
                                             text here."
                                        .to_owned(),
                                }
                            })
                            .test_id("agent-preview-part")
                            .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                            .shrink_and_wrap()
                            .text_size(px(11.5))
                            .text_color(palette::text_subdued()),
                        ),
                )
                .child(form::show_tokens_toggle("agent-preview-show-tokens"))
                .child(
                    secondary_button("Back to Editing".to_owned(), move || {
                        show_preview(false);
                        if let Some(api) = instructions.api::<EditorApi>() {
                            api.focus();
                        }
                    })
                    .test_id("agent-preview-back"),
                ),
        )
        .child(dynamic(move || {
            let words = estimate.with(|estimate| {
                let estimate = estimate.as_ref()?;
                let mut words: Vec<String> =
                    estimate.problems.iter().map(ToString::to_string).collect();
                words.extend(estimate.warnings.iter().cloned());
                (!words.is_empty()).then(|| words.join("\n"))
            })?;
            Some(notice_banner(
                "agent-preview-incomplete",
                "Incomplete",
                words,
            ))
        }))
        .child(dynamic(move || match status.get() {
            Some(EstimateStatus::Failed(reason)) => Some(notice_banner(
                "agent-preview-failed",
                "Out of date",
                format!("Bruk couldn't work out the instructions: {reason}."),
            )),
            _ => None,
        }))
        .child(text_view.view())
}
