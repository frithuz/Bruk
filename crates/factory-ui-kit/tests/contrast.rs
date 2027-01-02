//! Check the resolved colors in both appearances, including hovered and selected surfaces.

use factory_ui_kit::palette::*;
use nsh_core::prelude::AdaptiveColor;

fn check(theme: &Theme, ink: Color, fill: Color, minimum: f32) {
    let foreground = theme.color(ink);
    let background = theme.color(fill);
    for (mode, fg, bg) in [
        ("light", foreground.light, background.light),
        ("dark", foreground.dark, background.dark),
    ] {
        let ratio = bg.blend(fg).contrast_ratio(bg);
        assert!(
            ratio >= minimum,
            "{mode} {} on {} is {ratio:.2}:1, expected at least {minimum}:1",
            fg.to_hex(),
            bg.to_hex()
        );
    }
}

#[test]
fn system_and_module_themes_support_bright_dark_and_neutral_accents() {
    use factory_module_api::themes::{Rgb, ThemeColors, ThemeContribution};
    let paper = ThemeContribution::new(
        factory_module_api::ThemeId::from_static("paper"),
        "Paper",
        ThemeColors::new(
            Rgb(247, 243, 236),
            Rgb(255, 252, 246),
            Rgb(238, 232, 222),
            Rgb(48, 43, 36),
        ),
        ThemeColors::new(
            Rgb(33, 30, 26),
            Rgb(45, 41, 36),
            Rgb(38, 34, 30),
            Rgb(247, 243, 236),
        ),
    );
    for provider in [None, Some(&paper)] {
        for accent in [
            None,
            Some(AdaptiveColor::rgb(0x007aff, 0x0a84ff)),
            Some(AdaptiveColor::rgb(0xffcc00, 0xffd60a)),
            Some(AdaptiveColor::rgb(0x62ba46, 0x62ba46)),
            Some(AdaptiveColor::rgb(0x777777, 0x757575)),
            Some(AdaptiveColor::rgb(0xffffff, 0x000000)),
        ] {
            for increased in [false, true] {
                let theme = Theme::with_contrast(provider, accent, increased);
                if let Some(accent) = accent {
                    assert_eq!(theme.color(nav_active_bg()), accent);
                }
                small_text_and_keyboard_focus_remain_visible(&theme);
                selections_and_status_messages_have_readable_labels(&theme);
                run_page(&theme, increased);
            }
        }
    }
}

fn small_text_and_keyboard_focus_remain_visible(theme: &Theme) {
    for surface in [
        canvas_bg(),
        header_bg(),
        sidebar_bg(),
        sidebar_hover_bg(),
        card_bg(),
        card_inset_bg(),
        subtle_surface_bg(),
        control_bg(),
        segmented_track_bg(),
        card_selected_bg(),
        table_header_bg(),
        popover_bg(),
        prefs_tab_active_bg(),
    ] {
        for ink in [
            text_primary(),
            text_secondary(),
            text_muted(),
            accent_text(),
            link_blue(),
        ] {
            check(theme, ink, surface, 4.5);
        }
        check(theme, text_subdued(), surface, 6.3);
        check(theme, focus_ring(), surface, 3.0);
    }
    for surface in [card_bg(), card_inset_bg(), control_bg(), canvas_bg()] {
        check(theme, field_border(), surface, 3.0);
        check(theme, switch_off_bg(), surface, 3.0);
    }
}

fn selections_and_status_messages_have_readable_labels(theme: &Theme) {
    check(theme, nav_active_fg(), nav_active_bg(), 4.5);
    check(theme, nav_active_fg(), nav_active_badge_bg(), 4.5);
    check(theme, badge_orange_fg(), badge_orange_bg(), 4.5);
    check(theme, destructive_fg(), destructive_text(), 4.5);
    check(theme, run_dot_success_fg(), run_dot_success_bg(), 4.5);
    check(theme, run_dot_running_fg(), run_dot_running_bg(), 4.5);
    check(theme, nav_active_muted_fg(), nav_active_bg(), 4.5);
    for (ink, fill) in [
        (warning_text(), status_warning_bg()),
        (destructive_text(), status_error_bg()),
        (success_text(), status_success_bg()),
        (link_blue(), status_running_bg()),
        (editor_unsaved_text(), editor_unsaved_bg()),
        (pill_error_text(), pill_error_bg()),
        (pill_warning_text(), pill_warning_bg()),
        (diff_add_text(), diff_add_bg()),
        (diff_del_text(), diff_del_bg()),
    ] {
        check(theme, ink, fill, 4.5);
        check(theme, ink, card_bg(), 4.5);
    }
}
/// Every status can appear within a selected, hovered or highlighted
/// step. Check the resolved text and focus ring in each context.
fn run_page(theme: &Theme, increased: bool) {
    for fill in [
        canvas_bg(),
        card_bg(),
        control_bg(),
        card_inset_bg(),
        subtle_surface_bg(),
        sidebar_hover_bg(),
        card_selected_bg(),
        segmented_track_bg(),
        callout_amber_bg(),
        status_running_bg(),
        status_success_bg(),
        status_warning_bg(),
        status_error_bg(),
        diff_add_bg(),
        diff_del_bg(),
    ] {
        for ink in [
            text_primary(),
            text_secondary(),
            text_muted(),
            accent_text(),
            link_blue(),
            warning_text(),
            success_text(),
            destructive_text(),
            diff_add_text(),
            diff_del_text(),
        ] {
            check(theme, ink, fill, 4.5);
        }
        // Tracks use accent, primary and secondary. Measured spans,
        // borders, selected stops and keyboard outlines use these roles.
        for line in [field_border(), focus_ring(), card_selected_border()] {
            check(theme, line, fill, 3.);
        }
        if increased {
            check(theme, divider_color(), fill, 3.);
            check(theme, border_color(), fill, 3.);
        }
    }
}
