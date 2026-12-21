//! Window-local search of the same passages the help tools return.
use factory_ui_common::controls::button;
use factory_ui_kit::sidebar;
use nsh_base::{Command, CommandApi, CommandEntry, CommandItem, command};
use nsh_core::{
    element::{KeyOptions, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{Location, contents, guides, navigate, palette, reference};
use crate::ui::icons;

const BATCH: usize = 8;

#[derive(Clone, Default)]
struct Search {
    query: SharedString,
    more: usize,
}

fn search() -> Signal<Search> {
    global::<Search>()
}

fn change(query: &SharedString) {
    search().set(Search {
        query: query.clone(),
        more: 0,
    });
}

#[derive(Clone, PartialEq)]
struct Passage {
    id: String,
    target: Location,
    excerpt: String,
    source: String,
    heading: String,
}

impl Passage {
    fn item(&self) -> CommandItem {
        CommandItem::new(
            self.id.clone(),
            format!("{} — {}", self.source, self.heading),
        )
    }

    fn row(&self) -> View {
        view()
            .test_id(&format!("docs-hit-{}", self.id))
            .p(px(9.))
            .gap(px(3.))
            .child(
                text(self.source.clone())
                    .text_size(sidebar::label(11.5))
                    .text_color(palette::text_muted()),
            )
            .child(
                text(self.heading.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(sidebar::label(13.))
                    .text_color(palette::text_primary()),
            )
            .child(
                text(self.excerpt.clone())
                    .number_of_lines(4u32)
                    .text_size(sidebar::label(12.))
                    .text_color(palette::text_secondary()),
            )
    }
}

pub(super) fn sidebar() -> impl IntoElement {
    let field = component_ref::<Command>();
    let query = computed(|| search().with(|s| s.query.clone()));
    let limit = computed(|| search().with(|s| BATCH + s.more));
    let active = move || query.with(|q| !q.trim().is_empty());
    // One extra match tells us when to offer more. Compute synchronously
    // so an older query can never replace a later one.
    let hits = computed(move || {
        query.with(|q| {
            if q.trim().is_empty() || reference::is_address(q) {
                Vec::new()
            } else {
                guides::catalog()
                    .search(q, limit.get() + 1)
                    .into_iter()
                    .map(|hit| Passage {
                        id: format!("{}#{}", hit.page.id, hit.heading.id),
                        target: Location {
                            page: hit.page.id.clone(),
                            section: Some(hit.heading.id.clone()),
                        },
                        excerpt: hit.excerpt,
                        heading: hit.heading.text.clone(),
                        source: match &hit.page.module {
                            Some(module) => format!("{} · {}", hit.page.title, module.name),
                            None => hit.page.title.clone(),
                        },
                    })
                    .collect()
            }
        })
    });
    let focus = move || {
        if let Some(api) = field.api::<CommandApi>() {
            api.focus();
        }
    };
    on_key_with(
        "mod+f",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| focus(),
    );

    let search_box = command()
        .component_ref(&field)
        .test_id("docs-results")
        .accessibility_label("Search results")
        .search_accessibility_label("Search the manual")
        .placeholder("Search the manual")
        .search_bar_class("mx-2.5 my-2.5 px-2 h-[30px] flex-row items-center gap-1.5 rounded-md border border-border bg-background focus-within:border-primary")
        .search_class("flex-1 min-w-0 text-[13px] text-foreground")
        .search_prefix(icons::search(palette::text_muted()))
        .search_suffix(when(
            move || query.with(|q| !q.is_empty()),
            move || {
                button()
                    .test_id("docs-clear")
                    .accessibility_label("Clear search")
                    .on_press(move || {
                        change(&SharedString::default());
                        focus();
                    })
                    .p(px(3.))
                    .child(icons::close_x(palette::text_muted()))
            },
        ))
        .filterable(false)
        .query(move || Some(query.get()))
        .on_query_change(change)
        .items(move || {
            if let Some(target) = query.with(|q| reference::resolve(q))
                && let Some(page) = guides::catalog().page(&target.page)
            {
                return vec![CommandItem::new("reference", format!("Open {}", page.title))];
            }
            let limit = limit.get();
            hits.with(|hits| {
                let mut items = hits.iter().take(limit).map(Passage::item).collect::<Vec<_>>();
                if hits.len() > limit {
                    items.push(CommandItem::new("more", "Show more results"));
                }
                items
            })
        })
        .on_select(move |id: &SharedString| match id.as_str() {
            "reference" => {
                if let Some(location) = query.with_untracked(|q| reference::resolve(q)) {
                    navigate(location);
                    change(&SharedString::default());
                }
            }
            "more" => {
                let next = hits.with_untracked(|rows| rows.get(limit.get_untracked()).map(|hit| hit.id.clone()));
                search().update(|s| s.more += BATCH);
                if let Some(api) = field.api::<CommandApi>() {
                    api.focus();
                    if let Some(next) = next { api.highlight(next); }
                }
            }
            _ => {
                let target = hits.with_untracked(|rows| rows.iter().find(|hit| hit.id == id.as_str()).map(|hit| hit.target.clone()));
                if let Some(location) = target {
                    navigate(location);
                }
            }
        })
        .empty(when(active, move || {
            text(move || if query.with(|q| reference::is_address(q)) {
                "This reference is unavailable in the installed manual. Press Escape to return to Contents."
            } else {
                "No matches. Try another search or press Escape to return to Contents."
            })
            .text_size(sidebar::label(13.))
            .p(px(18.))
            .text_color(palette::text_secondary())
        }))
        .list_class("mx-2.5")
        .item_class("rounded-md focus:bg-accent")
        .render_item(move |entry: &CommandEntry| match entry.id.as_str() {
            "reference" => view().child(
                text("Press Return to open this manual reference.")
                    .text_size(sidebar::label(13.))
                    .p(px(8.))
                    .text_color(palette::text_secondary()),
            ).into_element(),
            "more" => view().test_id("docs-more").p(px(9.)).child(
                text(entry.label.clone())
                    .text_size(sidebar::label(13.))
                    .text_color(palette::link_blue()),
            ).into_element(),
            _ => {
                // A heading can match successive queries with different
                // excerpts while the native list retains its keyed row.
                let id = entry.id.clone();
                let hit = computed(move || hits.with(|rows| rows.iter().find(|hit| hit.id == id.as_str()).cloned()));
                dynamic(move || hit.with(|h| h.as_ref().map(Passage::row)))
            }
        })
        .min_h(px(0.))
        .style_when(active, |s| s.flex_1());
    view()
        .w(px(260.))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(search_box)
        .child(when(move || !active(), contents::contents))
}
