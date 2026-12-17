use super::Level;
use factory_module_api::{
    ThemeId,
    themes::{Rgb, ThemeContribution},
};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Warning {
    pub theme: ThemeId,
    pub appearance: &'static str,
    pub foreground: &'static str,
    pub foreground_color: Rgb,
    pub background: &'static str,
    pub background_color: Rgb,
    pub ratio: f64,
    pub minimum: f64,
    pub criterion: &'static str,
}

// WCAG 2.2 relative luminance for opaque sRGB. Keep full precision for comparisons.
fn luminance(Rgb(r, g, b): Rgb) -> f64 {
    let linear = |channel: u8| {
        let x = f64::from(channel) / 255.0;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn ratio(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub(super) fn check(theme: &ThemeContribution, level: Level, warnings: &mut Vec<Warning>) {
    let text = match level {
        Level::Aa => (4.5, "1.4.3"),
        Level::Aaa => (7.0, "1.4.6"),
    };
    for (appearance, palette) in [("light", &theme.light), ("dark", &theme.dark)] {
        let mut compare = |(foreground, foreground_color),
                           (background, background_color),
                           (minimum, criterion)| {
            let ratio = ratio(foreground_color, background_color);
            if ratio < minimum {
                warnings.push(Warning {
                    theme: theme.id.clone(),
                    appearance,
                    foreground,
                    foreground_color,
                    background,
                    background_color,
                    ratio,
                    minimum,
                    criterion,
                });
            }
        };
        for fill in [
            ("background", palette.background),
            ("surface", palette.surface),
            ("sidebar", palette.sidebar),
        ] {
            compare(("foreground", palette.foreground), fill, text);
            if let Some(accent) = palette.accent {
                // The unadjusted accent marks selections and checkmarks.
                compare(("accent", accent), fill, (3.0, "1.4.11"));
            }
        }
        if let Some(accent) = palette.accent {
            // As in nav_active_fg, filled selections use whichever reads better.
            let black = Rgb(0, 0, 0);
            let white = Rgb(255, 255, 255);
            let label = if ratio(white, accent) >= ratio(black, accent) {
                white
            } else {
                black
            };
            compare(("selection_text", label), ("accent", accent), text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::themes::ThemeColors;

    const WHITE: Rgb = Rgb(255, 255, 255);
    const BLACK: Rgb = Rgb(0, 0, 0);

    #[test]
    fn contrast_uses_linear_srgb_and_is_symmetric() {
        assert_eq!(ratio(WHITE, WHITE), 1.0);
        assert_eq!(ratio(BLACK, WHITE), 21.0);
        let red = Rgb(255, 0, 0);
        assert_eq!(ratio(WHITE, red), ratio(red, WHITE));
        assert!((ratio(WHITE, red) - 3.99848).abs() < 0.00001);
    }

    #[test]
    fn compare_unrounded_ratios_and_keep_the_indicator_threshold_at_aaa() {
        let theme = ThemeContribution::new(
            ThemeId::from_static("edges"),
            "Edges",
            ThemeColors::new(WHITE, WHITE, WHITE, Rgb(0, 123, 200)).with_accent(Rgb(0, 162, 200)),
            ThemeColors::new(BLACK, BLACK, WHITE, Rgb(14, 80, 200)),
        );
        let mut warnings = Vec::new();
        check(&theme, Level::Aa, &mut warnings);
        let near = |w: &&Warning| w.ratio > w.minimum - 0.001 && w.ratio < w.minimum;
        assert_eq!(warnings.iter().filter(near).count(), 6);
        assert_eq!(
            warnings.iter().filter(|w| w.criterion == "1.4.3").count(),
            5
        );
        for level in [Level::Aa, Level::Aaa] {
            warnings.clear();
            check(&theme, level, &mut warnings);
            let indicators = warnings
                .iter()
                .filter(|w| w.criterion == "1.4.11")
                .collect::<Vec<_>>();
            assert_eq!(indicators.len(), 3);
            assert!(
                indicators
                    .iter()
                    .all(|w| w.minimum == 3.0 && w.appearance == "light")
            );
        }
        assert!(warnings.iter().filter(near).any(|w| w.appearance == "dark"
            && w.background == "sidebar"
            && w.criterion == "1.4.6"
            && w.minimum == 7.0));
    }
}
