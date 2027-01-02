use super::*;
use factory_ui_common::controls::{choice_select, input};
use nav::{Filters, Show};
use nsh_base::SelectItem;
use nsh_core::element::announce_for_accessibility;

const KINDS: [(Show, &str); 7] = [
    (Show::Everything, "Everything"),
    (Show::Commands, "Commands"),
    (Show::Edits, "Edits"),
    (Show::Reads, "Reads and searches"),
    (Show::Messages, "Messages"),
    (Show::Problems, "Problems"),
    (Show::Running, "Running now"),
];

fn field(name: &'static str, width: f32) -> View {
    view()
        .flex_grow(1.)
        .min_w(px(0.))
        .basis(px(width))
        .gap(px(4.))
        .child(inspector::label(name))
}

fn steps(log: Log) -> impl IntoElement {
    let options = computed(move || {
        log.page.description.with(|d| {
            d.steps
                .iter()
                .map(|s| (s.key.clone(), s.title.clone()))
                .collect::<Vec<_>>()
        })
    });
    dynamic(move || {
        let choices = std::iter::once(SelectItem::new("all", "Whole run"))
            .chain(options.get().into_iter().enumerate().map(|(i, (_, name))| {
                SelectItem::new(i.to_string(), format!("{} · {name}", i + 1))
            }))
            .collect();
        choice_select("Step", "Whole run", choices, move || {
            Some(log.filters.with(|f| match &f.step {
                None => "all".into(),
                Some(key) => options.with(|opts| {
                    opts.iter()
                        .position(|(k, _)| k == key)
                        .map(|n| n.to_string())
                        .unwrap_or_default()
                        .into()
                }),
            }))
        })
        .test_id("rp-step-filter")
        .on_change(move |value: &Option<SharedString>| {
            let Some(value) = value.as_deref() else {
                return;
            };
            let step = value
                .parse::<usize>()
                .ok()
                .and_then(|i| options.with(|o| o.get(i).map(|v| v.0.clone())));
            nav::filter(|f| f.step = step);
        })
    })
}
fn kinds(log: Log) -> impl IntoElement {
    let choices = KINDS
        .iter()
        .map(|(_, label)| SelectItem::new(*label, *label))
        .collect();
    choice_select("Show", "Everything", choices, move || {
        let kind = log.filters.with(|f| f.show);
        KINDS
            .iter()
            .find(|item| item.0 == kind)
            .map(|item| SharedString::from(item.1))
    })
    .test_id("rp-kind-filter")
    .on_change(move |value: &Option<SharedString>| {
        if let Some((kind, _)) = KINDS
            .iter()
            .find(|(_, label)| value.as_deref() == Some(*label))
        {
            nav::filter(|f| f.show = *kind);
        }
    })
}

fn text_count(log: Log) -> String {
    let total = log.page.description.with(|d| d.entries.len());
    let noun = if total == 1 { "entry" } else { "entries" };
    format!("Showing {} of {total} {noun}", log.visible.get())
}

pub(super) fn summary(log: Log, choice: Signal<Option<bool>>, expanded: Memo<bool>) -> View {
    let active = move || log.filters.with(|f| *f != Filters::default());
    view()
        .flex_row()
        .flex_wrap()
        .min_w(px(0.))
        .gap(px(8.))
        .items_center()
        .child(
            text(move || text_count(log))
                .test_id("rp-entry-count")
                .text_size(px(13.))
                .text_color(palette::text_secondary()),
        )
        .child(
            inspector::link("Filters", move || {
                choice.set(Some(!expanded.get_untracked()))
            })
            .test_id("rp-filter-toggle")
            .expanded(move || Some(expanded.get()))
            .px(px(8.))
            .py(px(7.))
            .border_1()
            .border_color(palette::field_border()),
        )
        .child(when(active, move || {
            inspector::link("Clear filters", move || {
                nav::filter(|f| *f = Filters::default());
                nav::request_focus(nav::Focus::from(if expanded.get_untracked() {
                    "find"
                } else {
                    "log-heading"
                }));
            })
            .test_id("rp-clear-filters")
        }))
        .child(when(
            move || log.visible.get() == 0 && active(),
            move || inspector::label("No matching entries."),
        ))
}

pub(super) fn bar(
    log: Log,
    choice: Signal<Option<bool>>,
    expanded: Memo<bool>,
) -> impl IntoElement {
    let find = in_view("find");
    find.on_focus_in(move || reveal(find));
    let revision = computed(nav::find_revision);
    let initial = revision.get_untracked();
    effect(move || {
        if revision.get() != initial {
            choice.set(Some(true));
            after_answer(move || {
                find.focus();
                find.set_accessibility_focus();
                reveal(find);
            });
        }
    });
    // Results change immediately. Only the spoken count waits for
    // the last keystroke, even when the counts happen to be equal.
    let initial = log.filters.get_untracked();
    let last = signal(initial);
    let revision = signal(0u64);
    effect(move || {
        let f = log.filters.get();
        if f != last.get_untracked() {
            last.set(f);
            let expected = revision.get_untracked() + 1;
            revision.set(expected);
            spawn(async move {
                timer(std::time::Duration::from_millis(350)).await;
                if revision.get_untracked() == expected {
                    announce_for_accessibility(text_count(log));
                }
            });
        }
    });
    when(
        move || expanded.get(),
        move || {
            view()
                .test_id("rp-filters")
                .mx(px(14.))
                .gap(px(5.))
                .min_w(px(0.))
                .child(
                    view()
                        .min_w(px(0.))
                        .flex_row()
                        .flex_wrap()
                        .gap(px(9.))
                        .child(field("Step", 124.).child(steps(log)))
                        .child(field("Show", 134.).child(kinds(log)))
                        .child(
                            field("Find", 140.).child(
                                input("Find in Activity")
                                    .element_ref(&find)
                                    .test_id("rp-find")
                                    .placeholder("File, command or text")
                                    .value(move || log.filters.with(|f| f.query.clone()))
                                    .on_change(|s: &str| nav::filter(|f| f.query = s.to_owned()))
                                    .h(px(28.))
                                    .min_w(px(0.))
                                    .px(px(8.))
                                    .bg(palette::control_bg())
                                    .rounded(px(7.))
                                    .border_1()
                                    .border_color(palette::field_border())
                                    .text_size(px(13.))
                                    .text_color(palette::text_primary()),
                            ),
                        ),
                )
                .child(inspector::body(
                    "Find searches previews. Full output isn’t searched.",
                ))
        },
    )
}
