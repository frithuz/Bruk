//! First-launch setup: choose where the Bruk folder lives.

use std::path::Path;

use factory_ui_common::controls::{button, input};
use nsh_core::{file_dialog::OpenDialog, prelude::*};

use factory_store as store;
use factory_ui_kit::{icons, palette};

/// Full-window first-launch screen shown until a Bruk folder is chosen.
pub fn home_setup_view() -> impl IntoElement {
    static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let _boot_span =
        factory_logging::boot_log::once_span("boot.ui.home_setup_first_build", &FIRST_BUILD);
    view()
        .flex_1()
        .bg(palette::canvas_bg())
        .child(view().h(px(54.0)).flex_shrink_0().window_drag(true))
        .child(
            scroll().flex_1().child(
                view()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .px(px(24.0))
                    .py(px(32.0))
                    .child(setup_card()),
            ),
        )
}

/// Full-window screen shown while Bruk is being reset, between the Bruk folder that was open and
/// first-launch setup.
pub fn resetting_view() -> impl IntoElement {
    view()
        .test_id("resetting")
        .flex_1()
        .bg(palette::canvas_bg())
        .child(view().h(px(54.0)).flex_shrink_0().window_drag(true))
        .child(
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .px(px(24.0))
                .child(
                    text("Resetting Bruk…")
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Stopping what's still going, then deleting what Bruk keeps. This can take a moment.")
                        .text_size(px(13.0))
                        .text_color(palette::text_secondary()),
                ),
        )
}

/// The same welcome and Bruk mark carry through to the first empty dashboard.
pub(crate) fn welcome_header(description: &'static str) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(18.0))
        .pb(px(12.0))
        .child(icons::bruk_mark())
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(5.0))
                .child(
                    text("Welcome to Bruk")
                        .role(AccessibilityRole::Header)
                        .text_size(px(26.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(description)
                        .text_size(px(14.0))
                        .text_color(palette::text_secondary()),
                ),
        )
}

fn setup_card() -> impl IntoElement {
    view()
        .w_full()
        .max_w(px(580.0))
        .p(px(28.0))
        .rounded(px(16.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(18.0))
        .child(welcome_header(
            "Choose where Bruk will keep your preferences, database and cloned projects.",
        ))
        .child(
            view()
                .gap(px(6.0))
                .child(
                    text("Bruk folder")
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            input("Bruk folder")
                                .value(store::home_setup_root_input)
                                .on_change(store::set_home_setup_root_input)
                                .on_submit(|_: &str| store::complete_home_setup())
                                .placeholder("~/Bruk")
                                .test_id("home-setup-root")
                                .min_w(px(0.0))
                                .text_size(px(14.0))
                                .flex_1()
                                .px(px(11.0))
                                .py(px(8.0))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::card_inset_bg())
                                .rounded(px(8.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            button()
                                .accessibility_label("Choose Bruk folder")
                                .on_press(choose_folder)
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(
                                    text("Choose…")
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                )
                .child(
                    text(move || {
                        if store::home_setup_target_has_database() {
                            "This folder already has a Bruk database. Bruk will use it as it is."
                                .to_owned()
                        } else {
                            "Bruk creates bruk.db, projects/, runs/ and cache/ here. You can link existing repositories later without moving them."
                                .to_owned()
                        }
                    })
                    .text_size(px(13.0))
                    .text_color(palette::text_muted()),
                ),
        )
        .child(when(
            || store::home_setup_error().is_some(),
            || {
                text(move || store::home_setup_error().unwrap_or_default())
                    .role(AccessibilityRole::Alert)
                    .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                    .text_size(px(13.0))
                    .text_color(palette::destructive_text())
            },
        ))
        .child(
            view().flex_row().justify_end().child(
                button()
                    .test_id("home-setup-continue")
                    .disabled(|| store::home_setup_root_input().trim().is_empty())
                    .on_press(store::complete_home_setup)
                    .px(px(16.0))
                    .py(px(8.5))
                    .rounded(px(8.0))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .disabled_style(|s| s.opacity(0.4))
                    .child(
                        text(move || {
                            if store::home_setup_target_has_database() {
                                "Use This Folder".to_owned()
                            } else {
                                "Create Bruk Folder".to_owned()
                            }
                        })
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                    ),
            ),
        )
}

fn choose_folder() {
    let answer = pick_paths(
        OpenDialog::folders()
            .title("Choose Bruk Folder")
            .button_label("Use Folder"),
    );
    spawn(async move {
        if let Ok(Some(paths)) = answer.await
            && let Some(chosen) = paths.into_iter().next()
        {
            store::set_home_setup_root_input(&factory_config::display_with_tilde(
                &bruk_folder_for(&chosen),
            ));
        }
    });
}

/// Picking a non-empty folder that isn't already a Bruk folder (say `~/Code`) proposes a
/// `Bruk` subfolder inside it, so Bruk's files don't mix with what's already there.
fn bruk_folder_for(chosen: &Path) -> std::path::PathBuf {
    let is_bruk_folder = factory_config::BrukHome::at(chosen).is_initialized();
    let is_empty = std::fs::read_dir(chosen).is_ok_and(|mut entries| entries.next().is_none());
    if is_bruk_folder || is_empty {
        chosen.to_path_buf()
    } else {
        chosen.join(factory_config::DEFAULT_HOME_DIR_NAME)
    }
}
