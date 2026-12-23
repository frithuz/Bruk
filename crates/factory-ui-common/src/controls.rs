//! Defaults for Bruk's Native Shell controls. Outlines do not move the surrounding layout.

use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::{ButtonElement, SelectElement};
use nsh_core::{
    RevealOptions, ScrollAlignment,
    element::{IntoProp, StyleRefinement},
    prelude::*,
};

pub fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style
        .outline(px(2.0))
        .outline_offset(px(1.0))
        .outline_color(palette::focus_ring())
}

pub fn button() -> ButtonElement {
    nsh_base::button().focus_visible(focus_ring)
}

/// One keyboard stop for a list of peers that open adjacent detail panes.
/// Headings and separate actions can live between the tabs.
pub fn detail_tabs(label: impl Into<SharedString>) -> nsh_base::TabsElement {
    nsh_base::tabs()
        .orientation(nsh_core::geometry::Axis::Vertical)
        .accessibility_label(label.into())
}

/// Arrow keys activate tabs. Only attach detail selection to their press.
pub fn detail_tab<M>(label: impl IntoProp<Option<SharedString>, M>) -> nsh_base::TabElement {
    detail_tab_with_ref(label, &element_ref())
}

/// A row whose caller can also restore focus after a list change.
pub fn detail_tab_with_ref<M>(
    label: impl IntoProp<Option<SharedString>, M>,
    row: &ElementRef,
) -> nsh_base::TabElement {
    // Tab traversal scrolls to its target. NSH's arrows use programmatic
    // focus, which needs an explicit reveal when crossing a viewport edge.
    let target = *row;
    row.on_focus_in(move || {
        target.reveal(
            RevealOptions::default()
                .vertical(ScrollAlignment::Nearest)
                .animated(false),
        );
    });
    nsh_base::tab()
        .element_ref(row)
        .accessibility_label(label)
        .focus_visible(focus_ring)
}

/// Keep this sheet mounted alongside its trigger. NSH manages the modal
/// focus scope and restores focus as the slide-out transition finishes.
pub fn form_sheet(
    title: &'static str,
    open: impl Fn() -> bool + 'static,
    dismiss: impl Fn() + 'static,
) -> nsh_base::SheetElement {
    nsh_base::sheet()
        .side(Placement::Right)
        .accessibility_label(title)
        .open(move || Some(open()))
        .on_open_change(move |_: &nsh_base::SheetEvent| dismiss())
        .backdrop_style(|s| s.bg(rgba(0x00000055)))
        .popup_style(|s| {
            s.w(px(520.0))
                .max_w(relative(1.0))
                .bg(palette::card_bg())
                .border_l_1()
                .border_color(palette::border_color())
        })
}

/// Bruk's record lists use row selection. Commands within a cell remain
/// independent of moving the selection, including when using arrow keys.
pub fn data_table(label: impl Into<SharedString>) -> nsh_base::DataTableElement {
    use nsh_base::{DataTableStyles, text_view::PartStyle};
    let background = |color: palette::Color| PartStyle(StyleRefinement::default().bg(color).into());
    let mut styles = DataTableStyles::default();
    styles.header = Some(background(palette::table_header_bg()));
    styles.row_hover = Some(background(palette::subtle_surface_bg()));
    styles.row_selected = Some(background(palette::card_selected_bg()));
    nsh_base::data_table()
        .accessibility_label(label.into())
        .focus_within(focus_ring)
        .column_selectable(false)
        .movable_columns(false)
        .resizable_columns(false)
        .loop_selection(false)
        .font_size(px(12.0))
        .styles(styles)
}

/// A missing total is an indeterminate report, including while an activity starts.
pub fn activity_progress(
    label: String,
    fraction: Option<f64>,
    track: palette::Color,
    fill: palette::Color,
) -> nsh_base::ProgressElement {
    nsh_base::progress()
        .accessibility_label(label)
        .value((fraction.unwrap_or_default() * 100.0) as f32)
        .indeterminate(fraction.is_none())
        .track_style(move |s| {
            s.h(px(6.0))
                .w_full()
                .rounded_full()
                .bg(track)
                .overflow_hidden()
        })
        .indicator_style(move |s| {
            let s = s.h_full().rounded_full().bg(fill);
            if fraction.is_some() {
                s
            } else {
                s.w(relative(0.35)).opacity(0.55)
            }
        })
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

/// A labelled popup with one line for the selected name. Keep the displayed
/// choice tied to the app's value while the user browses the options.
pub fn choice_select(
    label: impl Into<String>,
    placeholder: &'static str,
    choices: Vec<nsh_base::SelectItem>,
    selected: impl Fn() -> Option<SharedString> + 'static,
) -> SelectElement {
    let value = computed(selected);
    select()
        .accessibility_label(label.into())
        .items(choices.clone())
        .value(move || nsh_base::SelectValue::from(value.get()))
        .placeholder(placeholder)
        .disabled_style(|s| s.opacity(0.5))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .cover(false)
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .h(px(28.0))
                .px(px(9.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text(move || {
                        let current = value.get();
                        choices.iter().find(|entry| Some(&entry.value) == current.as_ref())
                            .map_or_else(|| SharedString::from(placeholder), |entry| entry.title.clone())
                    })
                        .shrink_and_truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(icons::chevron_down(palette::text_muted()))
        )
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
                .bg(if on {
                    palette::nav_active_fg()
                } else {
                    palette::switch_off_fg()
                })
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

/// NSH exposes one spin button with the field's name, bounds, value, and
/// increment and decrement actions. The visible buttons share its focus.
pub fn number_input(label: impl Into<String>) -> nsh_base::NumberInputElement {
    let button = "w-[26px] h-full items-center justify-center disabled:opacity-40 hover:bg-accent";
    nsh_base::number_input()
        .accessibility_label(label.into())
        .focus_within(focus_ring)
        .flex_row()
        .items_center()
        .w(px(120.0))
        .h(px(30.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::control_bg())
        .decrement_button_class(button)
        .increment_button_class(button)
        .decrement_button(
            text("−")
                .text_size(px(14.0))
                .text_color(palette::text_primary()),
        )
        .increment_button(
            text("+")
                .text_size(px(14.0))
                .text_color(palette::text_primary()),
        )
        .input_class("flex-1 min-w-0 h-full text-center text-xs text-foreground")
}

/// A setting that saves whole numbers immediately. NSH keeps partial edits
/// in the field, clamps on commit and restores a rejected edit on blur.
pub fn integer_setting(
    label: &'static str,
    value: fn() -> u32,
    bounds: std::ops::RangeInclusive<u32>,
    step: u32,
    adjust: fn(i32),
) -> nsh_base::NumberInputElement {
    let (min, max) = bounds.into_inner();
    let value = computed(value);
    number_input(label)
        .min(f64::from(min))
        .max(f64::from(max))
        .step(f64::from(step))
        .value(move || Some(f64::from(value.get())))
        .on_change(move |next: &Option<f64>| {
            let Some(next) =
                next.filter(|n| n.fract() == 0.0 && (f64::from(min)..=f64::from(max)).contains(n))
            else {
                return;
            };
            let delta = next as i32 - value.get_untracked() as i32;
            if delta != 0 {
                adjust(delta);
            }
        })
}

/// The editable combobox keeps the keyboard focus on the input as the
/// selection moves. Use the same focus ring, popup and list in each form.
pub fn combobox(label: impl Into<String>) -> nsh_base::ComboboxElement {
    nsh_base::combobox()
        .accessibility_label(label.into())
        .focus_within(focus_ring)
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(9.0))
        .py(px(5.0))
        .min_w(px(0.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::control_bg())
        .disabled_style(|s| s.opacity(0.5))
        .input_class("flex-1 min-w-0 text-[12.5px] text-foreground")
        .trigger_button(factory_ui_kit::icons::caret_down(palette::text_muted()))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        // NSH widens the popup to its widest item, but never narrows it past the field. The rows
        // wrap or cut long text themselves, so keep them to the field's width.
        .popup_style(|s| s.w(px(0.0)))
        .list_class("max-h-[400px]")
        .item_class("rounded-md px-2 py-1.5 focus:bg-accent selected:bg-muted disabled:opacity-50")
        .group_class("pl-2 pt-1.5 pb-1 text-xs font-semibold text-muted-foreground")
        .offset(px(4.0))
}

/// Trim a pasted query before NSH applies its title filter. Preserve the
/// space at the end of a word while someone types the next one.
pub fn picker_query<'a>(previous: &str, typed: &'a str) -> &'a str {
    if typed.strip_prefix(previous) == Some(" ") {
        typed.trim_start()
    } else {
        typed.trim()
    }
}
