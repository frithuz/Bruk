use super::*;
use factory_store::review::{self, drafts};
use factory_ui_common::controls::input;
pub(super) use factory_workflows::run_description::review::Section;
use nsh_core::element::after_answer;

fn focus_note(anchor: ElementRef, requested: Signal<Option<bool>>) {
    after_answer(move || {
        requested.set(None);
        if anchor.node().is_some() {
            anchor.focus();
            reveal(anchor);
            anchor.set_accessibility_focus();
        }
    });
}

pub(super) fn editor(ctx: Context, section: Section) -> impl IntoElement {
    let gate = stored(ctx.gate.get().expect("Only gate sections have notes"));
    let target = computed(move || {
        gate.with(|id| review::target(id))
            .filter(|t| ctx.run.with(|id| &t.run == id))
    });
    let section = stored(section);
    let note = computed(move || gate.with(|id| section.with(|s| drafts::note(id, &s.id))));
    let present = computed(move || note.with(Option::is_some));
    let allowed =
        computed(move || target.with(|t| t.as_ref().is_some_and(|t| present.get() || t.revises())));
    let busy = computed(move || gate.with(|id| review::sending(id)));
    let changed = computed(move || {
        if !present.get() {
            return false;
        }
        ctx.page.run.with(|r| {
            let Some(original) = gate.with(|gate| r.facts.changes.gates.get(gate)) else {
                return false;
            };
            let Some(new) = latest(r, original) else {
                return original.lane.is_some();
            };
            ctx.page.description.with(|d| {
                let current = d.change(r, new);
                section.with(|s| s.changed(&current))
            })
        })
    });
    let anchor = |suffix| {
        let name = section.with(|s| ctx.key(&format!("note-{}-{suffix}", s.id)));
        let a = in_view(name.as_str());
        a.on_focus_in(move || reveal(a));
        a
    };
    let add = anchor("add");
    let field = anchor("text");
    let remove = anchor("remove");
    // The disclosure that initiated the edit unmounts. Schedule
    // focus from the owner that survives both editor states.
    let requested = signal(None);
    effect(move || {
        if let Some(editing) = requested.get()
            && editing == present.get()
        {
            focus_note(if editing { field } else { add }, requested);
        }
    });
    let title = section.with(|s| format!("part {}. {}", s.number, s.title));
    when(
        move || allowed.get(),
        move || {
            let title = title.clone();
            view()
                .min_w(px(0.))
                .p(px(14.))
                .gap(px(6.))
                .child(dynamic(move || {
                    let Some(t) = target.get() else {
                        return view().into_element();
                    };
                    if !present.get() {
                        return inspector::link("Add a note", move || {
                            requested.set(Some(true));
                            drafts::set_note(&t, section.get(), Some(String::new()));
                        })
                        .test_id("rp-add-note")
                        .element_ref(&add)
                        .accessibility_label(format!("Add a note to {title}"))
                        .disabled(move || busy.get())
                        .into_element();
                    }
                    let write = t.clone();
                    view()
                        .gap(px(7.))
                        .min_w(px(0.))
                        .child(when(
                            move || changed.get(),
                            || {
                                inspector::label("Written before this part changed")
                                    .test_id("rp-note-changed")
                            },
                        ))
                        .child(inspector::label("What should change here?"))
                        .child(
                            input(format!("What should change here? · {title}"))
                                .element_ref(&field)
                                .test_id("rp-part-note")
                                .multiline(true)
                                .value(move || {
                                    note.with(|n| {
                                        n.as_ref().map(|n| n.text.clone()).unwrap_or_default()
                                    })
                                })
                                .on_change(move |s: &str| {
                                    drafts::set_note(&write, section.get(), Some(s.to_owned()))
                                })
                                .disabled(move || busy.get())
                                .min_w(px(0.))
                                .h(px(72.))
                                .p(px(9.))
                                .rounded(px(7.))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::control_bg())
                                .text_size(px(14.))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            inspector::link("Remove note", move || {
                                requested.set(Some(false));
                                drafts::set_note(&t, section.get(), None);
                            })
                            .test_id("rp-remove-note")
                            .element_ref(&remove)
                            .accessibility_label(format!("Remove note from {title}"))
                            .disabled(move || busy.get()),
                        )
                        .into_element()
                }))
        },
    )
}
