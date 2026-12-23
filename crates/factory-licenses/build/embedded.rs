//! What crates on the list embed from elsewhere under licenses of its own, for as long as they're
//! on it (BRUK-71): the syntax definitions and themes of two-face, which nsh-base highlights code
//! with, and OpenAI's encoder and vocabularies in tiktoken-rs, which token estimates are made with.

use std::{fs, io::Read, path::Path};

use super::text::{Notice, add_notice};

pub struct Embedded {
    pub title: &'static str,
    /// The crate that embeds them, by name and version.
    pub by: (String, String),
    pub about: String,
    pub notices: Vec<Notice>,
}

/// tiktoken's own license, from https://github.com/openai/tiktoken. tiktoken-rs has a copy of its
/// encoder and of its vocabularies, and ships no license file.
const TIKTOKEN: &str = include_str!("tiktoken-LICENSE.txt");

/// The works the crates on the list embed, given by name, version and package folder; and, for
/// each crate whose works' licenses couldn't be read, why.
pub fn read<'a>(
    crates: impl IntoIterator<Item = (&'a str, &'a str, &'a Path)>,
) -> (Vec<Embedded>, Vec<String>) {
    let mut embedded = Vec::new();
    let mut problems = Vec::new();
    for (name, version, dir) in crates {
        if name == "tiktoken-rs" {
            let mut notices = Vec::new();
            add_notice(&mut notices, "tiktoken".to_owned(), TIKTOKEN);
            embedded.push(Embedded {
                title: "Token encoder and vocabularies",
                by: (name.to_owned(), version.to_owned()),
                about: format!(
                    "{name} {version} embeds the encoder and the vocabularies of OpenAI's tiktoken \
                     (https://github.com/openai/tiktoken), which Bruk estimates token counts with. \
                     They're used under the license that follows."
                ),
                notices,
            });
            continue;
        }
        if name != "two-face" {
            continue;
        }
        match two_face(dir) {
            Ok(notices) => embedded.push(Embedded {
                title: "Syntax definitions and themes",
                by: (name.to_owned(), version.to_owned()),
                about: format!(
                    "{name} {version} embeds these syntax definitions and themes, which Bruk \
                     highlights code with. Most of them come from the bat project \
                     (https://github.com/sharkdp/bat), as does the way they're gathered. Each is \
                     used under the license that follows it."
                ),
                notices,
            }),
            Err(err) => problems.push(format!(
                "two-face {version} embeds syntax definitions and themes, but their licenses \
                 couldn't be read from it: {err}"
            )),
        }
    }
    (embedded, problems)
}

/// The licenses two-face keeps of the syntax definitions and themes it embeds, in
/// `generated/acknowledgements_full.bin`, which `two_face::acknowledgement::listing()` reads: a
/// zlib stream of a bincode `Acknowledgements`, a list of `License`s for its syntaxes and one for
/// its themes, each a variant index, a text and a path. Read here rather than through two-face,
/// which as this script's dependency would keep two-face on the list once the app stopped using it.
fn two_face(dir: &Path) -> Result<Vec<Notice>, String> {
    let path = dir.join("generated").join("acknowledgements_full.bin");
    let compressed = fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(compressed.as_slice())
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    let mut reader = Reader {
        bytes: &bytes,
        at: 0,
    };
    let mut notices = Vec::new();
    // The syntaxes', then the themes'.
    for _ in 0..2 {
        let count = reader.u64()?;
        for _ in 0..count {
            let _license_type = reader.u32()?;
            let text = reader.string()?;
            let path = reader.string()?;
            if text.trim().is_empty() {
                return Err(format!("the license of {path} is empty"));
            }
            add_notice(&mut notices, label(&path), &text);
        }
    }
    if reader.at != bytes.len() {
        return Err(format!(
            "{} has {} bytes more than the format it's read in holds",
            path.display(),
            bytes.len() - reader.at
        ));
    }
    if notices.is_empty() {
        return Err(format!("{} holds no licenses", path.display()));
    }
    Ok(notices)
}

/// What a license's path in two-face says it covers: `Rust syntax` for
/// `syntaxes/01_Packages/Rust/LICENSE.txt`, `Nord-sublime theme` for `themes/Nord-sublime/LICENSE`.
pub fn label(path: &str) -> String {
    let mut parts = path.split('/');
    let kind = match parts.next() {
        Some("syntaxes") => "syntax",
        Some("themes") => "theme",
        _ => return path.to_owned(),
    };
    let numbered = |part: &str| {
        let bytes = part.as_bytes();
        bytes.len() > 3 && bytes[..2].iter().all(u8::is_ascii_digit) && bytes[2] == b'_'
    };
    match (parts.find(|part| !numbered(part)), parts.next()) {
        (Some(name), Some(_)) => format!("{name} {kind}"),
        _ => path.to_owned(),
    }
}

/// Reads bincode's fixed-width little-endian encoding.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| "it ends early".to_owned())?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn string(&mut self) -> Result<String, String> {
        let len = usize::try_from(self.u64()?).map_err(|_| "a text is too long".to_owned())?;
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| "a text isn't UTF-8".to_owned())
    }
}
