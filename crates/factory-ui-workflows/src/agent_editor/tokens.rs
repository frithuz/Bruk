//! A text in an editor, with its tokens shown behind it.
//!
//! The tokens are colors of the text's own background: nothing is added to the text, so it wraps,
//! scrolls, copies and undoes as it does without them. Only the ones around what's in view are
//! drawn, and none over a selection. Tokens that share a character are drawn as one.

use std::{ops::Range, rc::Rc, sync::Arc};

use factory_store::agent_editor::Tokenized;
use factory_ui_common::{context::grouped_tokens, controls::button};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::editor::{
    Editor, EditorApi, EditorChange, EditorDecoration, EditorEvent, EditorGutterMark,
    EditorPosition, EditorRange, EditorScrollBeyond, EditorSelection, editor,
};
use nsh_core::{
    element::{KeyOptions, on_key_with},
    keymap::{OverFocused, When},
    prelude::*,
};

/// The two backgrounds tokens take turns with. They're of the text's own color and differ in
/// lightness, so they can be told apart without seeing color, and from a selection with it. The
/// colors of Markdown can't be read on the darker one, so the text has none while they're shown.
const TONES: [&str; 2] = [
    "bg-foreground/20 text-foreground",
    "bg-foreground/5 text-foreground",
];
/// Tokens are drawn in stretches of this many bytes, so that scrolling a row changes nothing.
const STRETCH: usize = 4 * 1024;
/// How much is drawn on either side of what's in view.
const MARGIN: usize = 4 * 1024;

/// Where the bytes of a text are in an editor. It counts lines and UTF-16 units, and has one line
/// break for each of `\n`, `\r` and `\r\n`.
#[derive(PartialEq)]
struct TextMap {
    counted: Arc<Tokenized>,
    /// Where each line starts.
    lines: Vec<usize>,
}

impl TextMap {
    fn new(counted: Arc<Tokenized>) -> Self {
        let bytes = counted.text.as_bytes();
        let mut lines = vec![0];
        for (index, byte) in bytes.iter().enumerate() {
            let ends = match byte {
                b'\n' => true,
                b'\r' => bytes.get(index + 1) != Some(&b'\n'),
                _ => false,
            };
            if ends {
                lines.push(index + 1);
            }
        }
        Self { counted, lines }
    }

    fn text(&self) -> &str {
        &self.counted.text
    }

    /// The bytes of a line, without its break.
    fn line(&self, line: usize) -> Range<usize> {
        let start = self.lines[line];
        let end = self.lines.get(line + 1).copied();
        let line = &self.text()[start..end.unwrap_or(self.text().len())];
        start..start + line.trim_end_matches(['\r', '\n']).len()
    }

    fn walk(&self, from: usize) -> Walk<'_> {
        let line = self.lines.partition_point(|start| *start <= from) - 1;
        Walk {
            map: self,
            line,
            byte: self.lines[line],
            column: 0,
        }
    }

    fn position(&self, byte: usize) -> EditorPosition {
        self.walk(byte).to(byte)
    }

    fn byte(&self, at: EditorPosition) -> usize {
        let line = self.line((at.line as usize).min(self.lines.len() - 1));
        let mut column = 0;
        for (index, letter) in self.text()[line.clone()].char_indices() {
            if column >= at.column {
                return line.start + index;
            }
            column += letter.len_utf16() as u32;
        }
        line.end
    }

    fn range(&self, selection: &EditorSelection) -> Range<usize> {
        let (a, b) = (self.byte(selection.anchor), self.byte(selection.head));
        a.min(b)..a.max(b)
    }

    /// The stretch of text to draw tokens in when `shown` is in view.
    fn stretch(&self, shown: EditorRange) -> Range<usize> {
        let start = self.byte(shown.start).saturating_sub(MARGIN) / STRETCH * STRETCH;
        let end = (self.byte(shown.end) + MARGIN).next_multiple_of(STRETCH);
        start..end
    }
}

/// Goes through a text once to find the positions of bytes that come one after the other.
struct Walk<'a> {
    map: &'a TextMap,
    line: usize,
    byte: usize,
    column: u32,
}

impl Walk<'_> {
    fn to(&mut self, byte: usize) -> EditorPosition {
        while let Some(start) = self.map.lines.get(self.line + 1)
            && *start <= byte
        {
            self.line += 1;
            self.byte = *start;
            self.column = 0;
        }
        let end = byte.min(self.map.line(self.line).end);
        if end > self.byte {
            let passed = &self.map.text()[self.byte..end];
            self.column += passed.encode_utf16().count() as u32;
            self.byte = end;
        }
        EditorPosition::new(self.line as u32, self.column)
    }
}

/// What's left of `span` without `holes`, which are in order.
fn outside(span: Range<usize>, holes: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut left = Vec::new();
    let mut from = span.start;
    for hole in holes {
        if hole.start > from && from < span.end {
            left.push(from..hole.start.min(span.end));
        }
        from = from.max(hole.end);
    }
    if from < span.end {
        left.push(from..span.end);
    }
    left
}

fn token_decorations(
    map: &TextMap,
    stretch: Range<usize>,
    selections: &[EditorSelection],
) -> Vec<EditorDecoration> {
    let mut selected: Vec<Range<usize>> = selections
        .iter()
        .map(|selection| map.range(selection))
        .filter(|range| !range.is_empty())
        .collect();
    selected.sort_by_key(|range| range.start);
    let spans = &map.counted.spans;
    let first = spans.partition_point(|span| span.bytes.end <= stretch.start);
    let Some(start) = spans.get(first).map(|span| span.bytes.start) else {
        return Vec::new();
    };
    let mut walk = map.walk(start);
    let mut out = Vec::new();
    for (index, span) in spans.iter().enumerate().skip(first) {
        if span.bytes.start >= stretch.end {
            break;
        }
        for piece in outside(span.bytes.clone(), &selected) {
            let range = EditorRange::new(walk.to(piece.start), walk.to(piece.end));
            if range.start != range.end {
                let mut decoration = EditorDecoration::default();
                decoration.range = range;
                decoration.class = Some(TONES[index % 2].into());
                out.push(decoration);
            }
        }
    }
    out
}

/// Marks the lines of one part of the text.
fn part_decoration(map: &TextMap, part: &Range<usize>) -> Option<EditorDecoration> {
    let text = map.text().get(part.clone())?;
    let start = part.start + (text.len() - text.trim_start_matches(['\r', '\n']).len());
    let end = part.start + text.trim_end_matches(['\r', '\n']).len();
    let mut mark = EditorGutterMark::default();
    mark.class = Some("bg-primary".into());
    let mut decoration = EditorDecoration::default();
    decoration.range = EditorRange::new(map.position(start), map.position(end.max(start)));
    decoration.line_class = Some("bg-muted".into());
    decoration.gutter = Some(mark);
    Some(decoration)
}

/// A token's text on one line.
fn quoted(text: &str) -> String {
    let mut out = String::from("“");
    for letter in text.chars() {
        match letter {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('”');
    out
}

fn counted(tokens: usize) -> String {
    match tokens {
        1 => "1 token".to_owned(),
        n => format!("{} tokens", grouped_tokens(n as u64)),
    }
}

/// The span a caret at `byte` is in: the one after it, or the last at the end of the text.
fn span_at(map: &TextMap, byte: usize) -> Option<usize> {
    let spans = &map.counted.spans;
    let index = spans.partition_point(|span| span.bytes.end <= byte);
    spans.len().checked_sub(1).map(|last| index.min(last))
}

fn describe_span(map: &TextMap, index: usize) -> String {
    let counted = &map.counted;
    let span = &counted.spans[index];
    let ids: Vec<String> = counted.tokens[span.tokens.clone()]
        .iter()
        .map(|token| token.id.to_string())
        .collect();
    let at = map.position(span.bytes.start);
    let text = quoted(&map.text()[span.bytes.clone()]);
    let total = grouped_tokens(counted.tokens.len() as u64);
    let first = span.tokens.start + 1;
    let place = format!("line {}, column {}", at.line + 1, at.column + 1);
    if let [id] = ids.as_slice() {
        format!("Token {first} of {total} · ID {id} · {text} · {place}")
    } else {
        format!(
            "Tokens {first}–{} of {total} · IDs {} · together {text} · {place}",
            span.tokens.end,
            ids.join(", ")
        )
    }
}

/// What the line under the text says about the selection, or about the token at the caret.
fn describe(map: &TextMap, selections: &[EditorSelection]) -> String {
    let Some(selection) = selections.last() else {
        return format!("{}.", counted(map.counted.tokens.len()));
    };
    let range = map.range(selection);
    if range.is_empty() {
        return match span_at(map, range.start) {
            Some(index) => describe_span(map, index),
            None => "No tokens.".to_owned(),
        };
    }
    let touched = map.counted.intersecting(range.clone());
    let spans = &map.counted.spans;
    let whole = spans.binary_search_by_key(&range.start, |span| span.bytes.start);
    match whole {
        Ok(index) if spans[index].bytes == range => {
            format!("Selected: {}", describe_span(map, index))
        }
        _ => format!("{} in the selection.", counted(touched.len())),
    }
}

/// The span to select next, going back or forward from the selection.
fn step(map: &TextMap, selections: &[EditorSelection], back: bool) -> Option<Range<usize>> {
    let spans = &map.counted.spans;
    let last = spans.len().checked_sub(1)?;
    let range = selections
        .last()
        .map_or(0..0, |selection| map.range(selection));
    let index = if back {
        spans
            .partition_point(|span| span.bytes.end <= range.start)
            .saturating_sub(1)
    } else if range.is_empty() {
        span_at(map, range.start)?
    } else {
        spans.partition_point(|span| span.bytes.start < range.end)
    };
    Some(spans[index.min(last)].bytes.clone())
}

/// The bytes of the part of a text that's picked, if one is.
pub(super) type PickedPart = Memo<Option<Range<usize>>>;

pub(super) type OnTyped = Rc<dyn Fn(&str)>;

/// A text whose tokens can be shown.
pub(super) struct TokenText {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) text: Memo<SharedString>,
    /// The tokens of that very text. None while it's being counted.
    pub(super) tokens: Memo<Option<Arc<Tokenized>>>,
    pub(super) show_tokens: Memo<bool>,
    /// The part of the text to mark, and to bring into view when it changes.
    pub(super) part: Option<PickedPart>,
    /// The height to grow between, in rows. Without it the editor fills the room it has.
    pub(super) rows: Option<(u32, u32)>,
    /// Called with what's typed. A text without it can only be read.
    pub(super) on_change: Option<OnTyped>,
    pub(super) handle: ComponentRef<Editor>,
}

impl TokenText {
    pub(super) fn view(self) -> View {
        let Self {
            id,
            label,
            text: shown,
            tokens,
            show_tokens,
            part,
            rows,
            on_change,
            handle,
        } = self;
        let api = move || handle.api::<EditorApi>();
        let map = computed(move || {
            let counted = tokens.get()?;
            (show_tokens.get() || part.is_some()).then(|| Rc::new(TextMap::new(counted)))
        });
        let selections = signal(Vec::<EditorSelection>::new());
        let stretch = signal(0..STRETCH);
        // Where the text is scrolled to only the editor knows, so this runs when it says it
        // scrolled, and when there are new tokens.
        let look = move || {
            let next = map.with_untracked(|map| {
                let map = map.as_ref()?;
                Some(map.stretch(api()?.visible_range()))
            });
            if let Some(next) = next
                && stretch.with_untracked(|now| *now != next)
            {
                stretch.set(next);
            }
        };
        effect(move || {
            map.with(|_| {});
            look();
        });
        let decorations = computed(move || {
            map.with(|map| {
                let Some(map) = map else { return Vec::new() };
                let mut out: Vec<_> = part
                    .and_then(|part| part.get())
                    .and_then(|part| part_decoration(map, &part))
                    .into_iter()
                    .collect();
                if show_tokens.get() {
                    out.extend(
                        selections
                            .with(|selections| token_decorations(map, stretch.get(), selections)),
                    );
                }
                out
            })
        });
        if let Some(part) = part {
            let place = computed(move || {
                let part = part.get()?;
                map.with(|map| {
                    let map = map.as_ref()?;
                    let text = map.text().get(part.clone())?;
                    let blank = text.len() - text.trim_start_matches(['\r', '\n']).len();
                    Some(map.position(part.start + blank))
                })
            });
            effect(move || {
                if let Some(place) = place.get()
                    && let Some(api) = api()
                {
                    api.set_selections(vec![EditorSelection::caret(place)]);
                    api.reveal_position(place, false);
                }
            });
        }

        let focused = signal(false);
        // The editor would indent. This is a field of a form, so Tab goes to the next one, and
        // Command-] and Command-[ indent.
        effect(move || {
            if focused.get() {
                for key in ["tab", "shift+tab"] {
                    let options = KeyOptions {
                        when: When::Always,
                        repeat: true,
                        pass_through: true,
                        over_focused: OverFocused::Always,
                        ..KeyOptions::default()
                    };
                    on_key_with(key, options, |_| {});
                }
            }
        });
        let read_only = on_change.is_none();
        let mut field = editor()
            .component_ref(&handle)
            .accessibility_label(label)
            .language("markdown")
            .value(move || Some(shown.get()))
            .read_only(read_only)
            .soft_wrap(true)
            .line_numbers(false)
            .folding(false)
            .active_line(false)
            .indent_guides(false)
            .auto_close(false)
            .scroll_beyond_last_line(EditorScrollBeyond::None)
            .font_size(px(12.5))
            .decorations(move || decorations.get())
            .on_selection_change(move |next: &Vec<EditorSelection>| selections.set(next.clone()))
            .on_scroll(move |_: &EditorEvent| look())
            .on_focus(move || focused.set(true))
            .on_blur(move || focused.set(false));
        if let Some(on_change) = on_change {
            field = field.on_change(move |change: &EditorChange| on_change(&change.value));
        }
        let mut frame = view()
            .test_id(id)
            .min_w(px(0.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(move || {
                if focused.get() {
                    palette::focus_ring()
                } else {
                    palette::field_border()
                }
            })
            .bg(palette::card_inset_bg())
            .overflow_hidden();
        frame = if let Some((least, most)) = rows {
            field = field.min_rows(least).max_rows(most);
            frame.child(field)
        } else {
            frame.flex_1().min_h(px(0.0)).child(field.flex_1())
        };

        let mut all = view().gap(px(6.0)).min_w(px(0.0)).child(frame);
        if rows.is_none() {
            all = all.flex_1().min_h(px(0.0));
        }
        all.child(when(
            move || show_tokens.get(),
            move || token_bar(id, map, selections, handle),
        ))
    }
}

/// The token at the caret in words, and buttons that go from token to token.
fn token_bar(
    id: &'static str,
    map: Memo<Option<Rc<TextMap>>>,
    selections: Signal<Vec<EditorSelection>>,
    handle: ComponentRef<Editor>,
) -> impl IntoElement {
    let go = move |back: bool| {
        let next = map.with_untracked(|map| {
            let map = map.as_ref()?;
            let bytes = selections.with_untracked(|selections| step(map, selections, back))?;
            Some(EditorSelection::new(
                map.position(bytes.start),
                map.position(bytes.end),
            ))
        });
        if let Some(next) = next
            && let Some(api) = handle.api::<EditorApi>()
        {
            api.reveal_position(next.head, false);
            api.set_selections(vec![next]);
        }
    };
    let arrow = move |name: &'static str, label: &'static str, back: bool| {
        button()
            .test_id(&format!("{id}-{name}"))
            .accessibility_label(label)
            .on_press(move || go(back))
            .disabled(move || map.with(Option::is_none))
            .size(px(24.0))
            .flex_shrink_0()
            .rounded(px(6.0))
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .disabled_style(|s| s.opacity(0.5))
            .child(if back {
                icons::chevron_left(palette::text_secondary()).into_element()
            } else {
                icons::chevron_right(palette::text_secondary()).into_element()
            })
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(arrow("previous-token", "Previous token", true))
        .child(arrow("next-token", "Next token", false))
        .child(
            text(move || {
                map.with(|map| match map {
                    Some(map) => selections.with(|selections| describe(map, selections)),
                    None => "Counting tokens…".to_owned(),
                })
            })
            .test_id(&format!("{id}-token"))
            .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
            .shrink_and_wrap()
            .selectable(true)
            .tabular_nums()
            .text_size(px(11.5))
            .text_color(palette::text_secondary()),
        )
}

#[cfg(test)]
mod tests;
