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

mod activity;
mod change;
mod header;
mod inspector;
mod latest;
mod review;
mod route;
mod story;
mod timeline;
mod work;

#[derive(Clone, Copy)]
struct Page {
    id: Memo<String>,
    run: nav::Active,
    activity: Memo<Arc<Vec<activity::Row>>>,
    description: Memo<Arc<Description>>,
    history: Memo<Arc<nav::history::History>>,
    screen: Memo<Screen>,
    route: Memo<Arc<route::Plan>>,
    selection: Memo<Option<nav::Selection>>,
}
impl Page {
    fn new() -> Self {
        let run = nav::Active;
        let id = computed(|| store::audit::active_run_id().unwrap_or_default());
        let description = computed(move || run.with(|view| Arc::new(Description::from_view(view))));
        let screen = computed(nav::screen);
        let route = computed(move || {
            if screen.get() != Screen::Main(Main::Route) {
                return Arc::default();
            }
            description.with(|d| run.with(|r| Arc::new(route::Plan::new(r, d))))
        });
        Self {
            id,
            history: nav::history::watch(id, screen),
            run,
            activity: activity::index(description),
            description,
            screen,
            route,
            selection: computed(nav::selection),
        }
    }
}

fn reveal(anchor: ElementRef) {
    anchor.reveal(
        RevealOptions::default()
            .vertical(ScrollAlignment::Nearest)
            .animated(false),
    );
}

pub(super) fn focus(key: impl Into<nav::Focus>) -> ElementRef {
    let key = key.into();
    let anchor = element_ref();
    let at = key.clone();
    anchor.on_focus_in(move || {
        if let Some(run) = store::audit::active_run_id() {
            nav::remember(&run, |m| m.reading.focus = Some(at.clone()));
        }
    });
    effect(move || {
        if nav::restore().as_ref() == Some(&key) {
            let to = key.clone();
            after_answer(move || {
                if anchor.node().is_some() && nav::arrival().2.as_ref() == Some(&to) {
                    anchor.focus();
                    anchor.reveal(
                        RevealOptions::default()
                            .vertical(ScrollAlignment::Nearest)
                            .animated(false),
                    );
                    anchor.set_accessibility_focus();
                    nav::arrived(&to);
                }
            });
        }
    });
    anchor
}

pub fn run_page_view() -> impl IntoElement {
    let page = Page::new();
    let empty = computed(move || page.run.with(WorkflowRunViewData::is_empty));
    view()
        .test_id("rp-page")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .bg(palette::canvas_bg())
        .child(when(
            move || empty.get(),
            move || {
                scroll().flex_1().child(dynamic(move || {
                    page.run
                        .with(|r| crate::workflow_run::workflow_run_empty_state(&r.workflow_name))
                }))
            },
        ))
        .child(when(
            move || !empty.get(),
            move || {
                view()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .child(header::toolbar(page))
                    .child(panes(page))
            },
        ))
}

fn panes(page: Page) -> impl IntoElement {
    use factory_ui_common::split;
    let narrow = signal(false);
    let shown = computed(store::workflow_run_inspector_visible);
    view()
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .on_layout(move |b: &Bounds<Points>| narrow.set(b.size.width.0 < 660.))
        .child(dynamic(move || {
            let id = page.id.get();
            let visible = move || shown.get();
            if narrow.get() {
                if visible() {
                    split::stacked(
                        "Step inspector divider",
                        content(page),
                        inspector::panel(page, &id),
                        525.,
                        300.,
                        144.,
                    )
                    .into_element()
                } else {
                    content(page).into_element()
                }
            } else {
                split::with_inspector(
                    "Step inspector divider",
                    content(page),
                    when(visible, move || inspector::panel(page, &id)),
                    294.,
                    376.,
                    242.,
                    visible,
                )
                .into_element()
            }
        }))
}

fn remembered_scroll(id: &str, pane: &str) -> Scroll {
    let offset = nav::recall(id, |memory| {
        memory.scroll.get(pane).copied().unwrap_or_default()
    });
    let id = id.to_owned();
    let pane = pane.to_owned();
    scroll()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .content_offset(offset)
        .on_scroll(move |event: &ScrollEvent| {
            nav::remember(&id, |memory| {
                memory.scroll.insert(pane.to_owned(), event.offset);
            })
        })
}

fn content(page: Page) -> impl IntoElement {
    // Module renders update the slot store. Only changes to the name
    // can affect this label, and none should remount the module.
    let title = computed(move || page.screen.with(Screen::display));
    // Two visits to the same destination can carry different history.
    let visit = computed(move || (page.screen.get(), nav::revision(), nav::linked()));
    view()
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .child(work::heading(page))
        .child(dynamic(move || {
            let (screen, revision, linked) = visit.get();
            let mut area = view()
                .key(revision.to_string())
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .role(AccessibilityRole::TabPanel)
                .label(move || title.get());
            if linked || !matches!(screen, Screen::Main(_)) {
                area = area.child(back_button());
            }
            if screen == Screen::Main(Main::Story) {
                area = area.child(story::view_for_run(page));
            }
            if screen == Screen::Main(Main::Route) {
                area = area.child(route::panel(page));
            }
            if screen == Screen::Main(Main::Timeline) {
                area = area.child(timeline::panel(page));
            }
            if matches!(screen, Screen::Activity(_)) {
                area = area.child(activity::panel(page));
            }
            if let Screen::Changes(gate) = &screen {
                area = area.child(change::panel(page, gate.clone()));
            }
            if let Screen::Module(reference) = screen {
                area = area.child(work::module(page, reference));
            }
            area
        }))
        .child(work::questions())
        .child(work::steering(page))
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
