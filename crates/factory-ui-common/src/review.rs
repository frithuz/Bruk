//! One set of controls for the specific review the operator is reading.
use crate::controls::{button, input};
use factory_store::review::{self, Target, drafts};
use factory_ui_kit::palette;
use factory_workflows::{
    GateAnswer,
    run_description::review::{Effect, OptionShown},
};
use nsh_core::prelude::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Surface {
    Inbox,
    Inspector,
    Change,
}

impl Surface {
    fn control(self, answer: &GateAnswer) -> String {
        match (self, answer) {
            (Self::Inbox, GateAnswer::Approve { .. }) => "inbox-approve-review".into(),
            (Self::Inbox, GateAnswer::RequestChanges { .. }) => "inbox-request-changes".into(),
            (Self::Inbox, GateAnswer::Choice { id, .. }) => format!("inbox-gate-choice-{id}"),
            (Self::Inspector, GateAnswer::Approve { .. }) => "wf-approve-gate-btn".into(),
            (Self::Inspector, GateAnswer::RequestChanges { .. }) => "rp-decline".into(),
            (Self::Inspector, GateAnswer::Choice { id, .. }) => format!("wf-gate-choice-{id}"),
            (Self::Change, GateAnswer::Approve { .. }) => "change-approve".into(),
            (Self::Change, GateAnswer::RequestChanges { .. }) => "change-decline".into(),
            (Self::Change, GateAnswer::Choice { id, .. }) => format!("change-choice-{id}"),
        }
    }
}

fn muted(s: impl Into<String>) -> AnyElement {
    text(s.into())
        .text_size(px(13.))
        .text_color(palette::text_secondary())
        .into_element()
}

fn unseen(t: &Target) -> Option<AnyElement> {
    let change = t.original()?;
    if change.parts.is_empty() {
        return None;
    }
    let marks = change
        .parts
        .iter()
        .map(|p| p.bookmark(Some(&t.gate), change.lane.as_ref()))
        .collect::<Vec<_>>();
    let book = review::bookmarks::Bookmarks::open(t.project, &t.run);
    Some(
        text(move || match book.count(&marks) {
            Some(seen) => {
                let n = marks.len() - seen;
                let unit = if n == 1 { "part" } else { "parts" };
                format!("{n} {unit} unseen")
            }
            None if book.failed() => "Seen marks unavailable".to_string(),
            None => "Loading Seen marks…".to_string(),
        })
        .test_id("review-unseen")
        .text_size(px(13.))
        .text_color(palette::text_secondary())
        .into_element(),
    )
}

pub fn controls(t: Target, blocked: Signal<bool>, surface: Surface) -> AnyElement {
    let gate = t.gate.clone();
    let revise = computed(move || drafts::reviewing(&gate));
    let preview = computed({
        let t = t.clone();
        move || {
            if revise.get() {
                t.revision_preview()
            } else {
                None
            }
        }
    });
    let gate = t.gate.clone();
    let count = computed(move || drafts::count(&gate));
    let gate = t.gate.clone();
    let problem = computed(move || drafts::problem(&gate));
    let key = format!(
        "review-{}-{}",
        t.gate,
        match surface {
            Surface::Change => "change",
            Surface::Inbox => "inbox",
            Surface::Inspector => "inspector",
        }
    );
    let note = match surface {
        Surface::Inbox => element_ref(),
        Surface::Inspector => crate::run_focus::focus(key.as_str()),
        Surface::Change => crate::run_focus::in_view(key.as_str()),
    };
    note.on_focus_in(move || {
        note.reveal(
            RevealOptions::default()
                .vertical(ScrollAlignment::Nearest)
                .animated(false),
        )
    });
    let label = move || {
        if revise.get() {
            "What should change?"
        } else {
            "General note (optional)"
        }
    };
    let id = t.gate.clone();
    let v = id.clone();
    let change = id.clone();
    let busy = id.clone();
    let disabled = computed(move || review::sending(&busy));
    let note_id = match surface {
        Surface::Inbox => "inbox-note-input",
        Surface::Inspector => "rp-review-note",
        Surface::Change => "change-review-note",
    };
    let field = input(label)
        .element_ref(&note)
        .test_id(note_id)
        .multiline(true)
        .value(move || review::draft(&v))
        .on_change(move |s: &str| review::set_draft(&change, s.to_owned()))
        .readonly(move || disabled.get())
        .h(px(62.))
        .px(px(10.))
        .rounded(px(7.))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::control_bg())
        .text_size(px(13.))
        .text_color(palette::text_primary());
    let title = format!("{} · Run #{}", t.title, t.number);
    let choices = computed({
        let t = t.clone();
        move || t.options()
    });
    view()
        .test_id(&format!("review-row-{}", t.row))
        .min_w(px(0.))
        .gap(px(9.))
        .child(
            text(title)
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(label)
                .text_size(px(13.))
                .text_color(palette::text_primary()),
        )
        .child(field)
        .child(unseen(&t))
        .child(dynamic(move || problem.get().map(muted)))
        .child(dynamic(move || {
            let options = choices.get();
            if options.is_empty() {
                return None;
            }
            let mut buttons = view().min_w(px(0.)).gap(px(12.));
            for (i, option) in options.into_iter().enumerate() {
                let changes = matches!(option.answer, GateAnswer::RequestChanges { .. });
                let editing = revise.get();
                if editing && !changes {
                    continue;
                }
                let checked = preview.get();
                let show = checked.as_ref().unwrap_or(&option);
                if changes && (show.effect == Effect::Revise || count.get() > 0) {
                    buttons = buttons.child(muted(drafts::count_label(count.get())));
                }
                let ready =
                    !editing || checked.as_ref().is_some_and(|p| p.effect == Effect::Revise);
                if editing {
                    buttons = buttons.child(revision(checked.as_ref()));
                }
                let OptionShown {
                    answer,
                    explanation,
                    label,
                    effect,
                } = show.clone();
                let open = changes && effect == Effect::Revise && !editing;
                let name = if editing {
                    "Send request".to_string()
                } else {
                    label
                };
                let test = if editing {
                    "review-send".into()
                } else {
                    surface.control(&answer)
                };
                let send = t.clone();
                let primary = editing || i == 0;
                let unavailable = move || !ready || disabled.get() || (!changes && blocked.get());
                let b = button()
                    .test_id(&test)
                    .accessibility_label(name.clone())
                    .accessibility_description(explanation.clone())
                    .disabled(unavailable)
                    .disabled_style(|s| {
                        s.bg(palette::segmented_track_bg())
                            .border_color(palette::field_border())
                    })
                    .px(px(12.))
                    .py(px(8.))
                    .min_w(px(0.))
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(if primary {
                        palette::nav_active_bg()
                    } else {
                        palette::control_bg()
                    })
                    .border_1()
                    .border_color(palette::field_border())
                    .child(
                        text(name)
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || {
                                if unavailable() {
                                    palette::text_muted()
                                } else if primary {
                                    palette::nav_active_fg()
                                } else {
                                    palette::text_primary()
                                }
                            }),
                    )
                    .on_press(move || {
                        if open {
                            note.focus();
                            drafts::show(&send, true);
                        } else if let Some(checked) = &checked {
                            review::send_preview(&send, checked);
                        } else {
                            review::submit(&send, answer.clone());
                        }
                    });
                buttons = buttons.child(view().gap(px(5.)).child(muted(explanation)).child(b));
            }
            if revise.get() {
                let cancel = t.clone();
                buttons = buttons.child(
                    button()
                        .test_id("review-cancel")
                        .accessibility_label("Cancel")
                        .disabled(move || disabled.get())
                        .p(px(7.))
                        .items_center()
                        .child(
                            text("Cancel")
                                .text_size(px(13.))
                                .text_color(palette::text_primary()),
                        )
                        .on_press(move || {
                            note.focus();
                            drafts::show(&cancel, false);
                        }),
                );
            }
            Some(buttons.into_element())
        }))
        .child(dynamic(move || {
            review::feedback(&id).map(|s| {
                view()
                    .test_id("review-feedback")
                    .child(muted(s))
                    .into_element()
            })
        }))
        .into_element()
}

fn revision(option: Option<&OptionShown>) -> AnyElement {
    let Some(option) = option else {
        return muted("Waiting for a checked preview…");
    };
    let GateAnswer::RequestChanges { note } = &option.answer else {
        return view().into_element();
    };
    let mut preview = view()
        .gap(px(6.))
        .p(px(10.))
        .min_w(px(0.))
        .rounded(px(7.))
        .bg(palette::control_bg())
        .child(muted("What will be sent"))
        .child(
            text(note.clone().unwrap_or_else(|| "No note".into()))
                .test_id("review-preview")
                .text_size(px(13.))
                .text_color(palette::text_primary())
                .selectable(true),
        );
    if option.effect != Effect::Revise {
        preview=preview.child(muted("This answer no longer requests a revision. Edit the note or cancel to choose another answer."));
    }
    preview.into_element()
}
