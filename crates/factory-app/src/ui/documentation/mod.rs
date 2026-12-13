//! The installed manual, independent of the project and of the help server.
mod contents;
mod reader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Location {
    page: &'static str,
    section: Option<&'static str>,
}

impl Default for Location {
    fn default() -> Self {
        Self {
            page: "index",
            section: None,
        }
    }
}

use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{WindowRef, current_window, window},
    prelude::*,
};

use super::palette;

#[derive(Clone, Default)]
struct Documentation {
    open: bool,
    window: Option<WindowRef>,
    current: Location,
    expanded: std::collections::BTreeSet<&'static str>,
}

fn state() -> Signal<Documentation> {
    global::<Documentation>()
}

pub(crate) fn open() {
    if let Some(window) = state().with(|s| s.window.clone()) {
        window.focus();
    } else {
        state().update(|s| s.open = true);
    }
}

fn close() {
    state().update(|s| {
        s.open = false;
        s.window = None;
    });
}

pub(crate) fn close_if_focused() -> bool {
    let focused = state().with(|s| {
        s.window
            .as_ref()
            .and_then(WindowRef::state)
            .is_some_and(|w| w.focused)
    });
    if focused {
        close();
    }
    focused
}

fn navigate(location: Location) {
    state().update(|s| {
        s.current = location;
        s.expand_parents();
    });
}

pub(crate) fn documentation_window() -> impl IntoElement {
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(px(38.));
    let mut attrs = WindowAttributes::default();
    attrs.title_bar = Some(title_bar);
    attrs.resizable = Some(true);
    attrs.min_size = Some(Some(Size::new(px(760.), px(480.))));
    attrs.close_on_escape = Some(false);

    window()
        .id("documentation")
        .kind(WindowKind::Normal)
        .parent(crate::store::MAIN_WINDOW_ID)
        .default_size(Size::new(px(1040.), px(740.)))
        .default_position(WindowPosition::ParentCenter)
        .title("Documentation")
        .attributes(attrs)
        .open(|| state().with(|s| s.open))
        .on_open_change(|change| {
            if !change.open {
                close();
            }
        })
        .content(surface)
}

fn surface() -> impl IntoElement {
    state().update(|s| s.window = Some(current_window()));
    let target = computed(|| state().with(|s| s.current));
    view()
        .flex_1()
        .min_h(px(0.))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(
            view()
                .h(px(38.))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .bg(palette::header_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .window_drag(true)
                .child(
                    text("Documentation")
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_1()
                .min_h(px(0.))
                .child(
                    view()
                        .w(px(260.))
                        .flex_shrink_0()
                        .bg(palette::sidebar_bg())
                        .border_r_1()
                        .border_color(palette::border_color())
                        .child(contents::contents()),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            view()
                                .flex_row()
                                .h(px(46.))
                                .items_center()
                                .px(px(16.))
                                .gap(px(10.))
                                .border_b_1()
                                .border_color(palette::divider_color())
                                .child(contents::outline(target)),
                        )
                        .child(reader::reader(target, |source, url| {
                            if let factory_manual::Link::Manual(page, heading) = source.resolve(url)
                            {
                                navigate(Location {
                                    page: page.id,
                                    section: heading.map(|h| h.id),
                                });
                            }
                        })),
                ),
        )
}
