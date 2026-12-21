//! The root index lists Managing modules among everyday tasks. Promote
//! just that page out of the API guide, keeping the index's link order.
//! Installed module guides follow under Modules, one entry per module.
use factory_manual::{Catalog, Link, Page};
use factory_ui_common::controls::{focus_ring, select};
use factory_ui_kit::{long_text::TextInRow, sidebar};
use nsh_base::{SelectItem, SelectValue, Tree, TreeApi, TreeEntry, TreeItem, tree};
use nsh_core::prelude::*;

use super::{Documentation, Location, guides::catalog, navigate, palette, state};
use crate::ui::icons;

const MANAGING: &str = "modules/managing";

fn topics(index: &'static Page) -> Vec<&'static Page> {
    let mut topics: Vec<&Page> = Vec::new();
    for link in &index.links {
        if let Link::Manual(p, _) = index.resolve(link)
            && (p.parent.as_ref() == Some(&index.id) || p.id == MANAGING)
            && !topics.iter().any(|other| other.id == p.id)
        {
            topics.push(p);
        }
    }
    topics
}

impl Documentation {
    pub(super) fn expand_parents(&mut self) {
        let catalog = catalog();
        let mut id = self.current.location.page.as_str();
        while id != MANAGING
            && let Some(parent) = catalog.page(id).and_then(|p| p.parent.as_deref())
        {
            if parent == "index" {
                break;
            }
            self.expanded.insert(parent.to_owned());
            id = parent;
        }
    }
}

fn topic(catalog: &Catalog, p: &Page) -> TreeItem {
    TreeItem::new(p.id.clone(), title(p).to_owned()).children(
        catalog
            .children(p)
            .into_iter()
            .filter(|child| child.id != MANAGING && child.module == p.module)
            .map(|child| topic(catalog, child)),
    )
}

/// A module's entry is named after the module. Its pages keep their own titles.
fn title(p: &Page) -> &str {
    match &p.module {
        Some(module) if p.parent.as_deref() == Some("index") => &module.name,
        _ => &p.title,
    }
}

fn items() -> Vec<TreeItem> {
    let catalog = catalog();
    let index = factory_manual::page("index").unwrap();
    let mut items = vec![TreeItem::new(index.id.clone(), index.title.clone())];
    items.extend(topics(index).into_iter().map(|p| topic(&catalog, p)));
    items.extend(catalog.modules().map(|p| topic(&catalog, p)));
    items
}

fn open_topic(id: &str) {
    let catalog = catalog();
    let Some(p) = catalog.page(id) else { return };
    let location = Location {
        page: p.id.clone(),
        section: None,
    };
    if state().with_untracked(|s| s.current.location != location) {
        navigate(location);
    }
}

pub(super) fn contents() -> impl IntoElement {
    let index = factory_manual::page("index").unwrap();
    let first = topics(index).first().map(|p| p.id.as_str());
    let first_module = computed(|| catalog().modules().next().map(|p| p.id.clone()));

    let handle = component_ref::<Tree>();
    let selected = computed(|| state().with(|s| s.current.location.page.clone()));
    // A link, history entry or search can select a page before its row
    // exists. Reveal it through the virtualized tree once mounted.
    let mounted = signal(false);
    effect(move || {
        if mounted.get()
            && let Some(api) = handle.api::<TreeApi>()
        {
            api.reveal_item(selected.get());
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
                            .cloned()
                            .map(SharedString::from)
                            .collect::<Vec<_>>()
                    }))
                })
                .on_expanded_change(|ids: &Vec<SharedString>| {
                    state().update(|s| {
                        let catalog = catalog();
                        s.expanded = ids
                            .iter()
                            .filter_map(|id| catalog.page(id).map(|p| p.id.clone()))
                            .collect()
                    });
                })
                .item_class("group")
                .render_item(move |entry: &TreeEntry| {
                    // A removed guide's row can render once more before the tree updates.
                    let catalog = catalog();
                    let Some(p) = catalog.page(&entry.id) else {
                        return view();
                    };
                    let id = p.id.clone();
                    let active = computed(move || selected.get() == id);
                    let mut row = view().mx(px(10.)).my(px(2.));
                    if Some(p.id.as_str()) == first {
                        row = row.child(label("Using Bruk"));
                    } else if p.id == "modules" {
                        row = row.child(label("Building on Bruk"));
                    } else if Some(p.id.as_str()) == first_module.get_untracked().as_deref() {
                        row = row.child(label("Modules"));
                    }
                    let mut line = view()
                        .flex_row()
                        .items_center()
                        .rounded(px(7.))
                        .group_focus_visible(focus_ring)
                        .ml(px(14. * entry.depth as f32));
                    if entry.folder {
                        let id = p.id.clone();
                        line = line.child(
                            view()
                                .test_id(&format!("docs-toggle-{}", p.id))
                                .size(px(24.))
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                                .child(dynamic(move || {
                                    sidebar::disclosure(state().with(|s| s.expanded.contains(&id)))
                                })),
                        );
                    } else {
                        line = line.child(view().w(px(24.)));
                    }
                    // Like Projects, the label itself opens an overview without
                    // toggling it. The rest of the row is the tree's disclosure.
                    let id = p.id.clone();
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
                                    open_topic(&id);
                                })
                                .flex_1()
                                .min_w(px(0.))
                                .py(sidebar::row_padding(6.))
                                .px(px(8.))
                                .rounded(px(7.))
                                .bg(move || {
                                    if active.get() {
                                        palette::nav_active_bg()
                                    } else {
                                        palette::transparent()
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
                                    text(title(p).to_owned())
                                        .text_size(sidebar::label(13.))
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
        .text_size(sidebar::label(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_muted())
}

pub(super) fn outline(target: Memo<Location>) -> impl IntoElement {
    let current = computed(move || target.get().page);
    dynamic(move || {
        let book = catalog();
        let Some(p) = book.page(&current.get()) else {
            return view();
        };
        let mut bar = view()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .flex_1()
            .min_w(px(0.))
            .child(
                text(p.title.clone())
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
                        let catalog = catalog();
                        let Some(p) = catalog.page(&current.get()) else {
                            return Vec::new();
                        };
                        p.headings
                            .iter()
                            .skip(1)
                            .map(|h| {
                                SelectItem::new(
                                    h.id.clone(),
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
                        if let Some(id) = value {
                            navigate(Location {
                                page: current.get_untracked(),
                                section: Some(id.to_string()),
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
