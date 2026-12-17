//! Themes are manifest data. Bruk derives control states and readable labels from these colors.

use serde::{Deserialize, Serialize};

use crate::ThemeId;

/// A named pair of palettes offered in Settings › Appearance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ThemeContribution {
    pub id: ThemeId,
    pub title: String,
    pub light: ThemeColors,
    pub dark: ThemeColors,
}

impl ThemeContribution {
    pub fn new(
        id: ThemeId,
        title: impl Into<String>,
        light: ThemeColors,
        dark: ThemeColors,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            light,
            dark,
        }
    }
}

/// Opaque sRGB colors for one appearance. Omit the accent to follow System Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ThemeColors {
    pub background: Rgb,
    pub surface: Rgb,
    pub sidebar: Rgb,
    pub foreground: Rgb,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgb>,
}

impl ThemeColors {
    pub fn new(background: Rgb, surface: Rgb, sidebar: Rgb, foreground: Rgb) -> Self {
        Self {
            background,
            surface,
            sidebar,
            foreground,
            accent: None,
        }
    }
}

setters!(ThemeColors {
    with_accent(accent): some_exact Rgb;
});

/// An sRGB triplet, written as `#RRGGBB` in the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rgb(pub u8, pub u8, pub u8);

impl TryFrom<String> for Rgb {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if let Some(hex) = value.strip_prefix('#')
            && hex.len() == 6
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(value) = u32::from_str_radix(hex, 16)
        {
            let [_, r, g, b] = value.to_be_bytes();
            Ok(Self(r, g, b))
        } else {
            Err("expected a theme color in #RRGGBB format")
        }
    }
}

impl From<Rgb> for String {
    fn from(Rgb(r, g, b): Rgb) -> Self {
        format!("#{r:02X}{g:02X}{b:02X}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApiVersion, ModuleId, ModuleManifest};

    #[test]
    fn themes_are_versioned_and_ids_are_unique_within_a_module() {
        let palette = ThemeColors::new(
            Rgb(248, 248, 248),
            Rgb(255, 255, 255),
            Rgb(220, 220, 220),
            Rgb(20, 20, 20),
        );
        let theme = ThemeContribution::new(
            ThemeId::from_static("paper"),
            "Paper",
            palette.clone(),
            palette.with_accent(Rgb(11, 51, 255)),
        );
        let manifest = ModuleManifest::new(ModuleId::from_static("studio"), "Studio", "1")
            .with_theme(theme.clone());
        manifest.validate().unwrap();
        assert!(!manifest.contributions.is_empty());
        let mut json = serde_json::to_value(&manifest).unwrap();
        let entry = &mut json["contributions"]["themes"][0];
        assert!(entry["light"].get("accent").is_none());
        assert_eq!(entry["dark"]["accent"], "#0B33FF");
        for invalid in ["##00000", "#+12345", "fff", "#12345678", "#ZZFFAA"] {
            entry["light"]["accent"] = invalid.into();
            assert!(serde_json::from_value::<ThemeContribution>(entry.clone()).is_err());
        }
        assert!(
            manifest
                .clone()
                .with_api_version(ApiVersion::new(0, 9))
                .validate()
                .is_err()
        );
        assert!(manifest.clone().with_theme(theme).validate().is_err());
        let mut invalid = manifest;
        invalid.contributions.themes[0].title.clear();
        assert!(invalid.validate().is_err());
    }
}
