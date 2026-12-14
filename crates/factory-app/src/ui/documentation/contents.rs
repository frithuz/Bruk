//! The root index lists Managing modules among everyday tasks. Promote
//! just that page out of the API guide, keeping the index's link order.
use factory_manual::{Link, Page, page};
use factory_ui_common::controls::{focus_ring, select};
use factory_ui_kit::long_text::TextInRow;
use nsh_base::{SelectItem, SelectValue, Tree, TreeApi, TreeEntry, TreeItem, tree};
use nsh_core::prelude::*;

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

fn topic(p: &'static Page) -> TreeItem {
    TreeItem::new(p.id, p.title)
        .children(p.children().filter(|child| child.id != MANAGING).map(topic))
}

fn open_topic(id: &str) {
    let Some(p) = page(id) else { return };
    let location = Location {
        page: p.id,
        section: None,
    };
    if state().with_untracked(|s| s.current.location != location) {
        navigate(location);
    }
}

pub(super) fn contents() -> impl IntoElement {
    let index = page("index").unwrap();
    let topics = topics(index);
    let first = topics.first().map(|p| p.id);
    let mut items = vec![TreeItem::new(index.id, index.title)];
    items.extend(topics.into_iter().map(topic));

    let handle = component_ref::<Tree>();
    let selected = computed(|| state().with(|s| s.current.location.page));
    // A link, history entry or search can select a page before its row
    // exists. Reveal it through the virtualized tree once mounted.
    let mounted = signal(false);
    effect(move || {
        if mounted.get()
            && let Some(api) = handle.api::<TreeApi>()
        {
            api.reveal_item(selected.get().to_owned());
        }
    });
    view()
        .test_id("docs-contents")
        .on_layout(move |_: &Bounds<Points>| mounted.set(true))
        .flex_1()
        .min_h(px(0.))
        .child(
            tree()
                .component_ref(&handle)
                .accessibility_label("Contents")
                .flex_1()
                .min_h(px(0.))
                .items(items)
                .selected(move || Some(SharedString::from(selected.get())))
                // Every folder also has its own overview. Moving the tree
                // selection shows it. Return and the arrows still disclose it.
                .on_selected_change(|id: &SharedString| open_topic(id))
                .on_action(|id: &SharedString| open_topic(id))
                .expanded(|| {
                    Some(state().with(|s| {
                        s.expanded
                            .iter()
                            .copied()
                            .map(SharedString::from)
                            .collect::<Vec<_>>()
                    }))
                })
                .on_expanded_change(|ids: &Vec<SharedString>| {
                    state().update(|s| {
                        s.expanded = ids.iter().filter_map(|id| page(id).map(|p| p.id)).collect()
                    });
                })
                .item_class("group")
                .render_item(move |entry: &TreeEntry| {
                    let p = page(&entry.id).unwrap();
                    let active = computed(move || selected.get() == p.id);
                    let mut row = view().mx(px(10.)).my(px(2.));
                    if Some(p.id) == first {
                        row = row.child(label("Using Bruk"));
                    } else if p.id == "modules" {
                        row = row.child(label("Building on Bruk"));
                    }
                    let mut line = view()
                        .flex_row()
                        .items_center()
                        .rounded(px(7.))
                        .group_focus_visible(focus_ring)
                        .ml(px(14. * entry.depth as f32));
                    if entry.folder {
                        line = line.child(
                            view()
                                .test_id(&format!("docs-toggle-{}", p.id))
                                .size(px(24.))
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                                .child(dynamic(move || {
                                    if state().with(|s| s.expanded.contains(p.id)) {
                                        icons::chevron_down(palette::text_muted()).into_element()
                                    } else {
                                        icons::chevron_right(palette::text_muted()).into_element()
                                    }
                                })),
                        );
                    } else {
                        line = line.child(view().w(px(24.)));
                    }
                    // Like Projects, the label itself opens an overview without
                    // toggling it. The rest of the row is the tree's disclosure.
                    row.child(
                        line.child(
                            view()
                                .test_id(&format!("docs-topic-{}", p.id))
                                .focusable(false)
                                .accessible(false)
                                .on_press(move || {
                                    if let Some(api) = handle.api::<TreeApi>() {
                                        api.focus();
                                    }
                                    open_topic(p.id);
                                })
                                .flex_1()
                                .min_w(px(0.))
                                .py(px(6.))
                                .px(px(8.))
                                .rounded(px(7.))
                                .bg(move || {
                                    if active.get() {
                                        palette::nav_active_bg()
                                    } else {
                                        AdaptiveColor::TRANSPARENT
                                    }
                                })
                                .hover(move |s| {
                                    if active.get() {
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
                                            if active.get() {
                                                palette::nav_active_fg()
                                            } else {
                                                palette::text_primary()
                                            }
                                        }),
                                ),
                        ),
                    )
                }),
        )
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
