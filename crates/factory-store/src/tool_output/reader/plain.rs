//! Terminal escape sequences may cross both chunk and page boundaries.
//! Keep independent state for interleaved output streams.
#[derive(Clone, Copy, Default)]
enum Escape {
    #[default]
    Text,
    Control,
    Sequence,
    ControlString,
    Terminator,
}

#[derive(Clone, Default)]
pub(super) struct Plain(Escape);

impl Plain {
    pub fn strip(&mut self, text: &str) -> String {
        use Escape::*;
        if matches!(self.0, Text) && !text.contains(['\x1b', '\u{9b}', '\u{9d}']) {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            self.0 = match (self.0, c) {
                (ControlString | Terminator, '\x07' | '\u{9c}') | (Terminator, '\\') => Text,
                (ControlString, '\x1b') => Terminator,
                (ControlString | Terminator, _) => ControlString,
                (_, '\x1b') => Control,
                (Control, '[') | (_, '\u{9b}') => Sequence,
                (Control, ']' | 'P' | 'X' | '^' | '_') | (_, '\u{9d}') => ControlString,
                (Control, ' '..='/') => Control,
                (Control, _) | (Sequence, '@'..='~') => Text,
                (Sequence, _) => Sequence,
                (Text, _) => {
                    out.push(c);
                    Text
                }
            }
        }
        out
    }
}
