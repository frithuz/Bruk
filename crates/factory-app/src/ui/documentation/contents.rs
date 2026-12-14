//! The root index lists Managing modules among everyday tasks. Promote
//! just that page out of the API guide, keeping the index's link order.
use factory_manual::{Link, Page, page};
use factory_ui_common::controls::{button, select};
use factory_ui_kit::long_text::TextInRow;
use nsh_base::{SelectItem, SelectValue};
use nsh_core::{RevealOptions, ScrollAlignment, prelude::*};

use super::{Documentation, Location, navigate, palette, state};
use crate::ui::icons;

const MANAGING: &str = "modules/managing";

fn topics(index: &'static Page) -> Vec<&'static Page> {
    let mut topics: Vec<&Page> = Vec::new();
    for link in index.links {
        if let Link::Manual(p, _) = index.resolve(link)
            && (p.parent == Some(index.id) || p.id == MANAGING)
            && !topics.iter().any(|other| other.id == p.id)
        {
            topics.push(p);
        }
    }
    topics
}

impl Documentation {
    pub(super) fn expand_parents(&mut self) {
        let mut id = self.current.location.page;
        while id != MANAGING
            && let Some(parent) = page(id).and_then(|p| p.parent)
        {
            if parent == "index" {
                break;
            }
            self.expanded.insert(parent);
            id = parent;
        }
    }
}

pub(super) fn contents() -> impl IntoElement {
    let index = page("index").unwrap();
    let mut list = view()
        .p(px(10.))
        .gap(px(2.))
        .child(topic(index, 0))
        .child(label("Using Bruk"));
    for p in topics(index) {
        if p.id == "modules" {
            list = list.child(label("Building on Bruk"));
        }
        list = list.child(topic(p, 0));
    }
    scroll()
        .test_id("docs-contents")
        .label("Contents")
        .flex_1()
        .min_h(px(0.))
        .child(list)
}

fn label(title: &'static str) -> impl IntoElement {
    text(title)
        .px(px(8.))
        .pt(px(14.))
        .pb(px(4.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_muted())
}

/// Selection can precede the row mounting, as when a reference opens a
/// collapsed branch or the reader returns from search.
pub(super) fn tracked_row(selected: Memo<bool>) -> View {
    let row = element_ref();
    let laid_out = signal(false);
    effect(move || {
        if laid_out.get() && selected.get() {
            row.reveal(
                RevealOptions::default()
                    .vertical(ScrollAlignment::Nearest)
                    .animated(false),
            );
        }
    });
    view()
        .element_ref(&row)
        .on_layout(move |_: &Bounds<Points>| laid_out.set(true))
}

fn topic(p: &'static Page, depth: usize) -> AnyElement {
    let selected = computed(move || state().with(|s| s.current.location.page == p.id));
    let expanded = computed(move || state().with(|s| s.expanded.contains(p.id)));
    let children = move || {
        p.children()
            .filter(|child| p.parent.is_some() && child.id != MANAGING)
    };
    let mut line = tracked_row(selected)
        .flex_row()
        .items_center()
        .pl(px(14. * depth as f32));
    if children().next().is_some() {
        line = line.child(
            button()
                .test_id(&format!("docs-toggle-{}", p.id))
                .accessibility_label(format!("Subtopics of {}", p.title))
                .expanded(move || Some(expanded.get()))
                .on_press(move || {
                    state().update(|s| {
                        if !s.expanded.remove(p.id) {
                            s.expanded.insert(p.id);
                        }
                    })
                })
                .size(px(24.))
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .border_1()
                .border_color(AdaptiveColor::TRANSPARENT)
                .focus_visible(|s| s.border_color(palette::link_blue()))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .child(dynamic(move || {
                    if expanded.get() {
                        icons::chevron_down(palette::text_muted()).into_element()
                    } else {
                        icons::chevron_right(palette::text_muted()).into_element()
                    }
                })),
        );
    } else {
        line = line.child(view().w(px(24.)));
    }
    line = line.child(
        button()
            .test_id(&format!("docs-topic-{}", p.id))
            .accessibility_label(p.title)
            .selected(move || selected.get())
            .on_press(move || {
                navigate(Location {
                    page: p.id,
                    section: None,
                })
            })
            .flex_1()
            .min_w(px(0.))
            .py(px(6.))
            .px(px(8.))
            .rounded(px(7.))
            .border_1()
            .border_color(AdaptiveColor::TRANSPARENT)
            .focus_visible(|s| s.border_color(palette::link_blue()))
            .bg(move || {
                if selected.get() {
                    palette::nav_active_bg()
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .hover(move |s| {
                if selected.get() {
                    s
                } else {
                    s.bg(palette::sidebar_hover_bg())
                }
            })
            .child(
                text(p.title)
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if selected.get() {
                            palette::nav_active_fg()
                        } else {
                            palette::text_primary()
                        }
                    }),
            ),
    );
    view()
        .child(line)
        .child(when(
            move || expanded.get(),
            move || {
                view()
                    .gap(px(2.))
                    .children(children().map(|child| topic(child, depth + 1)))
            },
        ))
        .into_element()
}

pub(super) fn outline(target: Memo<Location>) -> impl IntoElement {
    let current = computed(move || target.get().page);
    dynamic(move || {
        let p = page(current.get()).unwrap();
        let mut bar = view()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .flex_1()
            .min_w(px(0.))
            .child(
                text(p.title)
                    .flex_1()
                    .shrink_and_truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD),
            );
        if p.headings.len() > 1 {
            bar = bar.child(
                select()
                    .test_id("docs-outline")
                    .accessibility_label("On this page")
                    .items(move || {
                        p.headings
                            .iter()
                            .skip(1)
                            .map(|h| {
                                SelectItem::new(
                                    h.id,
                                    format!(
                                        "{}{}",
                                        "　".repeat(h.level.saturating_sub(2) as usize),
                                        h.text
                                    ),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .value(|| SelectValue::Controlled(None))
                    .on_change(move |value: &Option<SharedString>| {
                        if let Some(h) = value.as_deref().and_then(|id| p.heading(id)) {
                            navigate(Location {
                                page: p.id,
                                section: Some(h.id),
                            });
                        }
                    })
                    .cover(false)
                    .placement(Placement::Bottom)
                    .align(Align::End)
                    .offset(px(4.))
                    .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
                    .item_class(
                        "px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent",
                    )
                    .trigger(
                        view()
                            .flex_row()
                            .gap(px(5.))
                            .items_center()
                            .px(px(9.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .child(text("On this page").text_size(px(12.5)))
                            .child(icons::chevron_down(palette::text_muted())),
                    ),
            );
        }
        bar
    })
}
