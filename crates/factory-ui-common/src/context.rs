//! The Context sidebar: a compact control in a page's header, and the panel it opens beside the
//! page, or below it in a narrow window. Chats shows an agent's context window with it, the agent
//! editor an estimate of an agent's instructions. Each caller keeps its own state and gives the
//! names, rows and numbers; nothing here knows about either.

use factory_ui_kit::{icons, palette};
use nsh_base::{table, table_body, table_cell, table_head, table_header, table_row};
use nsh_core::prelude::*;

use crate::controls::{activity_progress, button};

pub const CONTEXT_PANEL_WIDTH: f32 = 300.0;

/// How much of something is used. An unknown limit isn't one of zero: there's no share of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// What is being filled, as screen readers hear it: "Context window".
    pub name: String,
    pub used: u64,
    pub limit: Option<u64>,
}

impl Usage {
    /// From 0 to 1, at most 1 when it's over.
    pub fn fraction(&self) -> Option<f64> {
        let limit = self.limit.filter(|limit| *limit > 0)?;
        Some((self.used as f64 / limit as f64).clamp(0.0, 1.0))
    }

    /// "4.2K of 200K tokens", or "4.2K tokens" without a limit.
    pub fn total_label(&self) -> String {
        if let Some(limit) = self.limit.filter(|limit| *limit > 0) {
            format!(
                "{} of {} tokens",
                compact_tokens(self.used),
                compact_tokens(limit)
            )
        } else {
            format!("{} tokens", compact_tokens(self.used))
        }
    }
}

/// The test ids of one Context sidebar.
#[derive(Debug, Clone, Copy)]
pub struct ContextIds {
    pub button: &'static str,
    pub meter: &'static str,
    pub panel: &'static str,
    pub close: &'static str,
}

/// What the header's control says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextControl {
    pub usage: Usage,
    /// The text on it: "4.2K / 200K".
    pub text: String,
    /// Its whole name for screen readers.
    pub label: String,
    /// Whether it has a gauge. One without a limit to fill says nothing.
    pub gauge: bool,
}

/// The control that opens and closes the panel. `focus` lets the panel's close button give the
/// keyboard focus back to it.
pub fn context_button(
    ids: ContextIds,
    control: impl Fn() -> ContextControl + 'static,
    open: impl Fn() -> bool + 'static,
    toggle: impl Fn() + 'static,
    focus: Option<ElementRef>,
) -> impl IntoElement {
    let open = computed(open);
    let control = computed(control);
    let mut control_button = button();
    if let Some(focus) = &focus {
        control_button = control_button.element_ref(focus);
    }
    control_button
        .test_id(ids.button)
        .accessibility_label(move || Some(control.with(|c| c.label.clone()).into()))
        .on_press(toggle)
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(move || {
            if open.get() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if open.get() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || {
            control.with(|c| {
                c.gauge
                    .then(|| meter(&c.usage).test_id(ids.meter).w(px(30.0)))
            })
        }))
        .child(
            text(move || control.with(|c| c.text.clone()))
                .tabular_nums()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

/// The compact gauge in the header and the full meter in the open panel.
pub fn meter(usage: &Usage) -> nsh_base::ProgressElement {
    let fraction = usage.fraction();
    activity_progress(
        format!("{}, {}", usage.name, usage.total_label()),
        fraction,
        palette::segmented_track_bg(),
        fullness_color(fraction.unwrap_or_default()),
    )
}

/// Blue while there is room, amber past 70%, red past 90%.
pub fn fullness_color(fraction: f64) -> palette::Color {
    if fraction >= 0.9 {
        palette::destructive_text()
    } else if fraction >= 0.7 {
        palette::warning_text()
    } else {
        palette::link_blue()
    }
}

/// A page and the panel beside it. The panel goes below once the page is narrower than `beside`.
/// Switching axis preserves focus, drafts and scroll positions.
pub fn panes(stacked: Signal<bool>, beside: f32) -> View {
    view()
        .flex_1()
        .min_h(px(0.0))
        .on_layout(move |b: &nsh_core::geometry::Bounds<Points>| {
            stacked.set(b.size.width.0 < beside);
        })
        .style_with(move |s| {
            if stacked.get() {
                s.flex_col()
            } else {
                s.flex_row()
            }
        })
}

/// A panel of [`panes`], as wide as `width` beside the page.
pub fn side_panel(stacked: Signal<bool>, width: f32) -> View {
    view()
        .style_with(move |s| {
            if stacked.get() {
                s.h(relative(0.45)).border_t_1()
            } else {
                s.w(px(width)).border_l_1()
            }
        })
        .flex_shrink_0()
        .min_h(px(0.0))
        .border_color(palette::divider_color())
        .bg(palette::header_bg())
}

/// The open Context panel: its title, a close button, and `body` in a scroller of its own.
pub fn context_panel(
    stacked: Signal<bool>,
    ids: ContextIds,
    title: &'static str,
    close_label: &'static str,
    close: impl Fn() + 'static,
    focus: Option<ElementRef>,
    body: impl IntoElement,
) -> View {
    side_panel(stacked, CONTEXT_PANEL_WIDTH)
        .test_id(ids.panel)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(8.0))
                .child(
                    text(title)
                        .flex_1()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id(ids.close)
                        .accessibility_label(close_label)
                        .on_press(move || {
                            close();
                            if let Some(focus) = &focus {
                                focus.focus();
                            }
                        })
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_subdued())),
                ),
        )
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .child(view().px(px(14.0)).pb(px(16.0)).gap(px(14.0)).child(body)),
        )
}

/// The total over its meter, with a line of `detail` below. The meter is left out when the
/// caller has no `meter_id` for it.
pub fn usage_summary(
    total_id: &str,
    meter_id: Option<&str>,
    usage: &Usage,
    detail: &str,
) -> impl IntoElement + use<> {
    let fraction = usage.fraction().unwrap_or_default();
    let mut summary = view().gap(px(3.0)).child(
        text(usage.total_label())
            .test_id(total_id)
            .tabular_nums()
            .text_size(px(17.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    if let Some(id) = meter_id {
        summary = summary.child(meter(usage).test_id(id));
    }
    if !detail.is_empty() {
        summary = summary.child(text(detail.to_owned()).text_size(px(11.5)).text_color(
            if fraction >= 0.7 {
                fullness_color(fraction)
            } else {
                palette::text_subdued()
            },
        ));
    }
    summary
}

/// A smaller line in the panel, about what's above it.
pub fn note(words: impl Into<String>) -> Text {
    text(words.into())
        .text_size(px(11.5))
        .text_color(palette::text_subdued())
}

/// "850", "17.6K", "200K", "1M", "1.5M".
pub fn compact_tokens(tokens: u64) -> String {
    let (value, unit) = match tokens {
        0..1_000 => return tokens.to_string(),
        1_000..1_000_000 => (tokens as f64 / 1_000.0, "K"),
        _ => (tokens as f64 / 1_000_000.0, "M"),
    };
    let digits = if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    let digits = digits.strip_suffix(".0").unwrap_or(&digits).to_owned();
    format!("{digits}{unit}")
}

/// A slice's share of the whole: "62%", "1.9%", "<0.1%".
pub fn share_of(tokens: u64, whole: u64) -> String {
    if whole == 0 {
        return String::new();
    }
    let pct = tokens as f64 / whole as f64 * 100.0;
    if pct >= 10.0 {
        format!("{pct:.0}%")
    } else if pct >= 0.1 {
        format!("{pct:.1}%")
    } else if tokens > 0 {
        "<0.1%".to_owned()
    } else {
        "0%".to_owned()
    }
}

/// "17,631".
pub fn grouped_tokens(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// One row of a [`usage_table`].
#[derive(Clone)]
pub struct UsageRow {
    pub id: String,
    pub icon: Option<(icons::ContextSlice, palette::Color)>,
    pub name: String,
    pub tokens: String,
    pub share: String,
    /// A total row, set apart from the rows above it.
    pub total: bool,
}

/// A table of token counts: a column of named, colored-icon rows, their tokens, and their
/// share of a whole. Screen readers get a table with column headers; the icons are hidden
/// from them since each row's name says what it is.
pub fn usage_table(
    test_id: &str,
    label: &'static str,
    first_column: &'static str,
    tokens_width: f32,
    rows: Vec<UsageRow>,
) -> impl IntoElement {
    const SHARE_COL: f32 = 44.0;
    let header_cell = |label: &'static str, width: Option<f32>| {
        let name = text(label)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_subdued());
        if let Some(w) = width {
            table_head().w(px(w)).child(name.text_right())
        } else {
            table_head().flex_1().min_w(px(0.0)).child(name)
        }
    };
    let header = table_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(5.0))
        .bg(palette::table_header_bg())
        .border_b_1()
        .border_color(palette::divider_color())
        .child(header_cell(first_column, None))
        .child(header_cell("Tokens", Some(tokens_width)))
        .child(header_cell("Share", Some(SHARE_COL)));

    let last = rows.len().saturating_sub(1);
    let mut body = table_body();
    for (index, row) in rows.into_iter().enumerate() {
        let weight = if row.total {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        };
        let mut name_cell = table_cell()
            .flex_1()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(7.0));
        if let Some((slice, color)) = row.icon {
            name_cell = name_cell.child(
                view()
                    .accessibility_elements_hidden(true)
                    .child(icons::context_slice(slice, color)),
            );
        }
        name_cell = name_cell.child(
            text(row.name)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(if row.total {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if row.total {
                    palette::text_primary()
                } else {
                    palette::text_secondary()
                }),
        );
        let mut line = table_row()
            .test_id(&format!("{test_id}-row-{}", row.id))
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(6.0))
            .child(name_cell)
            .child(
                table_cell().w(px(tokens_width)).child(
                    text(row.tokens)
                        .text_right()
                        .tabular_nums()
                        .text_size(px(12.0))
                        .font_weight(weight)
                        .text_color(palette::text_primary()),
                ),
            )
            .child(
                table_cell().w(px(SHARE_COL)).child(
                    text(row.share)
                        .text_right()
                        .tabular_nums()
                        .text_size(px(11.5))
                        .text_color(palette::text_subdued()),
                ),
            );
        if row.total {
            line = line.bg(palette::table_header_bg());
        }
        if index != last {
            line = line.border_b_1().border_color(palette::divider_color());
        }
        body = body.child(line);
    }

    table()
        .test_id(test_id)
        .accessibility_label(label)
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .overflow_hidden()
        .bg(palette::card_bg())
        .child(table_header().child(header))
        .child(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(used: u64, limit: Option<u64>) -> Usage {
        Usage {
            name: "Instructions".to_owned(),
            used,
            limit,
        }
    }

    #[test]
    fn an_unknown_limit_has_no_share_and_a_passed_one_is_full() {
        assert_eq!(usage(500, None).fraction(), None);
        assert_eq!(usage(500, Some(0)).fraction(), None);
        assert_eq!(usage(500, Some(1_000)).fraction(), Some(0.5));
        assert_eq!(usage(5_000, Some(1_000)).fraction(), Some(1.0));
        assert_eq!(usage(500, None).total_label(), "500 tokens");
        assert_eq!(usage(500, Some(0)).total_label(), "500 tokens");
        assert_eq!(
            usage(4_200, Some(200_000)).total_label(),
            "4.2K of 200K tokens"
        );
    }

    #[test]
    fn counts_and_shares_are_short() {
        for (tokens, short) in [
            (0, "0"),
            (850, "850"),
            (17_631, "17.6K"),
            (200_000, "200K"),
            (1_500_000, "1.5M"),
        ] {
            assert_eq!(compact_tokens(tokens), short);
        }
        assert_eq!(grouped_tokens(17_631), "17,631");
        assert_eq!(share_of(62, 100), "62%");
        assert_eq!(share_of(19, 1_000), "1.9%");
        assert_eq!(share_of(1, 10_000), "<0.1%");
        assert_eq!(share_of(0, 10), "0%");
        assert_eq!(share_of(5, 0), "");
    }
}
