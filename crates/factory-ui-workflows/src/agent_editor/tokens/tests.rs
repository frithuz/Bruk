use super::*;

fn map(text: &str) -> TextMap {
    TextMap::new(Arc::new(Tokenized::new(text).unwrap()))
}

fn at(line: u32, column: u32) -> EditorPosition {
    EditorPosition::new(line, column)
}

fn select(from: EditorPosition, to: EditorPosition) -> EditorSelection {
    EditorSelection::new(from, to)
}

/// What the decorations color, read back from the text.
fn colored(map: &TextMap, decorations: &[EditorDecoration]) -> Vec<(String, bool)> {
    decorations
        .iter()
        .map(|decoration| {
            let range = map.byte(decoration.range.start)..map.byte(decoration.range.end);
            let first = decoration.class.as_deref() == Some(TONES[0]);
            (map.text()[range].to_owned(), first)
        })
        .collect()
}

#[test]
fn positions_count_utf16_units_and_every_kind_of_line_break() {
    let text = "a\r\nbé😀x\r\n\n\tend\rlast";
    let map = map(text);
    for (needle, place) in [
        ("a", at(0, 0)),
        ("b", at(1, 0)),
        ("😀", at(1, 2)),
        ("x", at(1, 4)),
        ("\t", at(3, 0)),
        ("end", at(3, 1)),
        ("last", at(4, 0)),
    ] {
        let byte = text.find(needle).unwrap();
        assert_eq!(map.position(byte), place, "{needle:?}");
        assert_eq!(map.byte(place), byte, "{needle:?}");
    }
    assert_eq!(map.position(text.len()), at(4, 4));
    // Past the end of a line, or of the text, is its end.
    assert_eq!(map.byte(at(0, 9)), 1);
    assert_eq!(map.byte(at(9, 9)), text.len());
}

#[test]
fn colors_take_turns_and_leave_no_text_out() {
    let text = "# Rules\n\n- Café 👩‍👩‍👧 `let x = 1;`\n\t日本語 e\u{301}\n";
    let map = map(text);
    let decorations = token_decorations(&map, 0..text.len(), &[]);
    let colored = colored(&map, &decorations);
    let all: String = colored.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(all.replace('\n', ""), text.replace('\n', ""));
    assert!(colored.iter().any(|(text, _)| text.contains("👩‍👩‍👧")));
    assert!(colored.iter().any(|(text, _)| text.contains("e\u{301}")));
    let spans = &map.counted.spans;
    assert!(
        spans.len() < map.counted.tokens.len(),
        "the emoji has several tokens"
    );
    assert!(colored.windows(2).any(|two| two[0].1 != two[1].1));
}

#[test]
fn only_the_stretch_in_view_is_drawn_and_the_colors_stay_when_it_moves() {
    let text = "word another \n".repeat(5_000);
    let map = map(&text);
    let near = token_decorations(&map, 0..STRETCH, &[]);
    let far = token_decorations(&map, STRETCH..2 * STRETCH, &[]);
    assert!(near.len() < map.counted.spans.len() / 4);
    let last = near.last().unwrap();
    let shared = far.iter().find(|decoration| decoration.range == last.range);
    if let Some(shared) = shared {
        assert_eq!(shared.class, last.class);
    }
    let stretch = map.stretch(EditorRange::new(at(2_000, 0), at(2_040, 0)));
    assert!(stretch.start <= map.byte(at(2_000, 0)));
    assert!(stretch.end >= map.byte(at(2_040, 0)));
}

#[test]
fn a_selection_has_no_token_colors_over_it() {
    let text = "one two three four";
    let map = map(text);
    let selection = [select(at(0, 5), at(0, 10))];
    let colored = colored(&map, &token_decorations(&map, 0..text.len(), &selection));
    let all: String = colored.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(all, "one tree four");
    // A caret isn't a selection.
    let caret = [EditorSelection::caret(at(0, 5))];
    let whole = token_decorations(&map, 0..text.len(), &caret);
    assert_eq!(whole, token_decorations(&map, 0..text.len(), &[]));
}

#[test]
fn the_line_below_names_the_token_at_the_caret_and_counts_a_selection() {
    let map = map("Hello, wörld\n");
    let id = map.counted.tokens[0].id;
    let total = map.counted.tokens.len();
    assert_eq!(
        describe(&map, &[EditorSelection::caret(at(0, 0))]),
        format!("Token 1 of {total} · ID {id} · “Hello” · line 1, column 1")
    );
    assert_eq!(
        describe(&map, &[select(at(0, 0), at(0, 5))]),
        format!("Selected: Token 1 of {total} · ID {id} · “Hello” · line 1, column 1")
    );
    // Half of each of two tokens.
    assert_eq!(
        describe(&map, &[select(at(0, 3), at(0, 6))]),
        "2 tokens in the selection."
    );
    assert_eq!(
        describe(&self::map(""), &[EditorSelection::caret(at(0, 0))]),
        "No tokens."
    );
}

#[test]
fn tokens_that_share_a_character_keep_their_ids() {
    let text = "🧿";
    let map = map(text);
    let ids: Vec<String> = map
        .counted
        .tokens
        .iter()
        .map(|token| token.id.to_string())
        .collect();
    assert!(ids.len() > 1);
    assert_eq!(map.counted.spans.len(), 1);
    let words = describe(&map, &[EditorSelection::caret(at(0, 0))]);
    assert_eq!(
        words,
        format!(
            "Tokens 1–{0} of {0} · IDs {1} · together “🧿” · line 1, column 1",
            ids.len(),
            ids.join(", ")
        )
    );
    assert!(!words.contains('\u{fffd}'));
}

#[test]
fn stepping_goes_through_every_token_and_stops_at_the_ends() {
    let text = "one two\nthree";
    let map = map(text);
    let spans = &map.counted.spans;
    let mut selection = vec![EditorSelection::caret(at(0, 0))];
    for span in spans {
        let next = step(&map, &selection, false).unwrap();
        assert_eq!(next, span.bytes);
        selection = vec![select(map.position(next.start), map.position(next.end))];
    }
    let last = spans.last().unwrap().bytes.clone();
    assert_eq!(step(&map, &selection, false), Some(last));
    for span in spans.iter().rev().skip(1) {
        let next = step(&map, &selection, true).unwrap();
        assert_eq!(next, span.bytes);
        selection = vec![select(map.position(next.start), map.position(next.end))];
    }
    assert_eq!(step(&map, &selection, true), Some(spans[0].bytes.clone()));
    assert_eq!(step(&self::map(""), &[], false), None);
}

#[test]
fn a_part_is_marked_without_the_blank_lines_around_it() {
    let text = "own\n\n## File: a.md\n\nfirst\nsecond\n\n";
    let map = map(text);
    let start = text.find("## File").unwrap() - 2;
    let decoration = part_decoration(&map, &(start..text.len())).unwrap();
    assert_eq!(decoration.range, EditorRange::new(at(2, 0), at(5, 6)));
    assert!(decoration.line_class.is_some());
    // A range of an older, longer text marks nothing.
    assert!(part_decoration(&map, &(0..text.len() + 1)).is_none());
}
