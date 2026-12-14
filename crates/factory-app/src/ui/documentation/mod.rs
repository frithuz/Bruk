//! The installed manual, independent of the project and of the help server.
mod contents;
mod navigation;
mod reader;
mod reference;
mod search;

use navigation::{Visit, navigate};

use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{WindowRef, current_window, window},
    prelude::*,
};

use super::palette;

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

#[derive(Clone, Default)]
struct Documentation {
    open: bool,
    window: Option<WindowRef>,
    current: Visit,
    back: Vec<Visit>,
    forward: Vec<Visit>,
    notice: Option<&'static str>,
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

pub(crate) fn workflow_reference() {
    open_guide("bruk://manual/workflows/statecharts");
}

pub(crate) fn module_api() {
    open_guide("bruk://manual/modules#writing-a-module");
}

fn open_guide(uri: &str) {
    if let Some(target) = reference::resolve(uri) {
        navigate(target);
    } else {
        state().update(|s| s.notice = Some("This guide is unavailable in the installed manual."));
    }
    open();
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
        .title(factory_store::window_title("Documentation"))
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
    let visit = computed(|| state().with(|s| s.current.clone()));
    let target = computed(move || visit.with(|v| v.location));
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
                .child(search::sidebar())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            nsh_base::toolbar()
                                .accessibility_label("Documentation navigation")
                                .h(px(46.))
                                .items_center()
                                .px(px(16.))
                                .gap(px(10.))
                                .border_b_1()
                                .border_color(palette::divider_color())
                                .child(navigation::controls())
                                .child(contents::outline(target))
                                .child(reference::copy_button(target)),
                        )
                        .child(navigation::notice())
                        .child(reader::reader(visit, navigation::follow)),
                ),
        )
}
