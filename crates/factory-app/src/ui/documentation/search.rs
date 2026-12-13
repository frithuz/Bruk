//! Window-local search of the same passages the help tools return.
use factory_manual::Hit;
use nsh_base::{button, input};
use nsh_core::{
    element::{KeyOptions, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{Location, contents, navigate, palette, reference};
use crate::ui::icons;

const BATCH: usize = 8;

#[derive(Clone, Default)]
struct Search {
    query: String,
    highlighted: usize,
    more: usize,
}

fn search() -> Signal<Search> {
    global::<Search>()
}

fn change(query: &str) {
    search().set(Search {
        query: query.to_owned(),
        ..Default::default()
    });
}

fn location(hit: &Hit) -> Location {
    Location {
        page: hit.page.id,
        section: Some(hit.heading.id),
    }
}

type Results = Memo<Vec<(Location, String)>>;

fn keys() -> KeyOptions {
    KeyOptions {
        when: When::Always,
        ..Default::default()
    }
}

pub(super) fn sidebar() -> impl IntoElement {
    let field = element_ref();
    let focused = signal(false);
    let query = computed(|| search().with(|s| s.query.clone()));
    let limit = computed(|| search().with(|s| BATCH + s.more));
    // One extra match tells us when to offer more. Compute synchronously
    // so an older query can never replace a later one.
    let hits = computed(move || {
        query.with(|q| {
            if q.trim().is_empty() || reference::is_address(q) {
                Vec::new()
            } else {
                factory_manual::search(q, limit.get() + 1)
                    .into_iter()
                    .map(|h| (location(&h), h.excerpt))
                    .collect()
            }
        })
    });
    on_key_with("mod+f", keys(), move |_| {
        field.focus();
        field.select_all();
    });
    let active = move || query.with(|q| !q.trim().is_empty());
    view()
        .w(px(260.))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(when(active, move || {
            on_key_with("escape", keys(), |_| change(""));
            view()
        }))
        .child(when(
            move || focused.get() && active(),
            move || {
                for (key, delta) in [("down", 1), ("up", -1)] {
                    on_key_with(
                        key,
                        KeyOptions {
                            repeat: true,
                            ..keys()
                        },
                        move |_| {
                            let count = hits.with_untracked(Vec::len).min(limit.get_untracked());
                            search().update(|s| {
                                s.highlighted = s
                                    .highlighted
                                    .saturating_add_signed(delta)
                                    .min(count.saturating_sub(1))
                            });
                        },
                    );
                }
                view()
            },
        ))
        .child(search_field(field, focused, query, hits))
        .child(when(move || !active(), contents::contents))
        .child(when(active, move || {
            scroll()
                .test_id("docs-results")
                .label("Search results")
                .flex_1()
                .min_h(px(0.))
                .child(dynamic(move || results(field, hits, limit.get(), query)))
        }))
}

fn search_field(
    field: ElementRef,
    focused: Signal<bool>,
    query: Memo<String>,
    hits: Results,
) -> impl IntoElement {
    view().p(px(10.)).child(
        view()
            .flex_row()
            .items_center()
            .px(px(8.))
            .gap(px(6.))
            .h(px(30.))
            .rounded(px(7.))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .focus_within(|s| s.border_color(palette::link_blue()))
            .child(icons::search(palette::text_muted()))
            .child(
                input()
                    .test_id("docs-search")
                    .label("Search the manual")
                    .element_ref(&field)
                    .placeholder("Search the manual")
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(13.))
                    .text_color(palette::text_primary())
                    .value(move || query.get())
                    .on_focus(move |_: &()| focused.set(true))
                    .on_blur(move |_: &()| focused.set(false))
                    .on_change(change)
                    .submit_behavior(SubmitBehavior::Submit)
                    .on_submit(move |value: &str| {
                        if reference::is_address(value) {
                            if let Some(location) = reference::resolve(value) {
                                navigate(location);
                                change("");
                            }
                            return;
                        }
                        let index = search().with_untracked(|s| s.highlighted);
                        if let Some(target) =
                            hits.with_untracked(|rows| rows.get(index).map(|r| r.0))
                        {
                            navigate(target);
                        }
                    }),
            )
            .child(when(
                move || query.with(|q| !q.is_empty()),
                move || {
                    button()
                        .test_id("docs-clear")
                        .accessibility_label("Clear search")
                        .on_press(move || {
                            change("");
                            field.focus();
                        })
                        .p(px(3.))
                        .child(icons::close_x(palette::text_muted()))
                },
            )),
    )
}

fn results(
    field: ElementRef,
    hits: Results,
    limit: usize,
    query: Memo<String>,
) -> impl IntoElement {
    let mut list = view().px(px(10.)).pb(px(12.)).gap(px(4.));
    let results = hits.get();
    let address = query.get();
    if reference::is_address(&address) {
        let prompt = if reference::resolve(&address).is_some() {
            "Press Return to open this manual reference."
        } else {
            "This reference is unavailable in the installed manual. Press Escape to return to Contents."
        };
        return list.child(
            text(prompt)
                .text_size(px(13.))
                .p(px(8.))
                .text_color(palette::text_secondary()),
        );
    }
    if results.is_empty() {
        list = list.child(
            text("No matches. Try another search or press Escape to return to Contents.")
                .text_size(px(13.))
                .p(px(8.))
                .text_color(palette::text_secondary()),
        );
    }
    for (index, (target, excerpt)) in results.iter().take(limit).enumerate() {
        list = list.child(row(index, *target, excerpt));
    }
    if results.len() > limit {
        list = list.child(
            button()
                .test_id("docs-more")
                .on_press(move || {
                    search().update(|s| {
                        s.more += BATCH;
                        s.highlighted = limit;
                    });
                    field.focus();
                })
                .p(px(9.))
                .child(
                    text("Show more results")
                        .text_size(px(13.))
                        .text_color(palette::link_blue()),
                ),
        );
    }
    list
}

fn row(index: usize, target: Location, excerpt: &str) -> impl IntoElement {
    let page = factory_manual::page(target.page).unwrap();
    let heading = page.heading(target.section.unwrap()).unwrap();
    let lit = computed(move || search().with(|s| s.highlighted == index));
    contents::tracked_row(lit).child(
        button()
            .test_id(&format!("docs-hit-{}#{}", page.id, heading.id))
            .accessibility_label(format!("{} — {}", page.title, heading.text))
            .selected(move || lit.get())
            .on_press(move || {
                search().update(|s| s.highlighted = index);
                navigate(target);
            })
            .p(px(9.))
            .gap(px(3.))
            .rounded(px(7.))
            .border_1()
            .border_color(move || {
                if lit.get() {
                    palette::card_selected_border()
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .bg(move || {
                if lit.get() {
                    palette::card_selected_bg()
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .hover(|s| s.bg(palette::sidebar_hover_bg()))
            .focus_visible(|s| s.border_color(palette::link_blue()))
            .child(
                text(page.title)
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            )
            .child(
                text(heading.text)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(13.)),
            )
            .child(
                text(excerpt.to_owned())
                    .number_of_lines(4u32)
                    .text_size(px(12.))
                    .text_color(palette::text_secondary()),
            ),
    )
}
