//! Where modules' views show in Bruk's window besides a status bar item's popover (BRUK-84):
//! sections of the sidebar under *Projects* (`sidebar.section`), the content of a run view tab
//! (`run.tab`, drawn by the run view with [`shown_module_view_card`]) and panels of the step
//! inspector (`inspector.panel`). Each draws its view with [`crate::module_view`], under the
//! module's badge, its errors kept inside it, and tells the store while it shows, so the view is
//! drawn when it appears and again while it shows when what it is for changes.
//!
//! Test ids: a sidebar section is `module-sidebar-<module>-<view>`, the row of its title and badge
//! `-header`, its fold button `-toggle`, its title `-title` and its badge `-badge`; its view's
//! controls and error are the view's own
//! (`module-view-<module>-<view>-…`). A run tab's content and an inspector panel are the view's
//! card, `module-view-<module>-<view>`.

use crate::controls::focus_ring;
use factory_store::{self as store, ModuleViewPlace};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_core::prelude::*;

use crate::{
    module_chrome::chrome_test_id,
    module_view::{module_badge, module_view_body, module_view_card},
};

/// Counts the module `module`'s view `view` as shown while the element being built is on screen:
/// shown once it is mounted ([`store::show_module_view`], which has it drawn) and not once it goes
/// ([`store::hide_module_view`]).
pub fn keep_module_view_shown(module: impl Into<String>, view: impl Into<String>) {
    let (module, view) = (module.into(), view.into());
    // A user effect runs after the element is built, and its cleanup when the element goes, so
    // the view is counted exactly while it is on screen.
    effect(move || {
        let (module, view) = (module.clone(), view.clone());
        untracked(|| store::show_module_view(&module, &view));
        cleanup(move || store::hide_module_view(&module, &view));
    });
}

/// The module `module`'s view `view` in its card, drawn while the card is on screen.
pub fn shown_module_view_card(module: impl Into<String>, view: impl Into<String>) -> AnyElement {
    let (module, view) = (module.into(), view.into());
    keep_module_view_shown(module.clone(), view.clone());
    module_view_card(module, view).into_element()
}

/// The modules' sidebar sections (`sidebar.section`), for the bottom of the sidebar's project
/// list: while a project is selected, each section whose `when` holds, with its view's title, its
/// module's badge and a button that folds it away.
pub fn module_sidebar_sections() -> impl IntoElement {
    let sections = computed(store::module_sidebar_sections);
    each(
        move || sections.get(),
        ModuleViewPlace::reference,
        |place, _| sidebar_section(place.get_untracked()),
    )
}

fn sidebar_section(place: ModuleViewPlace) -> impl IntoElement {
    let id = chrome_test_id("module-sidebar", &place.module_id, &place.view_id);
    let (module, view_id) = (place.module_id.clone(), place.view_id.clone());
    let folded = computed(move || store::module_sidebar_section_folded(&module, &view_id));
    let (toggle_module, toggle_view) = (place.module_id.clone(), place.view_id.clone());
    let toggle = nsh_base::accordion_trigger()
        .focus_visible(focus_ring)
        .test_id(&format!("{id}-toggle"))
        .accessibility_label(format!("{} ({})", place.title, place.module_name))
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .rounded(px(5.0))
        .hover(|s| s.opacity(0.85))
        .active(|s| s.opacity(0.75))
        .child(dynamic(move || {
            if folded.get() {
                icons::chevron_right(palette::text_muted()).into_element()
            } else {
                icons::chevron_down(palette::text_muted()).into_element()
            }
        }))
        .child(
            text(place.title.clone())
                .test_id(&format!("{id}-title"))
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        );
    let (module, view_id) = (place.module_id.clone(), place.view_id.clone());
    nsh_base::accordion()
        .value(move || {
            if folded.get() {
                vec![]
            } else {
                vec!["section".into()]
            }
        })
        .on_change(move |_: &Vec<SharedString>| {
            store::toggle_module_sidebar_section(&toggle_module, &toggle_view)
        })
        .child(
            nsh_base::accordion_item()
                .value("section")
                .test_id(&id)
                .mt(px(12.0))
                .pt(px(10.0))
                .px(px(6.0))
                .gap(px(8.0))
                .border_t_1()
                .border_color(palette::divider_color())
                // The title takes the room the module's badge leaves it and is cut with an ellipsis
                // there; the badge keeps its width up to its share of the row (`module_badge`).
                .child(
                    nsh_base::accordion_header()
                        .test_id(&format!("{id}-header"))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(toggle)
                        .child(module_badge(&place.module_name, &format!("{id}-badge"))),
                )
                .child(
                    nsh_base::accordion_panel()
                        .accessibility_label(place.title)
                        .child(dynamic(move || {
                            keep_module_view_shown(module.clone(), view_id.clone());
                            view()
                                .px(px(2.0))
                                .child(module_view_body(module.clone(), view_id.clone()))
                        })),
                ),
        )
}

/// The modules' panels (`inspector.panel`) for the step selected on the page the window shows,
/// for a step inspector: one card each, for its kind of step, while its `when` holds.
pub fn module_inspector_panels() -> impl IntoElement {
    let panels = computed(store::module_inspector_panels);
    each(
        move || panels.get(),
        ModuleViewPlace::reference,
        |place, _| {
            let place = place.get_untracked();
            shown_module_view_card(place.module_id, place.view_id)
        },
    )
}
