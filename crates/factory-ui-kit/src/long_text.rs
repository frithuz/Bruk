//! Long text in tight places: names, paths, messages and output that can be longer than the room
//! they're given.
//!
//! nsh lays out as React Native does: a view in a `flex_row` keeps the width its content asks for
//! unless it's told to shrink (`flex_shrink` is 0 by default), so a long text beside others runs
//! past the edge of its row, where a card's `overflow_hidden` cuts it off. `.truncate()` alone
//! doesn't help: it cuts a text at the edge of the text's own box, and that box is still as wide as
//! the whole text. And text breaks lines only where Unicode allows a break (UAX #14), so a hash, a
//! base64 string or a row of dashes can't wrap at all. The pieces here make text shrink to the
//! room it has and then wrap or cut it, or show its lines whole in a block that scrolls sideways.

use nsh_core::{EllipsizeMode, prelude::*};

use crate::palette;

/// The size of a [`label_value_row`]'s label and value.
const ROW_TEXT_SIZE: f32 = 12.0;
/// The room between a [`label_value_row`]'s label and its value.
const ROW_GAP: f32 = 10.0;

/// Text that shrinks to the room its row leaves it, then wraps or cuts what doesn't fit there.
///
/// In a row a text keeps its whole width unless it's told to shrink, and `.truncate()` doesn't
/// tell it to, so a truncated text still runs past the row's edge, uncut. Each of these makes the
/// text shrink (`flex_shrink(1.0)`, and `min_w(0)` so no minimum width stops it) as well as wrap
/// or cut it. With room to spare it keeps the width it needs; add `.flex_1()` for a text that
/// should take the rest of its row whatever its length.
pub trait TextInRow {
    /// Shrinks to the room its row leaves it and wraps onto more lines there, growing downward:
    /// for messages and values that should show whole.
    fn shrink_and_wrap(self) -> Self;

    /// Shrinks to the room its row leaves it and keeps to one line, ending with an ellipsis where
    /// it's cut: for names and titles whose start says what they are.
    fn shrink_and_truncate(self) -> Self;

    /// Shrinks to the room its row leaves it and keeps to one line, with an ellipsis in its
    /// middle where it's cut, so its start and its end both show: for values that have no place
    /// to break and whose end matters, such as paths, hostnames, environment variable names, URLs
    /// and SSH targets.
    fn shrink_and_truncate_middle(self) -> Self;
}

impl TextInRow for Text {
    fn shrink_and_wrap(self) -> Self {
        self.flex_shrink(1.0).min_w(px(0.0))
    }

    fn shrink_and_truncate(self) -> Self {
        self.shrink_and_wrap().truncate()
    }

    fn shrink_and_truncate_middle(self) -> Self {
        self.shrink_and_wrap()
            .number_of_lines(1u32)
            .text_overflow(EllipsizeMode::Middle)
    }
}

/// A label and its value side by side, as inspectors and settings list facts ([`LabelValueRow`]).
///
/// Give the value as a `text(...)` with what is its own, such as a test id; the row sets its
/// type: 12 points, medium weight, tabular figures and the primary text color, unless
/// [`LabelValueRow::value_color`] or [`LabelValueRow::mono`] says otherwise.
pub fn label_value_row(label: impl Into<SharedString>, value: Text) -> LabelValueRow {
    LabelValueRow {
        label: label.into(),
        value,
        label_width: None,
        colored: false,
    }
}

/// A row of a label, muted and on one line at the left, and its value beside it. A value too long
/// for the room beside the label shrinks to that room and wraps onto more lines, so the row grows
/// downward instead of running past its edge, and the label stays level with the value's first
/// line.
///
/// The label is as wide as its text, and a value that fits sits at the row's right edge, as the
/// inspectors show their facts. With [`LabelValueRow::label_width`] the labels of a list line up
/// in a column instead, and each value starts after it.
#[must_use = "a row shows once it's a child of a view"]
pub struct LabelValueRow {
    label: SharedString,
    value: Text,
    label_width: Option<f32>,
    /// The value's color was given ([`LabelValueRow::value_color`]).
    colored: bool,
}

impl LabelValueRow {
    /// The value in the app's monospace font, as code, commands and identifiers show.
    pub fn mono(mut self) -> Self {
        self.value = self.value.app_class("font-mono");
        self
    }

    /// The value's color, in place of the primary text color.
    pub fn value_color(mut self, color: impl IntoReactive<AdaptiveColor>) -> Self {
        self.value = self.value.text_color(color);
        self.colored = true;
        self
    }

    /// Lines the label up in a column `width` wide, as a list of settings or facts does, where
    /// the row has room: each value starts after the column, at its left. In a narrow row the
    /// column gives up room so the value keeps some: it takes no more than a third of the row, but
    /// never less than its label needs to stay on one line.
    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = Some(width);
        self
    }
}

impl IntoElement for LabelValueRow {
    fn into_element(self) -> AnyElement {
        let label = text(self.label)
            .text_size(px(ROW_TEXT_SIZE))
            .text_color(palette::text_muted());
        let mut value = self
            .value
            .shrink_and_wrap()
            .text_size(px(ROW_TEXT_SIZE))
            .font_weight(FontWeight::MEDIUM)
            .tabular_nums();
        if !self.colored {
            value = value.text_color(palette::text_primary());
        }
        let row = view().flex_row().items_start().gap(px(ROW_GAP));
        match self.label_width {
            // The label never shrinks, so it keeps to one line; the value takes what's left.
            None => row
                .justify_between()
                .child(label.flex_shrink_0())
                .child(value),
            // Both start from a set width, the value's twice the label's, and grow or shrink
            // keeping to that share: the label column is `width` wide with room to spare and a
            // third of a narrower row, but no narrower than its label on one line (its automatic
            // minimum, which a label that never wraps makes its whole text).
            Some(width) => row
                .child(
                    label
                        .basis(px(width))
                        .flex_shrink(1.0)
                        .min_w(auto())
                        .app_class("whitespace-nowrap"),
                )
                .child(value.basis(px(2.0 * width)).flex_grow(1.0)),
        }
        .into_element()
    }
}

/// Monospace text whose lines show whole: diff lines, code blocks and license texts. A line with a
/// long unbroken run (a lockfile hash, a base64 string, a row of dashes) can't wrap, and a card's
/// `overflow_hidden` would cut off its end with no way to see it. In this block no line wraps:
/// each stays one line, and the block scrolls sideways when the widest is wider than the block.
/// [`wrapping_mono_block`] is for lines that should wrap where they can, such as a command's
/// output.
///
/// `content` holds the lines: one text with line breaks, or a column of rows, such as a diff's
/// lines, each with its own background, which then reaches the block's right edge or the widest
/// line's end, whichever is further. Its texts are in the app's monospace font unless they set a
/// font of their own. In a row, give the block `.flex_1().min_w(px(0.0))` so it takes the room the
/// row leaves it rather than the widest line's width.
pub fn mono_block(content: impl IntoElement) -> Scroll {
    scroll().horizontal().child(
        view()
            // As wide as the block when every line is shorter.
            .flex_grow(1.0)
            // Both inherit: the texts inside take the font and keep each line whole.
            .app_class("font-mono whitespace-nowrap")
            .child(content),
    )
}

/// Monospace lines that wrap, and scroll sideways only where they can't: shell and tool output and
/// log messages, whose lines are often long but mostly have places to break. Each line wraps at the
/// block's width where Unicode allows a break, as text does in a column. A line with an unbroken
/// run wider than the block (a hash, a base64 string, a row of dashes) is as wide as that run
/// instead, wrapping its other words there, so a card's `overflow_hidden` doesn't cut its end
/// off, and the block scrolls sideways to it; the lines around it still wrap at the block's width.
/// [`mono_block`] is for lines that shouldn't wrap at all, such as a diff's.
///
/// Each of `lines` is a line's view: a text, or a row such as a badge, the line's text and a
/// suffix, whose text [`TextInRow::shrink_and_wrap`]s beside parts that `flex_shrink_0`. `gap`
/// is the room between lines. Their texts are in the app's monospace font unless they set a font
/// of their own.
pub fn wrapping_mono_block(gap: f32, lines: impl IntoIterator<Item = impl IntoElement>) -> Scroll {
    let mut column = view()
        // As wide as the block whatever its lines' lengths, so each line wraps at the block's width.
        .flex_1()
        .gap(px(gap))
        // Inherits: the texts inside take the font.
        .app_class("font-mono");
    for line in lines {
        column = column.child(
            view().flex_row().child(
                view()
                    // Shrinks from its whole length to the block's width, but no narrower than
                    // its longest unbroken run (CSS's automatic minimum): a line with a longer run
                    // stays as wide as that run, past the block's edge, for it to scroll to.
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_w(auto())
                    .child(line),
            ),
        );
    }
    scroll().horizontal().child(column)
}

/// A text in paragraphs, for a [`wrapping_mono_block`] that shows a text with line breaks, such as a
/// license or what a tool gave back, a text for each paragraph. Each paragraph is its run of lines
/// with the blank lines before it, so that a blank line stays a line of the paragraph after it, and
/// the paragraphs joined with line breaks are the text again, but for the blank lines at its end.
/// A paragraph with a run too long to wrap is as wide as that run, and the others still wrap at the
/// block's width.
pub fn paragraphs(text: &str) -> Vec<&str> {
    let text = text.trim_end();
    let mut paragraphs = Vec::new();
    // Where the paragraph being read starts, and where its last line with text ends.
    let (mut start, mut text_end) = (0, None);
    // Whether a blank line came after that line.
    let mut blank_since_text = false;
    let mut at = 0;
    for line in text.split('\n') {
        let end = at + line.len();
        if line.trim().is_empty() {
            blank_since_text = text_end.is_some();
        } else {
            if let Some(text_end) = text_end
                && blank_since_text
            {
                paragraphs.push(&text[start..text_end]);
                // After the line break that ends the paragraph's last line.
                start = text_end + 1;
            }
            text_end = Some(end);
            blank_since_text = false;
        }
        at = end + 1;
    }
    paragraphs.push(&text[start..]);
    paragraphs
}
