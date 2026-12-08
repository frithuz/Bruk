//! The check that the notices hold each crate's own license, for as long as the crate is in the
//! app (BRUK-71): it looks only at the crates on the list, so it stops asking once one leaves. What
//! crates build in from elsewhere (`clarify.rs`), the Rust standard library's notices and what
//! crates embed (`embedded.rs`) are checked where they're read.

/// A crate on the list, as the checks see it.
pub struct Listed {
    pub name: String,
    pub version: String,
    /// The texts it's listed under.
    pub texts: Vec<ListedText>,
    /// The license files at the top of its package (`LICENSE-MIT`, `COPYING`…).
    pub license_files: Vec<String>,
}

pub struct ListedText {
    /// The license's SPDX id.
    pub license: String,
    /// Whether it's from a file of the crate's, rather than the license's standard text.
    pub from_file: bool,
}

/// What's missing from the notices of `crates`, each as a sentence that says how to fix it: a
/// crate listed with a license's standard text though it ships a license file of its own.
pub fn check(crates: &[Listed]) -> Vec<String> {
    let mut problems = Vec::new();
    for listed in crates
        .iter()
        .filter(|listed| !listed.license_files.is_empty())
    {
        for text in listed.texts.iter().filter(|text| !text.from_file) {
            problems.push(format!(
                "{} {} ships its own license ({}), but the list has the standard text of {}: \
                 name its license files in build/clarify.rs",
                listed.name,
                listed.version,
                listed.license_files.join(", "),
                text.license
            ));
        }
    }
    problems
}

/// Whether a file at the top of a crate's package is a license: `LICENSE`, `LICENSE-MIT`,
/// `LICENCE.txt`, `COPYING`, `UNLICENSE`.
pub fn is_license_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["license", "licence", "copying", "unlicense"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The clarifications cargo-about couldn't apply, from what it printed: one of its own workarounds
/// whose file a crate update changed, say. It only warns, and lists the crate as if it had none,
/// which [`check`] and `clarify.rs` then see to.
pub fn clarification_failures(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(strip_ansi)
        .filter(|line| {
            line.contains("clarification")
                && ["fail", "mismatch", "error", "unable", "not found"]
                    .iter()
                    .any(|word| line.contains(word))
        })
        .map(|line| match line.find("] ") {
            // After its time and level: `2026-12-08T17:01:05Z [WARN] failed to validate…`.
            Some(at) if line[..at].contains('[') => line[at + 2..].trim().to_owned(),
            _ => line.trim().to_owned(),
        })
        .collect()
}

/// `line` without its terminal colour codes.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}
