//! Structured and streaming secret redaction using longest-first Aho-Corasick matching.
//!
//! Redaction NEVER runs raw string replacement on unparsed JSON streams; it operates on
//! parsed text fields, JSON string leaves, diffs, errors, and rolling streaming buffers.

use std::{fmt, sync::Arc};

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use base64::Engine as _;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use factory_types::DiffFileChange;

/// Types whose user-facing fields can be scrubbed in place by a [`SecretRedactor`].
pub trait Redactable {
    fn redact_with(&mut self, redactor: &SecretRedactor);
}

/// Minimum number of Unicode scalar values for matching inside a word.
pub const SUBSTRING_CHARS: usize = 8;

/// Multi-pattern longest-first secret redactor built per execution from resolved secret values.
/// `Debug` shows how many patterns it has, never the patterns themselves.
#[derive(Clone)]
pub struct SecretRedactor {
    automaton: Option<AhoCorasick>,
    /// Every pattern with its replacement, longest first, so a redactor with more can be built
    /// from this one ([`SecretRedactor::with_raw_pairs`]).
    entries: Vec<(String, String)>,

    max_pattern_len: usize,
}

impl fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("patterns", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Default for SecretRedactor {
    fn default() -> Self {
        Self::empty()
    }
}

impl SecretRedactor {
    /// An empty no-op redactor.
    pub fn empty() -> Self {
        Self {
            automaton: None,
            entries: Vec::new(),

            max_pattern_len: 0,
        }
    }

    /// Builds a redactor from `(placeholder_label, secret)` pairs.
    ///
    /// Pass the Env secret's name (e.g. `"LINEAR_TOKEN"`) for Env secrets or `"internal"` for
    /// sealed Internal credentials. Empty values are skipped.
    pub fn from_secrets<'a>(
        secrets: impl IntoIterator<Item = (&'a str, &'a SecretString)>,
    ) -> Self {
        Self::from_raw_pairs(
            secrets
                .into_iter()
                .map(|(label, secret)| (label.to_owned(), secret.expose_secret().to_owned())),
        )
    }

    /// Builds a redactor from raw `(placeholder_label, value)` pairs.
    pub fn from_raw_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        Self::from_pattern_pairs(raw_entries(pairs))
    }

    /// This redactor's secrets and raw `(placeholder_label, value)` pairs besides, as
    /// [`SecretRedactor::from_raw_pairs`] takes them: for a value that only exists while
    /// something runs (a session's token), on top of the run's secrets.
    #[must_use]
    pub fn with_raw_pairs(&self, pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut entries = self.entries.clone();
        entries.extend(raw_entries(pairs));
        Self::from_pattern_pairs(entries)
    }

    fn from_pattern_pairs(mut entries: Vec<(String, String)>) -> Self {
        if entries.is_empty() {
            return Self::empty();
        }
        // Sort longest-first and deduplicate so longer secrets always win over substrings.
        entries.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        entries.dedup_by(|a, b| a.0 == b.0);

        let max_pattern_len = entries.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
        let patterns: Vec<&str> = entries.iter().map(|(p, _)| p.as_str()).collect();
        // An invalid short match must not hide another valid match at the same
        // position or inside it. Filter all overlaps before choosing the longest.
        let automaton = AhoCorasickBuilder::new().build(patterns).ok();

        Self {
            automaton,
            entries,

            max_pattern_len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.automaton.is_none()
    }

    /// Respect word boundaries in text and conservatively match any occurrence in binary files.
    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        let Some(ac) = &self.automaton else {
            return false;
        };
        match std::str::from_utf8(bytes) {
            Ok(text) => ac
                .find_overlapping_iter(text)
                .any(|m| valid_match(text, m, false)),
            Err(_) => ac.is_match(bytes),
        }
    }

    /// Whether `raw` is one of the values this redactor removes, as it was given.
    pub(crate) fn covers(&self, raw: &str) -> bool {
        self.entries.iter().any(|(pattern, _)| pattern == raw)
    }

    pub fn max_pattern_len(&self) -> usize {
        self.max_pattern_len
    }

    /// Redacts all registered secret variants in `text`.
    pub fn redact(&self, text: &str) -> String {
        self.prefix(text, text.len(), false).0
    }

    /// Could a secret starting in this record still be completed by a
    /// future record? An ordinary complete line need not be delayed.
    pub fn needs_lookahead(&self, text: &str, following: &str) -> bool {
        self.entries.iter().any(|(pattern, _)| {
            let start = text
                .len()
                .saturating_sub(pattern.len().saturating_sub(following.len() + 1));
            let suffix = &text[text.ceil_char_boundary(start)..];
            suffix.char_indices().any(|(at, _)| {
                pattern
                    .strip_prefix(&suffix[at..])
                    .is_some_and(|rest| rest.starts_with(following))
            })
        })
    }

    /// Redact one labeled record with lookahead into later records.
    /// Returns the number of bytes consumed from the following records,
    /// which keep their own labels. Supply up to max_pattern_len bytes of
    /// lookahead (rounded up to a character boundary) or the entire tail.
    pub fn redact_record(&self, text: &mut String, following: &str) -> usize {
        if self.is_empty() || text.is_empty() {
            return 0;
        }
        let size = text.len();
        text.push_str(following);
        let (safe, cut) = self.prefix(text, size, false);
        *text = safe;
        cut - size
    }

    /// Redact a whole source file in one pass. Preserve the coordinates
    /// of later lines even when a match spans several lines.
    pub fn redact_lines(&self, text: &str) -> String {
        self.replace(text, text.len(), false, true).0
    }

    /// Only starts before `settled` have enough lookahead to decide word boundaries.
    /// Return the raw length consumed as a replacement may run beyond that point.
    fn prefix(&self, text: &str, settled: usize, left_word: bool) -> (String, usize) {
        self.replace(text, settled, left_word, false)
    }

    fn replace(&self, text: &str, settled: usize, left_word: bool, lines: bool) -> (String, usize) {
        let Some(ac) = &self.automaton else {
            return (text[..settled].to_owned(), settled);
        };
        let mut matches: Vec<_> = ac
            .find_overlapping_iter(text)
            .filter(|&m| m.start() < settled && valid_match(text, m, left_word))
            .collect();
        matches.sort_unstable_by_key(|m| (m.start(), std::cmp::Reverse(m.end())));
        let mut out = String::with_capacity(settled);
        let mut cut = 0;
        for m in matches {
            if m.start() < cut {
                continue;
            }
            out.push_str(&text[cut..m.start()]);
            out.push_str(&self.entries[m.pattern().as_usize()].1);
            if lines {
                out.extend(text[m.start()..m.end()].matches('\n').map(|_| '\n'));
            }
            cut = m.end();
        }
        if cut < settled {
            out.push_str(&text[cut..settled]);
            cut = settled;
        }
        (out, cut)
    }

    /// Recursively scrubs every `Value::String` leaf in a parsed JSON value without corrupting
    /// JSON syntax or object keys.
    pub fn redact_json_value(&self, value: &mut Value) {
        match value {
            Value::String(s) => {
                let redacted = self.redact(s);
                if redacted != *s {
                    *s = redacted;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_json_value(item);
                }
            }
            Value::Object(map) => {
                for (key, val) in map.iter_mut() {
                    // Never rewrite internal serde discriminator tags or enum identifiers if a
                    // weak secret happens to collide with them.
                    if matches!(
                        key.as_str(),
                        "type" | "kind" | "status" | "provider" | "role"
                    ) && val.is_string()
                    {
                        continue;
                    }
                    if super::is_secret_field(key) && !val.is_null() {
                        *val = Value::String("[secret:internal]".into());
                    } else {
                        self.redact_json_value(val);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    /// Redacts all diff headers and lines in place.
    pub fn redact_diffs(&self, diffs: &mut [DiffFileChange]) {
        if self.is_empty() {
            return;
        }
        for diff in diffs {
            diff.path = self.redact(&diff.path);
            diff.hunk_header = self.redact(&diff.hunk_header);
            for line in &mut diff.lines {
                line.text = self.redact(&line.text);
            }
        }
    }

    /// Runs a structured redaction pass over any [`Redactable`] domain value.
    pub fn redact_item<T: Redactable>(&self, item: &mut T) {
        if self.is_empty() {
            return;
        }
        item.redact_with(self);
    }
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn valid_match(text: &str, m: aho_corasick::Match, left_word: bool) -> bool {
    text[m.range()].chars().take(SUBSTRING_CHARS).count() == SUBSTRING_CHARS
        || (!text[..m.start()]
            .chars()
            .next_back()
            .map_or(left_word, word)
            && !text[m.end()..].chars().next().is_some_and(word))
}

fn raw_entries(pairs: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for (label, raw) in pairs {
        let replacement = format!("[secret:{label}]");
        for variant in secret_variants(&raw) {
            entries.push((variant, replacement.clone()));
        }
    }
    entries
}

/// Rolling-tail streaming redactor for token-delta streams (e.g. Claude `--include-partial-messages`).
///
/// Keeps the longest possible unfinished pattern and lookahead until no secret
/// starting in them can still grow, so neither a secret split across arbitrarily many small token
/// deltas nor the rest of a longer secret that starts with a shorter one appears unredacted in
/// the UI.
#[derive(Clone)]
pub struct StreamingRedactor {
    redactor: Arc<SecretRedactor>,
    /// Raw text not emitted yet. It is never redacted in place: a match that runs into the next
    /// delta has to be found in the original bytes.
    pending: String,
    left_word: bool,
}

impl fmt::Debug for StreamingRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamingRedactor").finish_non_exhaustive()
    }
}

impl StreamingRedactor {
    pub fn new(redactor: Arc<SecretRedactor>) -> Self {
        Self {
            redactor,
            pending: String::new(),
            left_word: false,
        }
    }

    /// Appends a streaming delta and returns the safe, redacted prefix ready to emit immediately.
    pub fn push(&mut self, delta: &str) -> String {
        if self.redactor.is_empty() {
            return delta.to_owned();
        }
        self.take_record(Some(delta), usize::MAX).0
    }

    /// Keep output from separately observed records in order while
    /// looking across their boundaries. Return the safe prefix of the
    /// oldest record and the number of input bytes it consumed. A match
    /// may consume the beginning of one or more later records.
    ///
    /// Supply a new delta once, then an empty delta while draining.
    /// Only None means that the stream has ended.
    pub fn take_record(&mut self, delta: Option<&str>, limit: usize) -> (String, usize) {
        if let Some(text) = delta {
            self.pending.push_str(text);
        }
        // At least one byte beyond a short match is needed. Input is valid UTF-8
        // so a following scalar is complete whenever its first byte is present.
        let tail = if delta.is_some() {
            self.redactor.max_pattern_len()
        } else {
            0
        };
        let settled = self
            .pending
            .floor_char_boundary(self.pending.len().saturating_sub(tail).min(limit));
        if settled == 0 {
            return (String::new(), 0);
        }
        let (emit, cut) = self.redactor.prefix(&self.pending, settled, self.left_word);
        self.left_word = self.pending[..cut].chars().next_back().is_some_and(word);
        self.pending.drain(..cut);
        (emit, cut)
    }

    /// Flushes and redacts all remaining buffered text (call at end of message or turn).
    pub fn flush(&mut self) -> String {
        let left = std::mem::take(&mut self.left_word);
        let remaining = std::mem::take(&mut self.pending);
        self.redactor.prefix(&remaining, remaining.len(), left).0
    }
}

fn secret_variants(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };

    push(raw.to_owned());

    let trimmed_nl = raw.trim_end_matches(['\r', '\n']);
    if trimmed_nl != raw {
        push(trimmed_nl.to_owned());
    }
    let trimmed = raw.trim();
    if trimmed != raw && trimmed != trimmed_nl {
        push(trimmed.to_owned());
    }

    // JSON-string-escaped variant (inner content without surrounding quotes).
    for base in [raw, trimmed_nl] {
        if base.chars().count() < SUBSTRING_CHARS {
            continue;
        }
        if let Ok(json_str) = serde_json::to_string(base)
            && json_str.len() >= 2
        {
            push(json_str[1..json_str.len() - 1].to_owned());
        }
    }

    // Standard & URL-safe base64 (with and without `=`).
    for base in [raw, trimmed_nl] {
        if base.chars().count() < SUBSTRING_CHARS {
            continue;
        }
        let bytes = base.as_bytes();
        push(base64::engine::general_purpose::STANDARD.encode(bytes));
        push(base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes));
        push(base64::engine::general_purpose::URL_SAFE.encode(bytes));
        push(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes));

        // Percent-encoded variants (uppercase/lowercase hex, %20 and + for space).
        push(percent_encode(base, true, false));
        push(percent_encode(base, false, false));
        if base.contains(' ') {
            push(percent_encode(base, true, true));
            push(percent_encode(base, false, true));
        }
    }

    out
}

fn percent_encode(input: &str, uppercase: bool, space_as_plus: bool) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' && space_as_plus {
            out.push('+');
        } else if uppercase {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_first_prevents_partial_leakage() {
        let short = SecretString::from("tok_123456".to_owned());
        let long = SecretString::from("tok_123456_extra_suffix".to_owned());
        let redactor = SecretRedactor::from_secrets([("SHORT", &short), ("LONG", &long)]);

        let out = redactor.redact("found tok_123456_extra_suffix and tok_123456");
        assert_eq!(out, "found [secret:LONG] and [secret:SHORT]");
    }

    #[test]
    fn more_pairs_add_to_the_secrets_a_redactor_has() {
        let key = SecretString::from("lin_api_0123456789".to_owned());
        let run = SecretRedactor::from_secrets([("LINEAR_API_KEY", &key)]);
        let session = run.with_raw_pairs([(
            "BRUK_MCP_TOKEN".to_owned(),
            "0f1e2d3c4b5a69788796a5b4c3d2e1f0".to_owned(),
        )]);
        assert_eq!(
            session.redact("lin_api_0123456789 0f1e2d3c4b5a69788796a5b4c3d2e1f0"),
            "[secret:LINEAR_API_KEY] [secret:BRUK_MCP_TOKEN]"
        );
        // The run's own redactor is left as it was.
        assert_eq!(
            run.redact("0f1e2d3c4b5a69788796a5b4c3d2e1f0"),
            "0f1e2d3c4b5a69788796a5b4c3d2e1f0"
        );
        let empty = SecretRedactor::empty().with_raw_pairs([("T".to_owned(), String::new())]);
        assert!(empty.is_empty());
        // Debug never shows a pattern.
        let shown = format!("{session:?}");
        assert!(
            !shown.contains("lin_api") && !shown.contains("0f1e2d"),
            "{shown}"
        );
    }

    #[test]
    fn streaming_redactor_catches_secret_split_across_chunks() {
        let sec = SecretString::from("sk_live_abcdefgh1234".to_owned());
        let redactor = Arc::new(SecretRedactor::from_secrets([("STRIPE_KEY", &sec)]));
        let mut stream = StreamingRedactor::new(redactor);

        let mut emitted = String::new();
        for chunk in ["Here is ", "sk_li", "ve_ab", "cdef", "gh1234", " done!"] {
            let piece = stream.push(chunk);
            assert!(
                !piece.contains("sk_live_abcdefgh1234"),
                "leaked raw secret in chunk: {piece}"
            );
            emitted.push_str(&piece);
        }
        emitted.push_str(&stream.flush());
        assert_eq!(emitted, "Here is [secret:STRIPE_KEY] done!");
    }

    /// Streams `chunks` through a fresh [`StreamingRedactor`] and returns everything it emitted,
    /// checking that it never holds back more than the longest pattern plus a partial UTF-8 character.
    fn stream_all(redactor: &Arc<SecretRedactor>, chunks: &[&str]) -> String {
        let mut stream = StreamingRedactor::new(Arc::clone(redactor));
        let mut emitted = String::new();
        for chunk in chunks {
            emitted.push_str(&stream.push(chunk));
            assert!(
                stream.pending.len() <= redactor.max_pattern_len() + 3,
                "held back {} bytes",
                stream.pending.len()
            );
        }
        emitted.push_str(&stream.flush());
        emitted
    }

    #[test]
    fn streaming_redactor_waits_for_a_longer_secret_that_starts_with_a_shorter_one() {
        let short = SecretString::from("tok_123456".to_owned());
        let long = SecretString::from("tok_123456_extra_suffix".to_owned());
        let redactor = Arc::new(SecretRedactor::from_secrets([
            ("SHORT", &short),
            ("LONG", &long),
        ]));
        let mut stream = StreamingRedactor::new(redactor);

        let mut emitted = String::new();
        for chunk in [
            "found tok_123456",
            "_extra_suffix",
            " and tok_123456",
            " done",
        ] {
            let piece = stream.push(chunk);
            assert!(
                !piece.contains("_extra_suffix"),
                "leaked the end of the longer secret: {piece}"
            );
            emitted.push_str(&piece);
        }
        emitted.push_str(&stream.flush());
        assert_eq!(emitted, "found [secret:LONG] and [secret:SHORT] done");
    }

    #[test]
    fn streaming_redactor_matches_one_shot_redaction_however_the_text_is_split() {
        let secrets = [
            ("SHORT", "tok_123456"),
            ("LONG", "tok_123456_extra_suffix"),
            ("INNER", "456_extra"),
            ("UNICODE", "clé-secrète-ü"),
        ]
        .map(|(label, raw)| (label, SecretString::from(raw.to_owned())));
        let redactor = Arc::new(SecretRedactor::from_secrets(
            secrets.iter().map(|(label, secret)| (*label, secret)),
        ));
        let text = "a tok_123456_extra_suffix b tok_123456 c tok_123456_extra d clé-secrète-ü \
                    e tok_123456tok_123456_extra_suffix";
        let expected = redactor.redact(text);
        assert_eq!(
            expected,
            "a [secret:LONG] b [secret:SHORT] c [secret:SHORT]_extra d [secret:UNICODE] \
             e [secret:SHORT][secret:LONG]"
        );

        // Every split into three chunks, empty ones included, so also every split into two.
        let bounds: Vec<usize> = (0..=text.len())
            .filter(|&i| text.is_char_boundary(i))
            .collect();
        for (i, &a) in bounds.iter().enumerate() {
            for &b in &bounds[i..] {
                let chunks = [&text[..a], &text[a..b], &text[b..]];
                assert_eq!(
                    stream_all(&redactor, &chunks),
                    expected,
                    "split at {a} and {b}"
                );
            }
        }

        let chars: Vec<String> = text.chars().map(String::from).collect();
        let chunks: Vec<&str> = chars.iter().map(String::as_str).collect();
        assert_eq!(
            stream_all(&redactor, &chunks),
            expected,
            "one char at a time"
        );
    }

    #[test]
    fn redacts_multiline_json_escaped_base64_and_percent_encoded_variants() {
        let sec = SecretString::from("line1\nline2/a b+c".to_owned());
        let redactor = SecretRedactor::from_secrets([("PEM", &sec)]);

        let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(sec.expose_secret());
        let json_esc = serde_json::to_string(sec.expose_secret()).unwrap();
        let inner_json = &json_esc[1..json_esc.len() - 1];
        let pct = percent_encode(sec.expose_secret(), true, false);

        assert_eq!(
            redactor.redact(&format!("raw={}", sec.expose_secret())),
            "raw=[secret:PEM]"
        );
        assert_eq!(redactor.redact(&format!("b64={b64}")), "b64=[secret:PEM]");
        assert_eq!(
            redactor.redact(&format!("json={inner_json}")),
            "json=[secret:PEM]"
        );
        assert_eq!(redactor.redact(&format!("url={pct}")), "url=[secret:PEM]");
    }

    #[test]
    fn json_value_redaction_preserves_valid_json_when_weak_secret_matches_keys() {
        let weak = SecretString::from("messages".to_owned());
        let redactor = SecretRedactor::from_secrets([("WEAK", &weak)]);

        let mut val = serde_json::json!({
            "type": "messages",
            "messages": [{"text": "hello messages world"}]
        });
        redactor.redact_json_value(&mut val);
        assert_eq!(val["type"], "messages");
        assert!(val["messages"].is_array());
        assert_eq!(val["messages"][0]["text"], "hello [secret:WEAK] world");
    }

    #[test]
    fn standalone_matches_wait_for_both_unicode_boundaries_even_after_rotation() {
        let r = Arc::new(SecretRedactor::from_raw_pairs(
            ["dev", "dev.x", "x", "1234567", "八二三四五六七八", "1234"]
                .map(|s| ("T".into(), s.into())),
        ));
        let text = "development dév αdev devβ _dev dev_ token=dev, dev.xy /x/ 1234567 01234  a八二三四五六七八b 1234 dev";
        let expected = "development dév αdev devβ _dev dev_ token=[secret:T], [secret:T].xy /[secret:T]/ [secret:T] 01234  a[secret:T]b [secret:T] [secret:T]";
        assert_eq!(r.redact(text), expected);
        assert!(!r.matches_bytes("αdev.devβ development".as_bytes()));
        assert!(r.matches_bytes(b"token=dev"));
        for (i, _) in text.char_indices() {
            assert_eq!(stream_all(&r, &[&text[..i], &text[i..]]), expected);
        }
        let mut stream = StreamingRedactor::new(Arc::new(SecretRedactor::from_raw_pairs([(
            "S".into(),
            "dev".into(),
        )])));
        assert_eq!(stream.push("dev"), "");
        assert!(!format!("{stream:?}").contains("dev"));
        assert_eq!(stream.push("elopment") + &stream.flush(), "development");
        assert_eq!(stream.push("dev") + &stream.flush(), "[secret:S]");
    }

    #[test]
    fn sensitive_fields_are_hidden_even_before_registration() {
        let mut v = serde_json::json!({"password":"x","env":{"DEPLOY_TOKEN":"development"},"name":"development"});
        SecretRedactor::empty().redact_json_value(&mut v);
        assert_eq!(
            v,
            serde_json::json!({"password":"[secret:internal]","env":{"DEPLOY_TOKEN":"[secret:internal]"},"name":"development"})
        );
    }
}
