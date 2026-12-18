//! Sizing for navigation rows. Bind the dimensions directly so changing the system
//! setting preserves the selection, keyboard focus and scroll position of each list.

use nsh_core::prelude::*;

use crate::{icons, palette};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarSize {
    Small,
    #[default]
    Medium,
    Large,
}

/// Keep Bruk's existing dimensions at Medium. Each step adds or removes `step` points.
pub fn metric(medium: f32, step: f32) -> impl Fn() -> Points {
    move || {
        px(match global::<SidebarSize>().get() {
            SidebarSize::Small => medium - step,
            SidebarSize::Medium => medium,
            SidebarSize::Large => medium + step,
        })
    }
}

/// Change the glyph by about a fifth of its usual size, in whole-point steps.
pub fn icon_size(medium: f32) -> impl Fn() -> Points {
    metric(medium, (medium * 0.2).round())
}

/// Vertical space on either side of a label in a content-sized row.
pub fn row_padding(medium: f32) -> impl Fn() -> Points {
    metric(medium, 1.5)
}

/// AppKit source-list labels go from 11 to 13 to 15 points. Keep smaller labels legible.
pub fn label(medium: f32) -> impl Fn() -> Points {
    let size = metric(medium, if medium < 12.5 { 1.0 } else { 2.0 });
    move || size().max(px(11.0))
}

pub fn disclosure(expanded: bool) -> Svg {
    if expanded {
        icons::chevron_down(palette::text_muted())
    } else {
        icons::chevron_right(palette::text_muted())
    }
    .in_sidebar()
}
