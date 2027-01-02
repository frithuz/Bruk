//! Resolve AppKit's dynamic colors with an explicit drawing appearance, even when
//! Bruk's appearance is locked to the opposite of the desktop's.

use nsh_core::prelude::{Hsla, rgb};

pub(super) struct System {
    pub window: Hsla,
    pub sidebar: Hsla,
    pub control: Hsla,
    pub label: Hsla,
    pub secondary: Hsla,
    pub separator: Hsla,
    pub fill: Hsla,
    pub accent: Hsla,
    pub blue: Hsla,
    pub green: Hsla,
    pub orange: Hsla,
    pub red: Hsla,
    pub purple: Hsla,
    pub teal: Hsla,
    pub pink: Hsla,
    pub yellow: Hsla,
    pub cyan: Hsla,
}

impl System {
    pub fn read(dark: bool, increased: bool) -> Self {
        #[cfg(target_os = "macos")]
        if let Some(colors) = Self::appkit(dark, increased) {
            return colors;
        }

        #[cfg(not(target_os = "macos"))]
        let _ = increased;

        // Headless builds without AppKit, or a color that can't be converted to sRGB.
        let pair = |light, night| Hsla::from(rgb(if dark { night } else { light }));
        let ink = pair(0x000000, 0xffffff);
        Self {
            window: pair(0xf6f6f6, 0x1e1e1e),
            sidebar: pair(0xededed, 0x282828),
            control: pair(0xffffff, 0x1e1e1e),
            label: ink.opacity(0.85),
            secondary: ink.opacity(0.55),
            separator: ink.opacity(0.12),
            fill: ink.opacity(0.10),
            accent: pair(0x007aff, 0x0a84ff),
            blue: pair(0x007aff, 0x0a84ff),
            green: pair(0x34c759, 0x30d158),
            orange: pair(0xff9500, 0xff9f0a),
            red: pair(0xff3b30, 0xff453a),
            purple: pair(0xaf52de, 0xbf5af2),
            teal: pair(0x00c7be, 0x40c8e0),
            pink: pair(0xff2d55, 0xff375f),
            yellow: pair(0xffcc00, 0xffd60a),
            cyan: pair(0x32ade6, 0x64d2ff),
        }
    }

    #[cfg(target_os = "macos")]
    fn appkit(dark: bool, increased: bool) -> Option<Self> {
        use block2::StackBlock;
        use nsh_core::prelude::Rgba;
        use objc2_app_kit::{
            NSAppearance, NSAppearanceNameAccessibilityHighContrastAqua,
            NSAppearanceNameAccessibilityHighContrastDarkAqua, NSAppearanceNameAqua,
            NSAppearanceNameDarkAqua, NSColor, NSColorSpace,
        };
        use std::cell::Cell;

        // SAFETY: The names are immutable AppKit constants.
        let name = unsafe {
            match (dark, increased) {
                (true, true) => NSAppearanceNameAccessibilityHighContrastDarkAqua,
                (false, true) => NSAppearanceNameAccessibilityHighContrastAqua,
                (true, false) => NSAppearanceNameDarkAqua,
                (false, false) => NSAppearanceNameAqua,
            }
        };
        let appearance = NSAppearance::appearanceNamed(name)?;
        let space = NSColorSpace::sRGBColorSpace();
        let read = |color: &NSColor| {
            let c = color.colorUsingColorSpace(&space)?;
            Some(Hsla::from(Rgba {
                r: c.redComponent() as f32,
                g: c.greenComponent() as f32,
                b: c.blueComponent() as f32,
                a: c.alphaComponent() as f32,
            }))
        };
        let palette = || {
            Some(Self {
                window: read(&NSColor::windowBackgroundColor())?,
                sidebar: read(&NSColor::underPageBackgroundColor())?,
                control: read(&NSColor::controlBackgroundColor())?,
                label: read(&NSColor::labelColor())?,
                secondary: read(&NSColor::secondaryLabelColor())?,
                separator: read(&NSColor::separatorColor())?,
                fill: read(&NSColor::systemFillColor())?,
                accent: read(&NSColor::controlAccentColor())?,
                blue: read(&NSColor::systemBlueColor())?,
                green: read(&NSColor::systemGreenColor())?,
                orange: read(&NSColor::systemOrangeColor())?,
                red: read(&NSColor::systemRedColor())?,
                purple: read(&NSColor::systemPurpleColor())?,
                teal: read(&NSColor::systemTealColor())?,
                pink: read(&NSColor::systemPinkColor())?,
                yellow: read(&NSColor::systemYellowColor())?,
                cyan: read(&NSColor::systemCyanColor())?,
            })
        };
        let colors = Cell::new(None);
        appearance.performAsCurrentDrawingAppearance(&StackBlock::new(|| colors.set(palette())));
        colors.into_inner()
    }
}
