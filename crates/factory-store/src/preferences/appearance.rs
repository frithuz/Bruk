//! Settings › Appearance: light or dark, and the fonts.

use factory_config::FontPreference;
use factory_types::{AppearanceMode, AppearanceSettings};
use nsh_core::platform::Appearance;
use nsh_core::prelude::*;

use crate::preferences::{preferences_window, set_preference, toggle_preference};
use crate::secrets::secrets;
use crate::state::core;

pub(crate) fn apply_appearance_settings(appearance: &AppearanceSettings) {
    let color_scheme = match appearance.mode {
        AppearanceMode::System => Appearance::System,
        AppearanceMode::Light => Appearance::Light,
        AppearanceMode::Dark => Appearance::Dark,
    };
    nsh_core::element::set_color_scheme(color_scheme);
    factory_fonts::apply_font_tokens(appearance);
}

pub fn set_appearance_mode(mode: AppearanceMode) {
    let mut updated = None;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference(
                        "appearance_mode",
                        &mut core.preferences.appearance.mode,
                        mode,
                    );
                    updated = Some(core.preferences.appearance.clone());
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    if let Some(appearance) = updated {
        apply_appearance_settings(&appearance);
    }
}

pub fn set_ui_font(font: FontPreference) {
    let mut updated = None;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference("ui_font", &mut core.preferences.appearance.ui_font, font);
                    updated = Some(core.preferences.appearance.clone());
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    if let Some(appearance) = updated {
        apply_appearance_settings(&appearance);
    }
}

pub fn set_mono_font(font: FontPreference) {
    let mut updated = None;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference(
                        "mono_font",
                        &mut core.preferences.appearance.mono_font,
                        font,
                    );
                    updated = Some(core.preferences.appearance.clone());
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    if let Some(appearance) = updated {
        apply_appearance_settings(&appearance);
    }
}

#[derive(Clone, Default)]
struct FontPickerBridge {
    channel: factory_fonts::FontPickChannel,
    listening: bool,
}

fn ensure_font_picker_channel() -> factory_fonts::FontPickChannel {
    let bridge = global::<FontPickerBridge>();
    let (channel, start_listener) = bridge.with_untracked(|b| (b.channel.clone(), !b.listening));
    if start_listener {
        bridge.update(|b| b.listening = true);
        let listener_channel = channel.clone();
        spawn(async move {
            loop {
                let (target, family) = listener_channel.next().await;
                let pref = factory_fonts::normalize_picked_font(target, &family);
                match target {
                    factory_fonts::FontPickerTarget::Ui => set_ui_font(pref),
                    factory_fonts::FontPickerTarget::Mono => set_mono_font(pref),
                }
            }
        });
    }
    channel
}

pub fn open_ui_font_picker() {
    let current = core().with_untracked(|s| {
        s.preferences
            .appearance
            .ui_font
            .resolve_ui()
            .map(str::to_owned)
    });
    let channel = ensure_font_picker_channel();
    factory_fonts::open_font_panel(factory_fonts::FontPickerTarget::Ui, current, channel);
}

pub fn open_mono_font_picker() {
    let current = core().with_untracked(|s| {
        s.preferences
            .appearance
            .mono_font
            .resolve_mono()
            .map(str::to_owned)
    });
    let channel = ensure_font_picker_channel();
    factory_fonts::open_font_panel(factory_fonts::FontPickerTarget::Mono, current, channel);
}

pub fn close_font_picker() {
    factory_fonts::close_font_panel();
}

pub fn toggle_compact_sidebar() {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    toggle_preference(
                        "compact_sidebar",
                        &mut core.preferences.appearance.compact_sidebar,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn set_monospace_font_size(size: u8) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference(
                        "monospace_font_size",
                        &mut core.preferences.appearance.monospace_font_size,
                        size.clamp(11, 16),
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}
