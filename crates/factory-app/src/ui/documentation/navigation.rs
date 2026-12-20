use std::{cell::Cell, rc::Rc};

use factory_manual::{Link, Page};
use factory_ui_common::controls::button;
use nsh_core::prelude::*;

use super::{Documentation, Location, palette, state};
use crate::ui::icons;

/// Every visit owns its position. The reader and history share it without
/// making scrolling a reactive change that would itself trigger a reveal.
#[derive(Clone, Default)]
pub(super) struct Visit {
    pub location: Location,
    pub position: Rc<Cell<Option<Points>>>,
}

impl PartialEq for Visit {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.position, &other.position)
    }
}

impl Documentation {
    fn show(&mut self, next: Visit) {
        self.current = next;
        self.expand_parents();
        self.notice = None;
    }

    fn go(&mut self, back: bool) {
        let (from, to) = if back {
            (&mut self.back, &mut self.forward)
        } else {
            (&mut self.forward, &mut self.back)
        };
        if let Some(next) = from.pop() {
            to.push(self.current.clone());
            self.show(next);
        }
    }
}

pub(super) fn navigate(location: Location) {
    state().update(|s| {
        s.back.push(s.current.clone());
        s.forward.clear();
        s.show(Visit {
            location,
            ..Default::default()
        });
    });
}

pub(super) fn follow(source: &Page, url: &str) {
    let notice = match super::guides::catalog().resolve(source, url) {
        Link::Manual(page, heading) => {
            return navigate(Location {
                page: page.id.clone(),
                section: heading.map(|h| h.id.clone()),
            });
        }
        Link::Web | Link::Repository => "This link goes outside the offline manual.",
        Link::Broken if source.module.is_some() => {
            "This page or section is unavailable in the installed module."
        }
        Link::Broken => "This page or section is unavailable in this version of Bruk.",
    };
    state().update(|s| s.notice = Some(notice));
}

pub(super) fn controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("History")
        .gap(px(2.))
        .child(history_button(true))
        .child(history_button(false))
}

fn history_button(back: bool) -> impl IntoElement {
    let disabled = move || {
        state().with(|s| {
            if back {
                s.back.is_empty()
            } else {
                s.forward.is_empty()
            }
        })
    };
    button()
        .test_id(if back { "docs-back" } else { "docs-forward" })
        .accessibility_label(if back { "Back" } else { "Forward" })
        .on_press(move || state().update(|s| s.go(back)))
        .disabled(disabled)
        .size(px(28.))
        .rounded(px(6.))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(AdaptiveColor::TRANSPARENT)
        .focus_visible(|s| s.border_color(palette::link_blue()))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .opacity(move || if disabled() { 0.35_f32 } else { 1. })
        .child(if back {
            icons::chevron_left(palette::text_primary()).into_element()
        } else {
            icons::chevron_right(palette::text_primary()).into_element()
        })
}

pub(super) fn notice() -> impl IntoElement {
    let message = computed(|| state().with(|s| s.notice));
    when(
        move || message.get().is_some(),
        move || {
            view()
                .flex_row()
                .items_center()
                .px(px(14.))
                .py(px(6.))
                .bg(palette::subtle_surface_bg())
                .child(
                    text(move || message.get().unwrap_or_default())
                        .flex_1()
                        .text_size(px(12.5)),
                )
                .child(
                    button()
                        .accessibility_label("Dismiss")
                        .test_id("docs-dismiss")
                        .on_press(|| state().update(|s| s.notice = None))
                        .p(px(4.))
                        .child(icons::close_x(palette::text_muted())),
                )
        },
    )
}
