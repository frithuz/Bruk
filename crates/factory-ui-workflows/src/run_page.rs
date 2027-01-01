//! A shared snapshot and a stable toolbar. Each view subscribes to
//! just the facts it draws, independent of the operator's selection.
use factory_store::{
    self as store,
    run_page::{self as nav, Activity, Main, Screen},
};
use factory_ui_common::controls::{button, detail_tab};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::{RunExecutionState, WorkflowRunViewData, run_description::Description};
use nsh_core::{element::desktop::MenuItem, prelude::*};
use std::sync::Arc;

mod header;

#[derive(Clone, Copy)]
struct Page {
    id: Memo<String>,
    run: Memo<WorkflowRunViewData>,
    description: Memo<Arc<Description>>,
    screen: Memo<Screen>,
}
impl Page {
    fn new() -> Self {
        let run = computed(store::active_workflow_run);
        let id = computed(|| store::audit::active_run_id().unwrap_or_default());
        let description = computed(move || run.with(|view| Arc::new(Description::from_view(view))));
        Self {
            id,
            run,
            description,
            screen: computed(nav::screen),
        }
    }
}

pub fn run_page_view() -> impl IntoElement {
    let page = Page::new();
    view()
        .test_id("rp-page")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .bg(palette::canvas_bg())
        .child(header::toolbar(page))
        .child(content(page))
}

fn content(page: Page) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .child(header::heading(page))
        .child(dynamic(move || {
            let screen = page.screen.get();
            let mut area = view()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .role(AccessibilityRole::TabPanel)
                .label(screen.label().to_owned());
            if !matches!(screen, Screen::Main(_)) {
                area = area.child(back_button());
            }
            area
        }))
}
fn back_button() -> impl IntoElement {
    button()
        .test_id("rp-back")
        .accessibility_label(|| Some(SharedString::from(nav::return_label())))
        .on_press(nav::back)
        .flex_row()
        .items_center()
        .self_start()
        .p(px(7.))
        .mx(px(12.))
        .gap(px(4.))
        .rounded(px(7.))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(icons::chevron_left(palette::accent_text()))
        .child(
            text(nav::return_label)
                .text_size(px(13.))
                .text_color(palette::accent_text()),
        )
}

/// The application and palette can use these same actions when the
/// complete page replaces the original run layout.
pub fn view_menu_items(enabled: bool) -> Vec<MenuItem> {
    nav::COMMANDS
        .iter()
        .map(|command| {
            MenuItem::new(command.label)
                .shortcut(command.shortcut)
                .disabled(!enabled)
                .on_select(command.perform)
        })
        .collect()
}

pub fn find_menu_item(active: bool) -> MenuItem {
    MenuItem::new("Find in Activity…")
        .shortcut("mod+f")
        .disabled(!active)
        .on_select(nav::find)
}
