//! Reading a child's output line by line without stopping at the first invalid UTF-8 byte.

use std::io::{self, BufRead};

/// The lines of `reader`, each decoded as UTF-8 with invalid bytes replaced by `U+FFFD`.
///
/// Use it instead of [`BufRead::lines`], which fails on a line that isn't valid UTF-8: callers
/// that stop at the first error (`map_while(Result::ok)`) then stop reading, and the child
/// either loses the rest of its output or dies of `SIGPIPE`. Here only an I/O error is an
/// error. Like `lines`, the `\n` or `\r\n` that ends a line is removed.
pub fn lossy_lines<R: BufRead>(reader: R) -> LossyLines<R> {
    LossyLines {
        reader,
        buf: Vec::new(),
    }
}

/// The iterator [`lossy_lines`] returns.
#[derive(Debug)]
pub struct LossyLines<R> {
    reader: R,
    buf: Vec<u8>,
}

impl<R: BufRead> Iterator for LossyLines<R> {
    type Item = io::Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        self.buf.clear();
        match self.reader.read_until(b'\n', &mut self.buf) {
            Ok(0) => None,
            Ok(_) => {
                if self.buf.last() == Some(&b'\n') {
                    self.buf.pop();
                    if self.buf.last() == Some(&b'\r') {
                        self.buf.pop();
                    }
                }
                Some(Ok(String::from_utf8_lossy(&self.buf).into_owned()))
            }
            Err(err) => Some(Err(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn invalid_bytes_are_replaced_and_reading_goes_on() {
        let lines: Vec<String> = lossy_lines(Cursor::new(b"one\ntw\xffo\r\n\nlast".to_vec()))
            .map(Result::unwrap)
            .collect();
        assert_eq!(lines, ["one", "tw\u{fffd}o", "", "last"]);
    }

    #[test]
    fn empty_input_has_no_lines() {
        assert_eq!(lossy_lines(Cursor::new(Vec::new())).count(), 0);
    }
}
