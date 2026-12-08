//! The Rust standard library's notices (BRUK-71), which every Rust program builds in: the
//! `COPYRIGHT-library.html` its toolchain ships in `share/doc/rust`, which the Rust project writes
//! for that. It has the library's own licenses, those of the files in its tree that others wrote,
//! and the notices of the crates it's built from, which [`parse`] keeps once for all the crates
//! that ship the same text.

use std::path::{Path, PathBuf};

use super::text::{Notice, add_notice, tidy};

const TITLE: &str = "Copyright notices for The Rust Standard Library";

pub struct StdNotice {
    /// The library's licenses and those of the files in its tree, as text.
    pub about: String,
    /// The crates' notices, each once with every crate that ships it: `aho-corasick 1.1.4
    /// (LICENSE-MIT)`.
    pub notices: Vec<Notice>,
    /// How many crates the library is built from.
    pub crates: usize,
}

/// Where the toolchain whose sysroot is `sysroot` keeps the notices.
pub fn path_in(sysroot: &Path) -> PathBuf {
    sysroot
        .join("share")
        .join("doc")
        .join("rust")
        .join("COPYRIGHT-library.html")
}

/// The notices in `html`, a `COPYRIGHT-library.html`; an error that says what it lacks when it
/// isn't one, or not one this reads.
pub fn parse(html: &str) -> Result<StdNotice, String> {
    if !html.contains(&format!("<h1>{TITLE}</h1>")) {
        return Err(format!("it has no \"{TITLE}\" heading"));
    }
    let start = html
        .find("<h2 id=\"short-version\">")
        .ok_or("it has no short version of the licenses")?;
    let crates_at = html[start..]
        .find("<h2 id=\"out-of-tree-dependencies\">")
        .map(|at| start + at)
        .ok_or("it has no notices of the crates the library is built from")?;
    let first_crate = html[crates_at..]
        .find("<h3>")
        .map_or(html.len(), |at| crates_at + at);

    let mut about = to_text(&html[start..first_crate]);
    let mut notices = Vec::new();
    let mut without_notice = Vec::new();
    let mut crates = 0;
    for section in html[first_crate..].split("<h3>").skip(1) {
        crates += 1;
        let name = crate_name(section);
        let found = notices_in(section);
        if found.is_empty() {
            let license = field(section, "License").unwrap_or_else(|| "no license given".into());
            without_notice.push(format!("- {name}: {license}"));
        }
        for (file, text) in found {
            add_notice(&mut notices, format!("{name} ({file})"), &text);
        }
    }
    if notices.is_empty() {
        return Err("it has no notices of the crates the library is built from".to_owned());
    }
    if !without_notice.is_empty() {
        about.push_str("\n\nThese crates come without a notice file of their own:\n");
        about.push_str(&without_notice.join("\n"));
    }
    Ok(StdNotice {
        about: tidy(&about),
        notices,
        crates,
    })
}

/// A crate's `name version`, from its link to crates.io, else from its heading.
fn crate_name(section: &str) -> String {
    const LINK: &str = "href=\"https://crates.io/crates/";
    if let Some(at) = section.find(LINK) {
        let rest = &section[at + LINK.len()..];
        if let Some(end) = rest.find('"') {
            return decode(&rest[..end]).replacen('/', " ", 1);
        }
    }
    let heading = section.split("</h3>").next().unwrap_or_default();
    to_text(heading)
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_owned()
}

/// What `<b>{name}:</b>` introduces in a crate's section, to the end of its paragraph.
fn field(section: &str, name: &str) -> Option<String> {
    let label = format!("<b>{name}:</b>");
    let rest = &section[section.find(&label)? + label.len()..];
    let end = rest.find("</p>").unwrap_or(rest.len());
    Some(to_text(&rest[..end]))
}

/// Each notice file in a crate's section, by name, with its text.
fn notices_in(section: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = section;
    while let Some(at) = rest.find("<summary>") {
        rest = &rest[at + "<summary>".len()..];
        let Some(end) = rest.find("</summary>") else {
            break;
        };
        let file = to_text(&rest[..end]);
        rest = &rest[end..];
        let Some(pre) = rest.find("<pre>") else {
            break;
        };
        rest = &rest[pre + "<pre>".len()..];
        let Some(end) = rest.find("</pre>") else {
            break;
        };
        found.push((file, decode(&rest[..end])));
        rest = &rest[end..];
    }
    found
}

/// The text of an HTML fragment: a line for each paragraph, list item and summary, a blank line
/// around headings and boxes, `<pre>` as it is, and the boxes the files' licenses nest in
/// indented.
fn to_text(html: &str) -> String {
    let mut text = TextWriter::default();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        text.write(&rest[..at]);
        let Some(len) = rest[at..].find('>') else {
            rest = &rest[at..];
            break;
        };
        let tag = &rest[at + 1..at + len];
        rest = &rest[at + len + 1..];
        let name = tag
            .split(|c: char| c.is_whitespace() || (c == '/' && !tag.starts_with('/')))
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.as_str() {
            "pre" => {
                text.line_break();
                text.pre = true;
            }
            "/pre" => {
                text.pre = false;
                text.line_break();
            }
            "div" => {
                text.block_break();
                text.depth += 1;
            }
            "/div" => {
                text.block_break();
                text.depth = text.depth.saturating_sub(1);
            }
            "h1" | "h2" | "h3" | "/h1" | "/h2" | "/h3" | "ul" | "/ul" => text.block_break(),
            "li" => {
                text.line_break();
                text.write("- ");
            }
            "p" | "/p" | "br" | "summary" | "/summary" | "/li" => text.line_break(),
            _ => {}
        }
    }
    text.write(rest);
    tidy(&text.out)
}

#[derive(Default)]
struct TextWriter {
    out: String,
    /// Whether space came since the last word, to write before the next one.
    space: bool,
    /// How many boxes deep it is.
    depth: usize,
    pre: bool,
}

impl TextWriter {
    fn write(&mut self, html: &str) {
        let text = decode(html);
        if self.pre {
            self.out.push_str(&text);
            return;
        }
        for c in text.chars() {
            if c.is_whitespace() {
                self.space = true;
                continue;
            }
            if self.out.is_empty() || self.out.ends_with('\n') {
                for _ in 1..self.depth {
                    self.out.push_str("  ");
                }
            } else if self.space {
                self.out.push(' ');
            }
            self.space = false;
            self.out.push(c);
        }
    }

    fn line_break(&mut self) {
        self.space = false;
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn block_break(&mut self) {
        self.line_break();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }
}

/// `html` with its character references (`&lt;`, `&#34;`, `&#x2014;`) as the characters.
fn decode(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let entity = &rest[1..end];
            let c = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .or_else(|| entity.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(Result::ok)
                    .and_then(char::from_u32),
            };
            c.map(|c| (c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
