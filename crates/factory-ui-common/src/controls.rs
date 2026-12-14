//! Defaults for Bruk's Native Shell controls. Outlines do not move the surrounding layout.

use factory_ui_kit::{long_text::TextInRow, palette};
use nsh_base::{ButtonElement, SelectElement};
use nsh_core::{element::StyleRefinement, prelude::*};

pub fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style
        .outline(px(2.0))
        .outline_offset(px(1.0))
        .outline_color(palette::focus_ring())
}

pub fn button() -> ButtonElement {
    nsh_base::button().focus_visible(focus_ring)
}

pub fn checkbox(
    checked: impl Fn() -> bool + Copy + 'static,
    on_toggle: impl Fn() + 'static,
) -> nsh_base::CheckboxElement {
    nsh_base::checkbox()
        .focus_visible(focus_ring)
        .checked(checked)
        .on_change(move |_: &bool| on_toggle())
        .indicator_style(move |s| {
            s.size(px(18.0))
                .rounded(px(4.0))
                .flex_shrink_0()
                .border_1()
                .border_color(palette::field_border())
                .items_center()
                .justify_center()
                .bg(move || {
                    if checked() {
                        palette::nav_active_bg()
                    } else {
                        palette::control_bg()
                    }
                })
        })
        .indicator(when(checked, || {
            factory_ui_kit::icons::check(palette::nav_active_fg())
        }))
        .active(|s| s.opacity(0.85))
}

pub fn select() -> SelectElement {
    // The trigger inside the select receives keyboard focus.
    nsh_base::select().focus_within(focus_ring)
}

/// Keep the insertion target visible even when the user clicked into the field.
/// Require a name independent of the placeholder, which disappears while typing.
pub fn input(label: impl IntoReactive<SharedString>) -> Input {
    nsh_base::input()
        .label(label)
        .placeholder_color(|| nsh_core::element::color(palette::text_muted()))
        .focus(focus_ring)
}

/// One option in a toolbar's segmented control. A heavier label distinguishes
/// the selection even when the track and button look alike.
pub fn segment(
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
) -> nsh_base::ToggleElement {
    nsh_base::toggle()
        .focus_visible(focus_ring)
        .pressed(selected)
        .px(px(11.0))
        .h_full()
        .rounded(px(6.0))
        .items_center()
        .justify_center()
        .pressed_style(|s| s.bg(palette::control_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.5))
                .style_when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                .tabular_nums()
                .text_color(move || {
                    if selected() {
                        palette::accent_text()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}

/// The native switch owns keyboard activation and reports the checked state to VoiceOver.
/// The thumb position also communicates the state independently of the track color.
pub fn switch(label: String, on: bool, on_toggle: impl Fn() + 'static) -> nsh_base::SwitchElement {
    nsh_base::switch()
        .accessibility_label(label)
        .checked(on)
        .on_change(move |_: &bool| on_toggle())
        .focus_visible(focus_ring)
        .rounded_full()
        .w(px(40.0))
        .h(px(24.0))
        .p(px(2.0))
        .bg(if on {
            palette::nav_active_bg()
        } else {
            palette::switch_off_bg()
        })
        .thumb_style(move |s| {
            s.size(px(20.0))
                .rounded_full()
                .bg(palette::nav_active_fg())
                .ml(if on { px(16.0) } else { px(0.0) })
        })
        .active(|s| s.opacity(0.85))
        .disabled_style(|s| s.opacity(0.5))
}

/// Keep the radio group mounted while the checked choice changes. NSH moves
/// focus to the new choice before reporting the change.
pub fn radio_row(label: &'static str) -> nsh_base::RadioGroupElement {
    nsh_base::radio_group()
        .accessibility_label(label)
        .axis(nsh_core::geometry::Axis::Horizontal)
        .flex_row()
        .flex_wrap()
        .min_w(px(0.0))
        .max_w(relative(0.7))
        .items_center()
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0))
}

pub fn radio_option(
    label: impl Into<String>,
    active: impl Fn() -> bool + 'static,
    on_pick: impl Fn() + 'static,
) -> nsh_base::RadioElement {
    let label = label.into();
    let active = computed(active);
    nsh_base::radio()
        .accessibility_label(label.clone())
        .focus_visible(focus_ring)
        .checked(move || active.get())
        .min_w(px(0.0))
        .max_w(relative(1.0))
        .on_change(move |_: &bool| on_pick())
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .checked_style(|s| s.bg(palette::control_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .shrink_and_truncate_middle()
                .text_size(px(12.0))
                .style_when(
                    move || active.get(),
                    |s| s.font_weight(FontWeight::SEMIBOLD),
                )
                .text_color(move || {
                    if active.get() {
                        palette::accent_text()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
}
