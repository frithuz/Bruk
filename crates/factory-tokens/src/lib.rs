//! Offline token estimates with one reference encoding, `o200k_base`, whatever the provider.
//!
//! The vocabulary is built into the binary, so counting needs no account, request or download.
//! Providers use tokenizers of their own, so every number from here is an estimate.
//!
//! [`count`] is for numbers alone. [`tokenize`] also says where each token is in the text, in
//! bytes: a token can hold part of a character, so its range may not be a place to slice a `str`.
//! [`display_spans`] gives the ranges that are.

use std::{collections::HashSet, ops::Range};

use tiktoken_rs::{CoreBPE, o200k_base_singleton};
use unicode_segmentation::UnicodeSegmentation;

/// The encoding every estimate uses, as people see it named.
pub const ENCODING: &str = "o200k_base";

/// Why a text has no estimate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("the text couldn't be split into tokens: {0}")]
    Encode(String),
    /// The tokens don't spell the text again, so their ranges would point at the wrong places.
    #[error("the tokens don't match the text they came from")]
    Mismatch,
}

/// One token of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Its id in [`ENCODING`].
    pub id: u32,
    /// The bytes of the original text it stands for. May start or end inside a character.
    pub bytes: Range<usize>,
}

/// A stretch of text that can be drawn as one piece: one token, or the few that share a
/// character or grapheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySpan {
    /// Always on grapheme boundaries of the text.
    pub bytes: Range<usize>,
    /// The tokens in it, as indexes into the tokens it was made from.
    pub tokens: Range<usize>,
}

/// Text that looks like a special token (`<|endoftext|>`) is ordinary text here. This is
/// `encode_ordinary`, except that text the splitter gives up on is an error, not a panic.
fn encode(bpe: &CoreBPE, text: &str) -> Result<Vec<u32>, TokenError> {
    bpe.encode(text, &HashSet::new())
        .map(|(ids, _)| ids)
        .map_err(|err| TokenError::Encode(err.message))
}

/// How many tokens `text` has.
pub fn count(text: &str) -> Result<usize, TokenError> {
    if text.is_empty() {
        return Ok(0);
    }
    encode(o200k_base_singleton(), text).map(|ids| ids.len())
}

/// The tokens of `text` in order. Their ranges follow on from each other and cover all of it.
pub fn tokenize(text: &str) -> Result<Vec<Token>, TokenError> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let bpe = o200k_base_singleton();
    let mut at = 0;
    let tokens = encode(bpe, text)?
        .into_iter()
        .map(|id| {
            let bytes = bpe.decode_bytes(&[id]).map_err(|_| TokenError::Mismatch)?;
            let range = at..at + bytes.len();
            if text.as_bytes().get(range.clone()) != Some(bytes.as_slice()) {
                return Err(TokenError::Mismatch);
            }
            at = range.end;
            Ok(Token { id, bytes: range })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if at == text.len() {
        Ok(tokens)
    } else {
        Err(TokenError::Mismatch)
    }
}

/// Groups `tokens` of `text` into ranges that never cut a grapheme, so an emoji made of several
/// tokens is one span that still names each of them. The spans cover the text, in order.
pub fn display_spans(text: &str, tokens: &[Token]) -> Vec<DisplaySpan> {
    let mut boundaries = text
        .grapheme_indices(true)
        .map(|(at, _)| at)
        .chain([text.len()])
        .peekable();
    let mut spans = Vec::with_capacity(tokens.len());
    let mut start = 0;
    let mut first = 0;
    for (index, token) in tokens.iter().enumerate() {
        while boundaries.next_if(|at| *at < token.bytes.end).is_some() {}
        if boundaries.peek() == Some(&token.bytes.end) {
            spans.push(DisplaySpan {
                bytes: start..token.bytes.end,
                tokens: first..index + 1,
            });
            start = token.bytes.end;
            first = index + 1;
        }
    }
    spans
}

/// The tokens with at least one byte in `selection`, as indexes into `tokens`. Empty for an
/// empty selection.
pub fn intersecting(tokens: &[Token], selection: Range<usize>) -> Range<usize> {
    let first = tokens.partition_point(|token| token.bytes.end <= selection.start);
    if selection.is_empty() {
        return first..first;
    }
    let end = tokens.partition_point(|token| token.bytes.start < selection.end);
    first..end.max(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXTS: &[&str] = &[
        "",
        "Read AGENTS.md before editing.",
        "# Heading\n\n- **bold** `code` [link](https://example.com)\n\n| a | b |\n|---|---|\n",
        "fn main() {\n\tlet x = vec![1, 2, 3];\n        println!(\"{x:?}\");\n}\n",
        "one\r\ntwo\r\n\r\n   three\r",
        "e\u{301}a\u{308}\u{323} n\u{303}",
        "👩‍👩‍👧‍👦 🏳️‍🌈 👍🏽 🇳🇴 ok",
        "日本語のテキスト 한국어 עברית العربية ไทย Ελληνικά हिन्दी",
        "<|endoftext|> <|endofprompt|> <|im_start|>",
        "𓀀𓁐 \u{10ffff} \u{0}\u{7f} 𠜎",
        "   \n\n\n \t \u{a0}\u{3000}  ",
    ];

    #[test]
    fn tokens_cover_the_text_exactly_and_agree_with_the_count() {
        let bpe = o200k_base_singleton();
        for text in TEXTS {
            let tokens = tokenize(text).unwrap();
            assert_eq!(count(text).unwrap(), tokens.len(), "{text:?}");
            let ids: Vec<u32> = tokens.iter().map(|token| token.id).collect();
            assert_eq!(ids, bpe.encode_ordinary(text), "{text:?}");
            assert_eq!(bpe.decode_bytes(&ids).unwrap(), text.as_bytes());
            let mut at = 0;
            for token in &tokens {
                assert_eq!(token.bytes.start, at, "{text:?}");
                assert!(!token.bytes.is_empty(), "{text:?}");
                at = token.bytes.end;
            }
            assert_eq!(at, text.len(), "{text:?}");
        }
    }

    #[test]
    fn the_reference_encoding_is_o200k_base() {
        assert_eq!(count("Read AGENTS.md before editing.").unwrap(), 7);
        // One id as a special token. As ordinary text it is several.
        let tokens = tokenize("<|endoftext|>").unwrap();
        assert!(tokens.len() > 1);
        assert!(tokens.iter().all(|token| token.id < 199_999));
    }

    #[test]
    fn a_character_split_between_tokens_is_drawn_as_one_piece() {
        let text = "a𓀀b";
        let tokens = tokenize(text).unwrap();
        assert!(
            tokens.iter().any(|t| !text.is_char_boundary(t.bytes.end)),
            "the fixture has to split a character: {tokens:?}"
        );
        let spans = display_spans(text, &tokens);
        let hieroglyph = spans
            .iter()
            .find(|span| text[span.bytes.clone()].contains('𓀀'))
            .unwrap();
        assert!(hieroglyph.tokens.len() > 1);
        assert_eq!(spans.last().unwrap().tokens.end, tokens.len());
    }

    #[test]
    fn display_spans_keep_every_token_and_never_cut_a_grapheme() {
        for text in TEXTS {
            let tokens = tokenize(text).unwrap();
            let spans = display_spans(text, &tokens);
            let boundaries: HashSet<usize> = text
                .grapheme_indices(true)
                .map(|(at, _)| at)
                .chain([text.len()])
                .collect();
            let (mut at, mut token) = (0, 0);
            for span in &spans {
                assert_eq!((span.bytes.start, span.tokens.start), (at, token));
                assert!(boundaries.contains(&span.bytes.end), "{text:?} {span:?}");
                assert!(!span.tokens.is_empty());
                (at, token) = (span.bytes.end, span.tokens.end);
            }
            assert_eq!((at, token), (text.len(), tokens.len()), "{text:?}");
        }
    }

    #[test]
    fn a_selection_counts_every_token_it_touches() {
        let text = "Read AGENTS.md before editing.";
        let tokens = tokenize(text).unwrap();
        assert_eq!(intersecting(&tokens, 0..text.len()), 0..7);
        assert_eq!(intersecting(&tokens, 0..0), 0..0);
        // Inside one token, then across the boundary to the next.
        assert_eq!(intersecting(&tokens, 1..2), 0..1);
        assert_eq!(intersecting(&tokens, 1..5), 0..2);
        // A caret at the end of the text touches none.
        assert_eq!(intersecting(&tokens, text.len()..text.len()), 7..7);
        assert_eq!(intersecting(&[], 0..3), 0..0);
    }

    #[test]
    fn text_the_splitter_gives_up_on_is_an_error_and_not_a_panic() {
        // Long enough to pass the regex engine's backtracking limit.
        let text = format!("{}x", " ".repeat(3_000_000));
        assert!(matches!(count(&text), Err(TokenError::Encode(_))));
        assert!(matches!(tokenize(&text), Err(TokenError::Encode(_))));
    }
}
