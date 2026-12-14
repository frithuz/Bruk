//! Adaptive colors for Bruk's light and dark appearances.

use factory_types::ProjectColor;
use nsh_core::prelude::{AdaptiveColor, rgb, rgba};

pub fn canvas_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF6F8F7), rgb(0x101615))
}

pub fn header_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFCFDFC), rgb(0x171F1D))
}

pub fn sidebar_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEAF0ED), rgb(0x141D1B))
}

pub fn sidebar_hover_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDCE7E2), rgb(0x25332F))
}

pub fn card_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFFFFFF), rgb(0x1A2321))
}

pub fn card_inset_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF8FAF9), rgb(0x1F2A27))
}

pub fn subtle_surface_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEEF3F1), rgb(0x23302C))
}

pub fn segmented_track_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE4EBE8), rgb(0x283430))
}

pub fn control_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFFFFFF), rgb(0x202B28))
}

/// Use for fields whose outline is needed to locate the control.
pub fn field_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x75867F), rgb(0x81958E))
}

/// Active icons and text on neutral surfaces, including selected settings tabs.
pub fn accent_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x105D47), rgb(0x85DEC0))
}

pub fn border_color() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xD3DEDA), rgb(0x354440))
}

pub fn divider_color() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE3EAE7), rgb(0x2E3B37))
}

pub fn gridline_color() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDFE7E4), rgb(0x34423E))
}

pub fn text_primary() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x14251F), rgb(0xF3F8F6))
}

pub fn text_secondary() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x30473F), rgb(0xD4E1DC))
}

pub fn text_muted() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x50645C), rgb(0xADBFBA))
}

/// Secondary text that must stay readable at small sizes: at least 6.3:1 on every surface
/// the chat context panel uses (panel, card, table header, badge, hover), in both modes.
pub fn text_subdued() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x364E45), rgb(0xC0D0CB))
}

pub fn nav_active_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x125E4B), rgb(0x116C57))
}

pub fn nav_active_fg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFFFFFF), rgb(0xFFFFFF))
}

pub fn badge_orange_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xB74718), rgb(0xBD4618))
}

pub fn warning_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x9D421A), rgb(0xFFAE7D))
}

pub fn warning_icon() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xB87314), rgb(0xE5A03B))
}

pub fn success_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x086745), rgb(0x67DEA9))
}

pub fn provider_bar_fill() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x6A7F77), rgb(0x839A91))
}

pub fn rank_badge_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEAF0ED), rgb(0x2B3834))
}

pub fn prefs_tab_active_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDDEAE4), rgb(0x253C34))
}

pub fn provider_badge_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xECEEF2), rgb(0x282D37))
}

pub fn provider_badge_selected_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgba(0xFFFFFF2E), rgba(0xFFFFFF2E))
}

pub fn destructive_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xB52322), rgb(0xFF918B))
}

pub fn switch_off_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x727E79), rgb(0x76837E))
}

pub fn intake_banner_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xECF3FC), rgb(0x162235))
}

pub fn intake_banner_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDCE8F8), rgb(0x233856))
}

pub fn lane_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEAF0ED), rgb(0x141D1B))
}

pub fn card_selected_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE4F3ED), rgb(0x16372E))
}

pub fn card_selected_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x1D725B), rgb(0x64C6AC))
}

pub fn link_blue() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x0D54AD), rgb(0x83BEFF))
}

pub fn tag_pill_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF4F5F7), rgb(0x252A34))
}

pub fn review_amber() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x805500), rgb(0xF0BF5A))
}

pub fn queue_badge_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE5E7EB), rgb(0x2A2F3A))
}

pub fn status_running_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE7F1FD), rgb(0x182A45))
}

pub fn status_success_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE6F6EF), rgb(0x132E24))
}

pub fn status_warning_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF3E2), rgb(0x312412))
}

pub fn status_error_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFDECEC), rgb(0x35191A))
}

pub fn attempt_banner_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFDF3E7), rgb(0x2E2215))
}

pub fn attempt_banner_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF4DEC0), rgb(0x4A351E))
}

pub fn attempt_banner_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x9A5B13), rgb(0xF0B05C))
}

pub fn callout_amber_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF7EB), rgb(0x2B2316))
}

pub fn callout_amber_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF3E0BE), rgb(0x46381F))
}

pub fn diff_add_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xECFDF3), rgb(0x122A1F))
}

pub fn diff_add_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x117A4B), rgb(0x4ADE80))
}

pub fn diff_del_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF2F2), rgb(0x331819))
}

pub fn diff_del_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xC82829), rgb(0xF87171))
}

pub fn provider_dot_green() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x16A34A), rgb(0x34D399))
}

pub fn run_dot_success_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x189A57), rgb(0x22B56B))
}

pub fn run_dot_running_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x1266D6), rgb(0x2574E8))
}

pub fn run_dot_failed_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xC83A32), rgb(0xF87171))
}

pub fn run_dot_empty_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xD4D7DD), rgb(0x3A404D))
}

pub fn workflow_now_amber() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xA94B09), rgb(0xF7A157))
}

pub fn editor_unsaved_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF3E2), rgb(0x302313))
}

pub fn editor_unsaved_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xE8C088), rgb(0x7A5321))
}

pub fn editor_unsaved_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x924809), rgb(0xFFB966))
}

pub fn editor_loop_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEEF5FE), rgb(0x132238))
}

pub fn editor_loop_divider() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xD3E3FA), rgb(0x213A5E))
}

pub fn editor_loop_pill_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDCEBFC), rgb(0x193458))
}

pub fn editor_fallback_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF7EB), rgb(0x231D15))
}

pub fn editor_fallback_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDFB775), rgb(0x8C6429))
}

pub fn editor_connector_color() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xCBD2DC), rgb(0x3B4250))
}

pub fn editor_palette_badge_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xECEDF1), rgb(0x272C35))
}

pub fn machine_badge_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEFF1F5), rgb(0x272C35))
}

pub fn machine_badge_selected_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF6FAFF), rgb(0x213452))
}

pub fn banner_info_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x7AB2EE), rgb(0x2E5C93))
}

pub fn pill_warning_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFEF8EE), rgb(0x312412))
}

pub fn pill_warning_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xB88948), rgb(0x8C6429))
}

pub fn pill_warning_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x8F5B12), rgb(0xF0B05C))
}

pub fn pill_error_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFDF2F2), rgb(0x35191A))
}

pub fn pill_error_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xC95B55), rgb(0x9E3D39))
}

pub fn pill_error_text() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xB82E26), rgb(0xF87171))
}

pub fn table_header_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xF4F7F6), rgb(0x1F2A27))
}

pub fn popover_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFFFFFF), rgb(0x1F2A27))
}

pub fn popover_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xCCD9D3), rgb(0x42554E))
}

pub fn menubar_overdue_dot() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xA6520B), rgb(0xE8843C))
}

pub fn menubar_fresh_dot() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x1668D6), rgb(0x4C9AFF))
}

pub fn inbox_selected_muted_fg() -> AdaptiveColor {
    AdaptiveColor::new(rgba(0xFFFFFFD9), rgba(0xFFFFFFD9))
}

pub fn inbox_selected_pill_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgba(0xFFFFFF1A), rgba(0xFFFFFF1A))
}

pub fn inbox_selected_pill_border() -> AdaptiveColor {
    AdaptiveColor::new(rgba(0xFFFFFF5C), rgba(0xFFFFFF5C))
}

pub fn inbox_rule_box_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xFAFAFC), rgb(0x171A21))
}

pub fn inbox_rule_box_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xD4D8DF), rgb(0x343A47))
}

pub fn inbox_keycap_bg() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xEFEFF2), rgb(0x262B35))
}

pub fn inbox_keycap_border() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0xDCDFE5), rgb(0x383E4C))
}

pub fn project_color(color: ProjectColor) -> AdaptiveColor {
    match color {
        ProjectColor::Blue => AdaptiveColor::new(rgb(0x2071E8), rgb(0x3B82F6)),
        ProjectColor::Orange => AdaptiveColor::new(rgb(0xE35B2B), rgb(0xF07040)),
        ProjectColor::Green => AdaptiveColor::new(rgb(0x12A373), rgb(0x22B986)),
        ProjectColor::Purple => AdaptiveColor::new(rgb(0x7C5CFC), rgb(0x9378FF)),
        ProjectColor::Teal => AdaptiveColor::new(rgb(0x0D9488), rgb(0x2DD4BF)),
        ProjectColor::Rose => AdaptiveColor::new(rgb(0xE11D48), rgb(0xFB7185)),
    }
}

/// The color of a context-window slice's icon (see [`crate::icons::ContextSlice`]).
pub fn context_slice_color(slice: crate::icons::ContextSlice) -> AdaptiveColor {
    use crate::icons::ContextSlice;
    match slice {
        ContextSlice::Prompt => project_color(ProjectColor::Purple),
        ContextSlice::Tools => project_color(ProjectColor::Teal),
        ContextSlice::McpTools => project_color(ProjectColor::Orange),
        ContextSlice::Agents => project_color(ProjectColor::Rose),
        ContextSlice::Memory => project_color(ProjectColor::Green),
        ContextSlice::Skills => AdaptiveColor::new(rgb(0xB7791F), rgb(0xF2B84B)),
        ContextSlice::Messages => project_color(ProjectColor::Blue),
        ContextSlice::Reply => AdaptiveColor::new(rgb(0x0891B2), rgb(0x22D3EE)),
        ContextSlice::Other => AdaptiveColor::new(rgb(0x64748B), rgb(0x94A3B8)),
        ContextSlice::Reserve | ContextSlice::Free => text_subdued(),
        ContextSlice::Input => project_color(ProjectColor::Blue),
        ContextSlice::Output => project_color(ProjectColor::Green),
        ContextSlice::CacheRead => project_color(ProjectColor::Purple),
        ContextSlice::CacheWrite => project_color(ProjectColor::Orange),
    }
}

/// A distinct accent for focus, separate from the current selection.
pub fn focus_ring() -> AdaptiveColor {
    AdaptiveColor::new(rgb(0x1657BD), rgb(0x8CCBFF))
}
