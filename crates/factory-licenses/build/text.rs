//! Text the notices share: tidying a license's text, and notices that cover more than one thing.

/// `text` with Unix line ends, no space at the ends of its lines and no blank lines around it.
pub fn tidy(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let start = lines.iter().position(|line| !line.is_empty()).unwrap_or(0);
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(start, |end| end + 1);
    lines[start..end].join("\n")
}

/// A notice, once for everything that ships the same text, with what it covers.
pub struct Notice {
    pub covers: Vec<String>,
    pub text: String,
}

/// Adds `text` to `notices` as covering `cover`: to the notice with the same text (tidied) when
/// there's one, else as a new one at the end.
pub fn add_notice(notices: &mut Vec<Notice>, cover: String, text: &str) {
    let text = tidy(text);
    match notices.iter_mut().find(|notice| notice.text == text) {
        Some(notice) => notice.covers.push(cover),
        None => notices.push(Notice {
            covers: vec![cover],
            text,
        }),
    }
}
