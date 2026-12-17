//! Settings › Appearance, including the color themes from enabled modules.

use factory_config::FontPreference;
use factory_module_api::themes::ThemeContribution;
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
}

/// The qualified reference stays stable across renames and module updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleTheme {
    pub reference: String,
    pub module_name: String,
    pub theme: ThemeContribution,
}

#[derive(Default)]
struct Themes(Vec<ModuleTheme>);

pub(crate) fn refresh_themes(modules: &[factory_modules::ModuleInfo]) {
    let mut themes = Vec::new();
    for module in modules.iter().filter(|m| m.enabled) {
        let manifest = &module.manifest;
        for theme in &manifest.contributions.themes {
            themes.push(ModuleTheme {
                reference: format!("{}/{}", manifest.id, theme.id),
                module_name: manifest.name.clone(),
                theme: theme.clone(),
            });
        }
    }
    themes.sort_by(|a, b| (&a.theme.title, &a.reference).cmp(&(&b.theme.title, &b.reference)));
    let current = global::<Themes>();
    if current.with_untracked(|s| s.0 != themes) {
        current.set(Themes(themes));
    }
}

pub fn module_themes() -> Vec<ModuleTheme> {
    global::<Themes>().with(|s| s.0.clone())
}

pub fn appearance_settings() -> AppearanceSettings {
    core().with(|s| s.preferences.appearance.clone())
}

fn change_appearance(change: impl FnOnce(&mut AppearanceSettings)) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    change(&mut core.preferences.appearance);
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn set_theme(theme: Option<String>) {
    if let Some(id) = &theme
        && !global::<Themes>().with_untracked(|s| s.0.iter().any(|t| &t.reference == id))
    {
        return;
    }
    change_appearance(|appearance| set_preference("theme", &mut appearance.theme, theme));
}

pub fn set_appearance_mode(mode: AppearanceMode) {
    change_appearance(|appearance| set_preference("appearance_mode", &mut appearance.mode, mode));
    apply_appearance_settings(&appearance_settings());
}

pub fn set_ui_font(font: FontPreference) {
    change_appearance(|appearance| set_preference("ui_font", &mut appearance.ui_font, font));
}

pub fn set_mono_font(font: FontPreference) {
    change_appearance(|appearance| set_preference("mono_font", &mut appearance.mono_font, font));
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
    change_appearance(|appearance| {
        toggle_preference("compact_sidebar", &mut appearance.compact_sidebar)
    });
}

pub fn set_monospace_font_size(size: u8) {
    change_appearance(|appearance| {
        set_preference(
            "monospace_font_size",
            &mut appearance.monospace_font_size,
            size.clamp(11, 16),
        )
    });
}
