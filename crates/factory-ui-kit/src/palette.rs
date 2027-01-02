//! Named color roles. A role binds to its surface's theme when a control uses it,
//! so existing controls follow theme changes without remounting the view.

mod system;

use factory_module_api::themes::{Rgb, ThemeColors, ThemeContribution};
use factory_types::ProjectColor;
use nsh_core::{element::Tokens, prelude::*};

use system::System;

/// A deferred color, including when passed through a helper or captured by a style.
#[derive(Clone, Copy)]
pub struct Color(fn(&Palette) -> Hsla);

impl From<Color> for AdaptiveColor {
    fn from(role: Color) -> Self {
        global::<Theme>().with(|theme| theme.color(role))
    }
}

impl IntoReactive<AdaptiveColor> for Color {
    fn into_reactive(self) -> Reactive<AdaptiveColor> {
        (move || AdaptiveColor::from(self)).into_reactive()
    }
}

#[derive(Clone, PartialEq)]
pub struct Theme {
    light: Palette,
    dark: Palette,
}

impl Default for Theme {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl Theme {
    /// A module can override the system accent independently in each appearance.
    pub fn new(provider: Option<&ThemeContribution>, accent: Option<AdaptiveColor>) -> Self {
        Self::with_contrast(provider, accent, false)
    }

    /// Resolve both appearances using the current Increase Contrast setting.
    pub fn with_contrast(
        provider: Option<&ThemeContribution>,
        accent: Option<AdaptiveColor>,
        increased: bool,
    ) -> Self {
        Self {
            light: Palette::new(
                false,
                provider.map(|t| &t.light),
                accent.map(|c| c.light),
                increased,
            ),
            dark: Palette::new(
                true,
                provider.map(|t| &t.dark),
                accent.map(|c| c.dark),
                increased,
            ),
        }
    }

    pub fn color(&self, Color(resolve): Color) -> AdaptiveColor {
        AdaptiveColor::new(resolve(&self.light), resolve(&self.dark))
    }

    /// Keep NSH's class-based styles (menus, popovers and native controls) in sync
    /// with the colors used directly by Bruk's views, preserving the chosen fonts.
    pub fn apply(self, mut tokens: Tokens) {
        for (name, role) in [
            ("background", canvas_bg()),
            ("foreground", text_primary()),
            ("card", card_bg()),
            ("card-foreground", text_primary()),
            ("popover", popover_bg()),
            ("popover-foreground", text_primary()),
            ("primary", nav_active_bg()),
            ("primary-foreground", nav_active_fg()),
            ("secondary", subtle_surface_bg()),
            ("secondary-foreground", text_secondary()),
            ("muted", subtle_surface_bg()),
            ("muted-foreground", text_muted()),
            ("accent", card_selected_bg()),
            ("accent-foreground", accent_text()),
            ("destructive", destructive_text()),
            ("border", border_color()),
            ("input", field_border()),
            ("ring", focus_ring()),
            ("sidebar", sidebar_bg()),
            ("sidebar-foreground", text_primary()),
            ("sidebar-primary", nav_active_bg()),
            ("sidebar-primary-foreground", nav_active_fg()),
            ("sidebar-accent", card_selected_bg()),
            ("sidebar-accent-foreground", accent_text()),
            ("sidebar-border", border_color()),
            ("sidebar-ring", focus_ring()),
        ] {
            tokens.set_color(name, self.color(role));
        }
        let active = global::<Theme>();
        if active.with_untracked(|current| current != &self) {
            active.set(self);
        }
        nsh_core::element::set_tokens(tokens);
    }
}

#[derive(Clone, PartialEq)]
struct Palette {
    canvas: Hsla,
    surface: Hsla,
    sidebar: Hsla,
    inset: Hsla,
    subtle: Hsla,
    hover: Hsla,
    track: Hsla,
    border: Hsla,
    divider: Hsla,
    field: Hsla,
    primary: Hsla,
    secondary: Hsla,
    muted: Hsla,
    subdued: Hsla,
    accent: Hsla,
    accent_text: Hsla,
    accent_muted: Hsla,
    accent_badge: Hsla,
    focus: Hsla,
    selected: Hsla,
    link: Hsla,
    warning: Hsla,
    success: Hsla,
    error: Hsla,
    blue: Hsla,
    orange: Hsla,
    green: Hsla,
    red: Hsla,
    purple: Hsla,
    teal: Hsla,
    pink: Hsla,
    yellow: Hsla,
    cyan: Hsla,
}

fn color(Rgb(r, g, b): Rgb) -> Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

/// Keep the original hue as far as possible, moving toward the more legible
/// endpoint only when necessary. A bright accent can work as a fill but fail as text.
fn legible(ink: Hsla, background: Hsla, minimum: f32) -> Hsla {
    if ink.contrast_ratio(background) >= minimum {
        return ink;
    }
    let end = background.readable_text();
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..9 {
        let mid = (low + high) / 2.0;
        if ink.blend(end.opacity(mid)).contrast_ratio(background) >= minimum {
            high = mid;
        } else {
            low = mid;
        }
    }
    ink.blend(end.opacity(high))
}

impl Palette {
    fn new(
        dark: bool,
        provider: Option<&ThemeColors>,
        accent: Option<Hsla>,
        increased: bool,
    ) -> Self {
        let sys = System::read(dark, increased);
        let (canvas, surface, sidebar, label) = if let Some(p) = provider {
            (
                color(p.background),
                color(p.surface),
                color(p.sidebar),
                color(p.foreground),
            )
        } else {
            let surface = if dark {
                sys.control.blend(sys.fill.opacity(0.35))
            } else {
                sys.control
            };
            (sys.window, surface, sys.sidebar, sys.label)
        };
        let accent = provider
            .and_then(|p| p.accent)
            .map(color)
            .or(accent)
            .unwrap_or(sys.accent);
        let inset = surface.blend(sys.fill.opacity(0.35));
        let subtle = surface.blend(sys.fill.opacity(0.65));
        let hover = sidebar.blend(sys.fill);
        let track = surface.blend(sys.fill);
        let selected = surface.blend(accent.opacity(0.14));
        let on_accent = accent.readable_text();
        // Find the least contrasting background for small labels, including
        // hover, selection and status fills. Do this once per theme change.
        let ink = canvas.readable_text();
        let worst = [
            canvas,
            surface,
            sidebar,
            hover,
            track,
            selected,
            surface.blend(sys.orange.opacity(0.12)),
            surface.blend(sys.blue.opacity(0.12)),
            surface.blend(sys.red.opacity(0.12)),
            surface.blend(sys.green.opacity(0.12)),
        ]
        .into_iter()
        .min_by(|a, b| ink.contrast_ratio(*a).total_cmp(&ink.contrast_ratio(*b)))
        .unwrap();
        let text = |c| legible(c, worst, if increased { 7.0 } else { 4.55 });
        let stroke = |c| legible(c, worst, if increased { 4.55 } else { 3.05 });
        let separator = |c| {
            if increased {
                legible(c, worst, 3.05)
            } else {
                c
            }
        };
        let muted = if provider.is_some() {
            label.opacity(0.55)
        } else {
            sys.secondary
        };
        Self {
            canvas,
            surface,
            sidebar,
            inset,
            subtle,
            hover,
            track,
            border: separator(surface.blend(sys.separator)),
            divider: separator(surface.blend(sys.separator.opacity(0.7))),
            field: stroke(surface.blend(label.opacity(0.45))),
            primary: legible(surface.blend(label), worst, 7.0),
            secondary: legible(surface.blend(label.opacity(0.85)), worst, 6.4),
            muted: text(surface.blend(muted)),
            subdued: legible(surface.blend(label.opacity(0.72)), worst, 6.4),
            accent,
            selected,
            accent_text: text(accent),
            accent_muted: legible(accent.blend(on_accent.opacity(0.85)), accent, 4.55),
            accent_badge: legible(accent.blend(on_accent.opacity(0.12)), on_accent, 4.55),
            focus: stroke(accent),
            link: text(sys.blue),
            warning: text(sys.orange),
            success: text(sys.green),
            error: text(sys.red),
            blue: sys.blue,
            orange: sys.orange,
            green: sys.green,
            red: sys.red,
            purple: sys.purple,
            teal: sys.teal,
            pink: sys.pink,
            cyan: sys.cyan,
            yellow: sys.yellow,
        }
    }
}

// Keep the public roles semantic even where they share a color.
macro_rules! roles {
    ($p:ident; $($name:ident => $value:expr),* $(,)?) => {
        $(pub fn $name() -> Color { Color(|$p| $value) })*
    };
}

roles! { p;
    canvas_bg => p.canvas,
    header_bg => p.canvas,
    sidebar_bg => p.sidebar,
    sidebar_hover_bg => p.hover,
    card_bg => p.surface,
    card_inset_bg => p.inset,
    subtle_surface_bg => p.subtle,
    segmented_track_bg => p.track,
    control_bg => p.surface,
    field_border => p.field,
    accent_text => p.accent_text,
    border_color => p.border,
    divider_color => p.divider,
    gridline_color => p.border,
    text_primary => p.primary,
    text_secondary => p.secondary,
    text_muted => p.muted,
    text_subdued => p.subdued,
    nav_active_bg => p.accent,
    nav_active_fg => p.accent.readable_text(),
    nav_active_muted_fg => p.accent_muted,
    nav_active_badge_bg => p.accent_badge,
    badge_orange_bg => p.orange,
    badge_orange_fg => p.orange.readable_text(),
    warning_text => p.warning,
    warning_icon => p.warning,
    success_text => p.success,
    provider_bar_fill => p.field,
    rank_badge_bg => p.subtle,
    prefs_tab_active_bg => p.selected,
    provider_badge_bg => p.subtle,
    destructive_text => p.error,
    destructive_fg => p.error.readable_text(),
    switch_off_bg => p.field,
    switch_off_fg => p.field.readable_text(),
    intake_banner_bg => p.surface.blend(p.blue.opacity(0.09)),
    intake_banner_border => p.surface.blend(p.blue.opacity(0.28)),
    lane_bg => p.sidebar,
    card_selected_bg => p.selected,
    card_selected_border => p.focus,
    link_blue => p.link,
    tag_pill_bg => p.subtle,
    review_amber => p.warning,
    queue_badge_bg => p.track,
    status_running_bg => p.surface.blend(p.blue.opacity(0.12)),
    status_success_bg => p.surface.blend(p.green.opacity(0.12)),
    status_warning_bg => p.surface.blend(p.orange.opacity(0.12)),
    status_error_bg => p.surface.blend(p.red.opacity(0.12)),
    attempt_banner_bg => p.surface.blend(p.orange.opacity(0.10)),
    attempt_banner_border => p.surface.blend(p.orange.opacity(0.32)),
    attempt_banner_text => p.warning,
    callout_amber_bg => p.surface.blend(p.orange.opacity(0.08)),
    callout_amber_border => p.surface.blend(p.orange.opacity(0.32)),
    diff_add_bg => p.surface.blend(p.green.opacity(0.10)),
    diff_add_text => p.success,
    diff_del_bg => p.surface.blend(p.red.opacity(0.10)),
    diff_del_text => p.error,
    provider_dot_green => p.green,
    run_dot_success_bg => p.green,
    run_dot_success_fg => p.green.readable_text(),
    run_dot_running_bg => p.blue,
    run_dot_running_fg => p.blue.readable_text(),
    run_dot_failed_border => p.red,
    run_dot_empty_border => p.border,
    workflow_now_amber => p.warning,
    editor_unsaved_bg => p.surface.blend(p.orange.opacity(0.12)),
    editor_unsaved_border => p.surface.blend(p.orange.opacity(0.40)),
    editor_unsaved_text => p.warning,
    editor_loop_bg => p.surface.blend(p.blue.opacity(0.08)),
    editor_loop_divider => p.surface.blend(p.blue.opacity(0.22)),
    editor_loop_pill_bg => p.surface.blend(p.blue.opacity(0.12)),
    editor_fallback_bg => p.surface.blend(p.orange.opacity(0.08)),
    editor_fallback_border => p.surface.blend(p.orange.opacity(0.42)),
    editor_connector_color => p.border,
    editor_palette_badge_bg => p.subtle,
    machine_badge_bg => p.subtle,
    machine_badge_selected_bg => p.selected,
    banner_info_border => p.surface.blend(p.blue.opacity(0.45)),
    pill_warning_bg => p.surface.blend(p.orange.opacity(0.12)),
    pill_warning_border => p.surface.blend(p.orange.opacity(0.55)),
    pill_warning_text => p.warning,
    pill_error_bg => p.surface.blend(p.red.opacity(0.12)),
    pill_error_border => p.surface.blend(p.red.opacity(0.55)),
    pill_error_text => p.error,
    table_header_bg => p.inset,
    popover_bg => p.surface,
    popover_border => p.border,
    menubar_overdue_dot => p.orange,
    menubar_fresh_dot => p.blue,
    inbox_selected_pill_border => p.accent.readable_text().opacity(0.36),
    inbox_rule_box_bg => p.inset,
    inbox_rule_box_border => p.border,
    inbox_keycap_bg => p.subtle,
    inbox_keycap_border => p.border,
    focus_ring => p.focus,
}

pub fn transparent() -> Color {
    Color(|_| Hsla::transparent_black())
}

pub fn project_color(color: ProjectColor) -> Color {
    Color(match color {
        ProjectColor::Blue => |p| p.blue,
        ProjectColor::Orange => |p| p.orange,
        ProjectColor::Green => |p| p.green,
        ProjectColor::Purple => |p| p.purple,
        ProjectColor::Teal => |p| p.teal,
        ProjectColor::Rose => |p| p.pink,
    })
}

pub fn context_slice_color(slice: crate::icons::ContextSlice) -> Color {
    use crate::icons::ContextSlice;
    match slice {
        ContextSlice::Prompt | ContextSlice::CacheRead => project_color(ProjectColor::Purple),
        ContextSlice::Tools => project_color(ProjectColor::Teal),
        ContextSlice::McpTools | ContextSlice::CacheWrite => project_color(ProjectColor::Orange),
        ContextSlice::Agents => project_color(ProjectColor::Rose),
        ContextSlice::Memory | ContextSlice::Output => project_color(ProjectColor::Green),
        ContextSlice::Skills => Color(|p| p.yellow),
        ContextSlice::Messages | ContextSlice::Input => project_color(ProjectColor::Blue),
        ContextSlice::Reply => Color(|p| p.cyan),
        ContextSlice::Other => text_muted(),
        ContextSlice::Reserve | ContextSlice::Free => text_subdued(),
    }
}
