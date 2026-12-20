//! Bruk › Licenses… (BRUK-71): what Bruk ships that others made, and the licenses it's used under,
//! from `factory_licenses`, as `<binary> license` prints them. The list on the left has the
//! fonts, the Rust standard library, each license the Rust crates are used under, then what the
//! crates embed; the selected one's texts show on the right, each under what it covers. They're
//! many (one for each copyright line, for MIT), so only those near the view are drawn.
//!
//! Test ids: `licenses-download-sbom` for the download, `licenses-row-fonts`,
//! `licenses-row-std`, `licenses-row-<license>` (the
//! license's SPDX id in lower case with dashes for anything else: `licenses-row-apache-2-0`) and
//! `licenses-row-embedded-<crate>` (`licenses-row-embedded-two-face`) for the rows;
//! `licenses-detail` for what the selected row shows; `licenses-text` for each license's text in
//! it; `licenses-missing` and `licenses-std-missing` for the notes a development build shows when
//! it was made without the crates' list or the standard library's notices.

use factory_licenses::{
    Embedded, FONTS, LicenseGroup, LicenseText, Notice, STANDARD_TEXT_NOTE, STD_TITLE, Sbom,
    SbomFormat,
};
use factory_ui_common::controls::{
    button, detail_tab, detail_tabs, focus_ring, radio_option, radio_row,
};
use factory_ui_kit::long_text::{paragraphs, wrapping_mono_block};
use factory_ui_kit::sidebar;
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{current_window, window},
    prelude::*,
};

use super::{icons, palette};
use crate::store;

/// What the list on the left has selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Entry {
    #[default]
    Fonts,
    /// The Rust standard library.
    Std,
    /// The crates' license at this index of `factory_licenses::crate_licenses()`.
    Crates(usize),
    /// What a crate embeds, at this index of `factory_licenses::embedded()`.
    Embedded(usize),
}

/// The Licenses window: whether it's open and focused, and what it shows.
#[derive(Clone, Default)]
struct LicensesWindow {
    open: bool,
    focused: bool,
    entry: Entry,
    format: SbomFormat,
    download_notice: Option<String>,
}

fn state() -> Signal<LicensesWindow> {
    global::<LicensesWindow>()
}

/// Opens the Licenses window, or brings it to the front, on what it showed last.
pub(crate) fn open_licenses() {
    state().update(|s| {
        s.open = true;
        s.focused = true;
    });
}

fn close_licenses() {
    state().update(|s| {
        s.open = false;
        s.focused = false;
        s.download_notice = None;
    });
}

/// Whether the Licenses window is open and the one in front, for File › Close Window.
pub(crate) fn licenses_focused() -> bool {
    state().with(|s| s.open && s.focused)
}

/// Closes the Licenses window when it's the one in front, and says whether it was.
pub(crate) fn close_licenses_if_focused() -> bool {
    let focused = licenses_focused();
    if focused {
        close_licenses();
    }
    focused
}

fn selected() -> Entry {
    state().with(|s| s.entry)
}

fn select(entry: Entry) {
    state().update(|s| s.entry = entry);
}

fn group(index: usize) -> Option<&'static LicenseGroup> {
    factory_licenses::crate_licenses().get(index)
}

fn embedded(index: usize) -> Option<&'static Embedded> {
    factory_licenses::embedded().get(index)
}

/// A license's SPDX id as test ids carry it: `apache-2-0` for `Apache-2.0`.
fn slug(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn crates_label(count: usize) -> String {
    match count {
        1 => "1 crate".to_owned(),
        n => format!("{n} crates"),
    }
}

/// `rustc 1.100.0` for `rustc 1.100.0 (0ef1bc386 2026-11-09)`.
fn short_toolchain(toolchain: &str) -> &str {
    toolchain.split(" (").next().unwrap_or(toolchain)
}

/// The Licenses window, a normal window centred on the main one as it opens, as Preferences is.
pub(crate) fn licenses_window() -> impl IntoElement {
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(px(38.0));

    let mut attrs = WindowAttributes::default();
    attrs.title_bar = Some(title_bar);
    attrs.resizable = Some(true);
    attrs.min_size = Some(Some(Size::new(px(680.0), px(480.0))));
    attrs.close_on_escape = Some(true);
    attrs.minimizable = Some(false);
    attrs.maximizable = Some(false);
    attrs.taskbar = Some(false);

    window()
        .id("licenses")
        .kind(WindowKind::Normal)
        .parent(store::MAIN_WINDOW_ID)
        .default_size(Size::new(px(880.0), px(660.0)))
        .default_position(WindowPosition::ParentCenter)
        .title(factory_store::window_title("Licenses"))
        .attributes(attrs)
        .open(|| state().with(|s| s.open))
        .on_open_change(|change| {
            if !change.open {
                close_licenses();
            }
        })
        .content(licenses_surface)
}

fn licenses_surface() -> impl IntoElement {
    current_window().on_focus_change(|focused| state().update(|s| s.focused = focused));

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(header())
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .child(rail())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .test_id("licenses-detail")
                        .role(AccessibilityRole::TabPanel)
                        .label("License notices")
                        .child(dynamic(|| detail(selected()))),
                ),
        )
}

fn sbom_file(format: SbomFormat) -> (&'static str, &'static str) {
    match format {
        SbomFormat::CycloneDx => ("CycloneDX JSON", "bruk.cdx.json"),
        SbomFormat::Spdx => ("SPDX JSON", "bruk.spdx.json"),
    }
}

fn sbom_download() -> impl IntoElement {
    let panel = view()
        .flex_shrink_0()
        .gap(px(6.0))
        .px(px(16.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(palette::border_color())
        .child(
            text("Software bill of materials")
                .text_size(sidebar::label(13.0))
                .font_weight(FontWeight::MEDIUM),
        );
    let Ok(sbom) = factory_licenses::sbom() else {
        return panel.child(
            text("Unavailable in this development build.")
                .test_id("licenses-sbom-missing")
                .text_size(sidebar::label(11.5))
                .text_color(palette::text_muted()),
        );
    };
    let mut formats = radio_row("SBOM format")
        .max_w(relative(1.0))
        .justify_center();
    for format in [SbomFormat::CycloneDx, SbomFormat::Spdx] {
        formats = formats.child(radio_option(
            sbom_file(format).0,
            move || state().with(|s| s.format == format),
            move || {
                state().update(|s| {
                    s.format = format;
                    s.download_notice = None;
                })
            },
        ));
    }
    panel
        .child(formats)
        .child(
            button()
                .test_id("licenses-download-sbom")
                .accessibility_label("Download SBOM")
                .on_press(move || download_sbom(sbom))
                .flex_row()
                .justify_center()
                .items_center()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.85))
                .child(icons::download_tray(palette::text_secondary()))
                .child(text("Download SBOM…").text_size(sidebar::label(12.5))),
        )
        .child(
            text(|| {
                state().with(|s| {
                    s.download_notice
                        .clone()
                        .unwrap_or_else(|| sbom_file(s.format).1.to_owned())
                })
            })
            .text_size(sidebar::label(11.5))
            .text_color(palette::text_secondary()),
        )
}

fn download_sbom(sbom: Sbom) {
    use std::io::Write;

    let format = state().with(|s| s.format);
    let (label, filename) = sbom_file(format);
    state().update(|s| s.download_notice = None);
    store::export_json_file(
        "Download SBOM",
        filename.to_owned(),
        move |file| file.write_all(sbom.json(format).as_bytes()),
        move |result| {
            state().update(|s| {
                s.download_notice = Some(match result {
                    Ok(()) => format!("Saved the SBOM as {label}."),
                    Err(err) => format!("Couldn’t save the SBOM. {err}"),
                });
            });
        },
    );
}

fn header() -> impl IntoElement {
    nsh_base::title_bar()
        .test_id("licenses-title-bar")
        .h(px(38.0))
        .justify_center()
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .child(
            text("Licenses")
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
}

// --- The list ---------------------------------------------------------------------------------

fn rail() -> impl IntoElement {
    let mut list = detail_tabs("Licenses")
        .test_id("licenses-list")
        .p(px(10.0))
        .gap(px(2.0))
        .child(
            text("Bruk includes these fonts, Rust code and other works, which others made. Each is used under the license shown.")
                .px(px(6.0))
                .pt(px(2.0))
                .pb(px(8.0))
                .text_size(sidebar::label(11.5))
                .text_color(palette::text_muted()),
        )
        .child(section_label("Fonts".to_owned()))
        .child(row(
            "licenses-row-fonts".to_owned(),
            "Atkinson Hyperlegible".to_owned(),
            FONTS.license.to_owned(),
            Entry::Fonts,
        ))
        .child(section_label("Rust".to_owned()))
        .child(row(
            "licenses-row-std".to_owned(),
            "Standard library".to_owned(),
            match factory_licenses::std_library() {
                Ok(std) => format!(
                    "{} \u{b7} {}",
                    short_toolchain(std.toolchain),
                    crates_label(std.crates)
                ),
                Err(_) => "Not in this build".to_owned(),
            },
            Entry::Std,
        ));

    match factory_licenses::missing_crates() {
        Some(reason) => {
            list = list.child(section_label("Rust crates".to_owned())).child(
                view()
                    .test_id("licenses-missing")
                    .px(px(8.0))
                    .py(sidebar::row_padding(6.0))
                    .gap(px(3.0))
                    .child(
                        text("Not in this build")
                            .text_size(sidebar::label(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(format!(
                            "This development build was made without the list of its crates and their licenses: {reason}"
                        ))
                        .selectable(true)
                        .text_size(sidebar::label(11.5))
                        .text_color(palette::text_muted()),
                    ),
            );
        }
        None => {
            list = list.child(section_label(format!(
                "Rust crates \u{b7} {}",
                factory_licenses::crate_count()
            )));
            for (index, group) in factory_licenses::crate_licenses().iter().enumerate() {
                list = list.child(row(
                    format!("licenses-row-{}", slug(group.id)),
                    group.name.to_owned(),
                    crates_label(group.crates),
                    Entry::Crates(index),
                ));
            }
        }
    }

    let embedded = factory_licenses::embedded();
    if !embedded.is_empty() {
        list = list.child(section_label("Embedded in crates".to_owned()));
        for (index, works) in embedded.iter().enumerate() {
            list = list.child(row(
                format!("licenses-row-embedded-{}", slug(works.by.name)),
                works.title.to_owned(),
                format!("In {}", works.by),
                Entry::Embedded(index),
            ));
        }
    }

    view()
        .w(px(264.0))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(sbom_download())
        .child(
            scroll()
                .test_id("licenses-scroll")
                .flex_1()
                .min_h(px(0.0))
                .child(list),
        )
}

fn section_label(label: String) -> impl IntoElement {
    text(label)
        .role(AccessibilityRole::Header)
        .px(px(8.0))
        .pt(px(10.0))
        .pb(px(4.0))
        .text_size(sidebar::label(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_muted())
}

fn row(test_id: String, title: String, subtitle: String, entry: Entry) -> impl IntoElement {
    let is_selected = move || selected() == entry;
    detail_tab(title.clone())
        .test_id(&test_id)
        .accessibility_description(subtitle.clone())
        .selected(is_selected)
        .on_press(move || select(entry))
        .w_full()
        .rounded(px(8.0))
        .px(px(8.0))
        .py(sidebar::row_padding(6.0))
        .gap(px(1.5))
        .bg(move || {
            if is_selected() {
                palette::nav_active_bg()
            } else {
                palette::transparent()
            }
        })
        .hover(move |s| {
            if is_selected() {
                s
            } else {
                s.bg(palette::sidebar_hover_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(
            text(title)
                .text_size(sidebar::label(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
        .child(
            text(subtitle)
                .text_size(sidebar::label(11.5))
                .text_color(move || {
                    if is_selected() {
                        palette::nav_active_muted_fg()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
}

// --- The selected entry -----------------------------------------------------------------------

fn detail(entry: Entry) -> AnyElement {
    match entry {
        Entry::Std => std_detail(),
        Entry::Crates(index) if let Some(group) = group(index) => crates_detail(group),
        Entry::Embedded(index) if let Some(works) = embedded(index) => covered_detail(
            works.title.to_owned(),
            format!("Embedded in {}", works.by),
            works.about,
            works.notices,
        ),
        _ => fonts_detail(),
    }
}

fn std_detail() -> AnyElement {
    match factory_licenses::std_library() {
        Ok(std) => covered_detail(
            STD_TITLE.to_owned(),
            format!("Built into Bruk by {}", std.toolchain),
            std.about,
            std.notices,
        ),
        Err(reason) => detail_pane(scroll())
            .flex_1()
            .min_h(px(0.0))
            .child(
                view()
                    .p(px(22.0))
                    .gap(px(14.0))
                    .child(detail_header(
                        STD_TITLE.to_owned(),
                        "Not in this build".to_owned(),
                    ))
                    .child(
                        text(format!(
                            "This development build was made without the Rust standard library's notices: {reason}"
                        ))
                        .test_id("licenses-std-missing")
                        .selectable(true)
                        .text_size(px(12.5))
                        .text_color(palette::text_secondary()),
                    ),
            )
            .into_element(),
    }
}

/// Notices under what each covers, after what they're about.
fn covered_detail(
    title: String,
    subtitle: String,
    about: &'static str,
    notices: &'static [Notice],
) -> AnyElement {
    detail_pane(list(notices.len(), move |at| {
        view().px(px(22.0)).pb(px(14.0)).child(dynamic(move || {
            let notice = &notices[at.index().min(notices.len().saturating_sub(1))];
            license_card(
                Some(("Covers", notice.covers.join(", "))),
                None,
                notice.text,
            )
        }))
    }))
    .header(
        view()
            .px(px(22.0))
            .pt(px(22.0))
            .pb(px(14.0))
            .gap(px(14.0))
            .child(detail_header(title, subtitle))
            .child(
                text(about)
                    .selectable(true)
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            ),
    )
    .estimated_item_size(px(380.0))
    .flex_1()
    .min_h(px(0.0))
    .into_element()
}

fn detail_pane<T: Interactive + Accessible>(pane: T) -> T {
    pane.test_id("license-notices")
        .label("License details")
        .focusable(true)
        .focus_visible(focus_ring)
}

fn fonts_detail() -> AnyElement {
    detail_pane(scroll())
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .p(px(22.0))
                .gap(px(14.0))
                .child(detail_header(
                    FONTS.title(),
                    format!(
                        "{}, bundled with Bruk as its interface and code fonts",
                        FONTS.license
                    ),
                ))
                .child(license_card(None, None, FONTS.text)),
        )
        .into_element()
}

fn crates_detail(group: &'static LicenseGroup) -> AnyElement {
    let texts: &'static [LicenseText] = group.texts;
    let subtitle = match texts.len() {
        1 => format!("{} \u{b7} {}", group.id, crates_label(group.crates)),
        n => format!(
            "{} \u{b7} {}, with {n} copies of the license between them",
            group.id,
            crates_label(group.crates)
        ),
    };
    detail_pane(list(texts.len(), move |at| {
        view().px(px(22.0)).pb(px(14.0)).child(dynamic(move || {
            let text: &'static LicenseText = &texts[at.index().min(texts.len() - 1)];
            let crates: Vec<String> = text.used_by.iter().map(ToString::to_string).collect();
            license_card(
                Some(("Used by", crates.join(", "))),
                text.standard.then_some(STANDARD_TEXT_NOTE),
                text.text,
            )
        }))
    }))
    .header(
        view()
            .px(px(22.0))
            .pt(px(22.0))
            .pb(px(14.0))
            .child(detail_header(group.name.to_owned(), subtitle)),
    )
    .estimated_item_size(px(380.0))
    .flex_1()
    .min_h(px(0.0))
    .into_element()
}

fn detail_header(title: String, subtitle: String) -> impl IntoElement {
    view()
        .gap(px(3.0))
        .child(
            text(title)
                .selectable(true)
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

/// A license's text in a card, under what it covers ("Used by" and the crates, say) when there's
/// anything, and a note about the text when there's one.
///
/// The text wraps at the card's width, but a line with a run too long to wrap (a row of dashes, a
/// long URL) can't, and the card's `overflow_hidden` would cut its end off in a narrow window
/// (BRUK-238). So the text is in a wrapping monospace block, a text for each of its paragraphs: a
/// paragraph with such a run is as wide as the run, and the block scrolls sideways to it, while
/// the others still wrap at the card's width. The paragraphs select together, and a copy gives the
/// text as it is.
fn license_card(
    covers: Option<(&'static str, String)>,
    note: Option<&'static str>,
    license: &'static str,
) -> AnyElement {
    let mut card = view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden();
    if let Some((label, covered)) = covers {
        let mut head = view()
            .px(px(16.0))
            .py(px(10.0))
            .gap(px(2.0))
            .child(
                text(label)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_muted()),
            )
            .child(
                text(covered)
                    .selectable(true)
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            );
        if let Some(note) = note {
            head = head.child(
                text(note)
                    .pt(px(4.0))
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }
        card = card
            .child(head)
            .child(view().h(px(1.0)).w_full().bg(palette::divider_color()));
    }
    card.child(
        view().px(px(16.0)).py(px(12.0)).selectable(true).child(
            wrapping_mono_block(
                0.0,
                paragraphs(license).into_iter().map(|paragraph| {
                    text(paragraph)
                        .text_size(px(11.5))
                        .text_color(palette::text_primary())
                }),
            )
            .test_id("licenses-text"),
        ),
    )
    .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ids_carry_the_license_in_lower_case_with_dashes() {
        assert_eq!(slug("MIT"), "mit");
        assert_eq!(slug("Apache-2.0"), "apache-2-0");
        assert_eq!(
            slug("Apache-2.0 WITH LLVM-exception"),
            "apache-2-0-with-llvm-exception"
        );
    }

    #[test]
    fn crates_are_counted_in_words() {
        assert_eq!(crates_label(1), "1 crate");
        assert_eq!(crates_label(346), "346 crates");
    }

    #[test]
    fn the_font_license_reads_the_same_in_paragraphs() {
        let text = FONTS.text;
        assert!(paragraphs(text).len() > 1);
        assert_eq!(paragraphs(text).join("\n"), text.trim_end());
    }

    #[test]
    fn the_toolchain_is_named_without_its_commit() {
        assert_eq!(
            short_toolchain("rustc 1.100.0 (0ef1bc386 2026-11-09)"),
            "rustc 1.100.0"
        );
        assert_eq!(short_toolchain("rustc 1.100.0"), "rustc 1.100.0");
    }
}
