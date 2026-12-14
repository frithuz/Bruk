//! Check the resolved colors in both appearances, including hovered and selected surfaces.

use factory_ui_kit::palette::*;
use nsh_core::prelude::AdaptiveColor;

fn check(foreground: AdaptiveColor, background: AdaptiveColor, minimum: f32) {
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
fn small_text_and_keyboard_focus_remain_visible() {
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
            check(ink, surface, 4.5);
        }
        check(text_subdued(), surface, 6.3);
        check(focus_ring(), surface, 3.0);
    }
    for surface in [card_bg(), card_inset_bg(), control_bg(), canvas_bg()] {
        check(field_border(), surface, 3.0);
        check(switch_off_bg(), surface, 3.0);
    }
}

#[test]
fn selections_and_status_messages_have_readable_labels() {
    for color in [nav_active_bg(), badge_orange_bg()] {
        check(nav_active_fg(), color, 4.5);
    }
    check(inbox_selected_muted_fg(), nav_active_bg(), 4.5);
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
        check(ink, fill, 4.5);
        check(ink, card_bg(), 4.5);
    }
}
