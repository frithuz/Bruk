//! What Bruk ships that others made, and the licenses it's used under (BRUK-71):
//!
//! - the Atkinson Hyperlegible fonts, under the SIL Open Font License ([`FONTS`]);
//! - the Rust standard library, which every Rust program builds in ([`std_library`]);
//! - every Rust crate the app is built with, grouped by license, with each license's texts
//!   ([`crate_licenses`]);
//! - and what those crates embed from elsewhere under licenses of its own ([`embedded`]).
//!
//! The build script (`build/`) lists them, and checks they hold everything that has to ship while
//! it's in the app. The app shows them in Bruk › Licenses…, and the app's binary prints them all
//! as text when it's started as `<binary> license` ([`run_if_asked`]). The window's download
//! and `<binary> sbom` use the same embedded CycloneDX and SPDX documents ([`sbom`]).

use std::{
    ffi::OsString,
    fmt,
    io::{self, Write},
    path::Path,
};

/// What the build script generated.
mod generated {
    include!(concat!(env!("OUT_DIR"), "/notices.rs"));
}

/// The argument that has the app's binary print the notices instead of starting the app.
pub const SUBCOMMAND: &str = "license";
const SBOM_COMMAND: &str = "sbom";

/// The JSON formats available from the Licenses window and `sbom --format`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SbomFormat {
    #[default]
    CycloneDx,
    Spdx,
}

/// Both exports of the build's inventory are available together.
#[derive(Clone, Copy)]
pub struct Sbom {
    cyclonedx: &'static str,
    spdx: &'static str,
}

impl Sbom {
    /// The complete file, including its final newline.
    pub fn json(self, format: SbomFormat) -> &'static str {
        match format {
            SbomFormat::CycloneDx => self.cyclonedx,
            SbomFormat::Spdx => self.spdx,
        }
    }
}

/// A development build made without the inventory returns the reason instead.
pub fn sbom() -> Result<Sbom, &'static str> {
    generated::SBOM
}

/// The fonts Bruk bundles (`factory-fonts`) and their license, which has to ship with them.
#[derive(Debug)]
pub struct FontNotice {
    pub families: &'static [&'static str],
    pub license: &'static str,
    /// The license's full text, with the fonts' copyright and Reserved Font Names.
    pub text: &'static str,
}

impl FontNotice {
    /// The families, as one title: "Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono".
    pub fn title(&self) -> String {
        match self.families {
            [] => String::new(),
            [one] => (*one).to_owned(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    }
}

/// The Atkinson Hyperlegible Next and Mono fonts, from the license committed beside them.
pub static FONTS: FontNotice = FontNotice {
    families: &["Atkinson Hyperlegible Next", "Atkinson Hyperlegible Mono"],
    license: "SIL Open Font License 1.1",
    text: include_str!("../../factory-fonts/ATKINSON-LICENSE.txt"),
};

/// One license some of the crates are used under, with its texts: each crate's own copy, once for
/// all the crates whose copies are the same.
#[derive(Debug)]
pub struct LicenseGroup {
    /// Its SPDX identifier: `MIT`.
    pub id: &'static str,
    /// Its name: "MIT License".
    pub name: &'static str,
    /// How many crates use it.
    pub crates: usize,
    pub texts: &'static [LicenseText],
}

/// A license's text and the crates that use it under that text.
#[derive(Debug)]
pub struct LicenseText {
    /// By name, then version.
    pub used_by: &'static [Package],
    pub text: &'static str,
    /// Whether it's the license's standard text, for crates that don't include a copy of their own
    /// ([`STANDARD_TEXT_NOTE`]). The build fails on a crate that does but is listed with it.
    pub standard: bool,
}

/// Says a license's text is its standard one, under the crates it's listed for.
pub const STANDARD_TEXT_NOTE: &str =
    "The license's standard text, as these crates don't include a copy of their own.";

/// A notice, once for everything that ships the same text, with what it covers.
#[derive(Debug)]
pub struct Notice {
    /// `aho-corasick 1.1.4 (LICENSE-MIT)` for a crate's notice file, `Rust syntax` for a
    /// syntax definition's license.
    pub covers: &'static [&'static str],
    pub text: &'static str,
}

/// The title of the Rust standard library's notices.
pub const STD_TITLE: &str = "The Rust Standard Library";

/// The notices of the Rust standard library, which the toolchain the app is built with builds
/// into every Rust program: the `COPYRIGHT-library.html` it ships, as text.
#[derive(Debug)]
pub struct StdLibrary {
    /// As `rustc -V` gives it: `rustc 1.100.0 (67f5b7529 2026-11-26)`.
    pub toolchain: &'static str,
    /// The library's licenses and those of the files in its tree that others wrote.
    pub about: &'static str,
    /// How many crates the library is built from.
    pub crates: usize,
    /// Their notices, each once with every crate that ships it.
    pub notices: &'static [Notice],
}

/// Works a crate the app is built with embeds from elsewhere, each under a license of its own:
/// the syntax definitions and themes of two-face.
#[derive(Debug)]
pub struct Embedded {
    /// "Syntax definitions and themes".
    pub title: &'static str,
    /// The crate that embeds them.
    pub by: Package,
    /// What they are, and where they come from.
    pub about: &'static str,
    pub notices: &'static [Notice],
}

/// A crate, at one version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Package {
    pub name: &'static str,
    pub version: &'static str,
}

impl fmt::Display for Package {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.version)
    }
}

/// The licenses the app's crates are used under, those most crates use first. Empty in a build
/// made without the list ([`missing_crates`]).
pub fn crate_licenses() -> &'static [LicenseGroup] {
    generated::GROUPS
}

/// How many crates the app is built with that others made.
pub fn crate_count() -> usize {
    generated::CRATES
}

/// Why this build has no list of its crates, when it hasn't: it was made without cargo-about,
/// which only a development build can be.
pub fn missing_crates() -> Option<&'static str> {
    generated::MISSING
}

/// The Rust standard library's notices; why this build has none, when it hasn't, which only a
/// development build can be.
pub fn std_library() -> Result<&'static StdLibrary, &'static str> {
    generated::STD.as_ref().map_err(|reason| *reason)
}

/// What the crates the app is built with embed from elsewhere, for as long as the crates that
/// embed it are in the app. Empty in a build made without the list of crates.
pub fn embedded() -> &'static [Embedded] {
    generated::EMBEDDED
}

const RULE: &str = "==============================================================================";
const THIN_RULE: &str =
    "------------------------------------------------------------------------------";

/// Writes every notice as text, as `<binary> license` prints them: the fonts', the Rust standard
/// library's, the crates' by license, then those of what the crates embed.
pub fn write_notices(out: &mut impl Write) -> io::Result<()> {
    writeln!(
        out,
        "Bruk includes the fonts, Rust code and other works below, which others made. Each is used\n\
         under the license that follows it."
    )?;
    heading(out, &[&FONTS.title(), FONTS.license])?;
    writeln!(out, "{}", FONTS.text.trim_end())?;

    match std_library() {
        Ok(std) => {
            heading(
                out,
                &[STD_TITLE, &format!("Built into Bruk by {}", std.toolchain)],
            )?;
            writeln!(out, "{}", std.about)?;
            write_covered(out, std.notices)?;
        }
        Err(reason) => {
            heading(out, &[STD_TITLE])?;
            writeln!(
                out,
                "This build of Bruk was made without the Rust standard library's notices: {reason}"
            )?;
        }
    }

    if let Some(reason) = missing_crates() {
        writeln!(out)?;
        writeln!(
            out,
            "This build of Bruk was made without the list of its Rust crates and their licenses: {reason}"
        )?;
    }
    for group in crate_licenses() {
        let crates = match group.crates {
            1 => "1 crate".to_owned(),
            n => format!("{n} crates"),
        };
        heading(out, &[&format!("{} ({}): {crates}", group.name, group.id)])?;
        for (n, text) in group.texts.iter().enumerate() {
            if n > 0 {
                writeln!(out, "\n{THIN_RULE}\n")?;
            }
            let used_by: Vec<String> = text.used_by.iter().map(Package::to_string).collect();
            for line in wrap(&format!("Used by {}", used_by.join(", ")), RULE.len()) {
                writeln!(out, "{line}")?;
            }
            if text.standard {
                for line in wrap(&format!("({STANDARD_TEXT_NOTE})"), RULE.len()) {
                    writeln!(out, "{line}")?;
                }
            }
            writeln!(out)?;
            writeln!(out, "{}", text.text)?;
        }
    }

    for works in embedded() {
        heading(out, &[works.title, &format!("Embedded in {}", works.by)])?;
        writeln!(out, "{}", wrap(works.about, RULE.len()).join("\n"))?;
        write_covered(out, works.notices)?;
    }
    Ok(())
}

/// Each notice, under what it covers, after a rule.
fn write_covered(out: &mut impl Write, notices: &[Notice]) -> io::Result<()> {
    for notice in notices {
        writeln!(out, "\n{THIN_RULE}\n")?;
        for line in wrap(&format!("Covers {}", notice.covers.join(", ")), RULE.len()) {
            writeln!(out, "{line}")?;
        }
        writeln!(out)?;
        writeln!(out, "{}", notice.text)?;
    }
    Ok(())
}

fn heading(out: &mut impl Write, lines: &[&str]) -> io::Result<()> {
    writeln!(out, "\n{RULE}")?;
    for line in lines {
        writeln!(out, "{line}")?;
    }
    writeln!(out, "{RULE}\n")
}

/// `text`'s words in lines at most `width` long, but for a word longer than that.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Prints the notices or the SBOM on request and returns the exit code.
/// Other arguments return `None` so startup can continue. Every entry point of
/// the app calls it before anything else: `factory-desktop`'s `main`, and the native module
/// that the `main` nsh generates calls.
pub fn run_if_asked() -> Option<i32> {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    run(
        &program,
        args,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
}

fn run(
    program: &OsString,
    args: impl IntoIterator<Item = OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Option<i32> {
    let mut args = args.into_iter();
    let (command, description, what) = match args.next()?.to_str()? {
        SUBCOMMAND => (
            SUBCOMMAND,
            "Prints the licenses of the fonts, Rust code and other works Bruk is built with.",
            "the licenses",
        ),
        SBOM_COMMAND => (
            SBOM_COMMAND,
            "Prints Bruk's software bill of materials (SBOM) as CycloneDX 1.6 JSON (default) or SPDX 2.3 JSON.",
            "the SBOM",
        ),
        _ => return None,
    };
    let program = Path::new(program)
        .file_name()
        .map_or_else(|| "bruk".into(), |name| name.to_string_lossy());
    let rest: Vec<OsString> = args.collect();
    let format = match rest.as_slice() {
        [] => Some(SbomFormat::default()),
        [flag, value] if command == SBOM_COMMAND && flag == "--format" => match value.to_str() {
            Some("cyclonedx") => Some(SbomFormat::CycloneDx),
            Some("spdx") => Some(SbomFormat::Spdx),
            _ => None,
        },
        _ => None,
    };
    let Some(format) = format else {
        let options = if command == SBOM_COMMAND {
            " [--format cyclonedx|spdx]"
        } else {
            ""
        };
        let usage = format!("usage: {program} {command}{options}\n\n{description}");
        if rest.len() == 1 && (rest[0] == "-h" || rest[0] == "--help") {
            let _ = writeln!(out, "{usage}");
            return Some(0);
        }
        let _ = writeln!(err, "{usage}");
        return Some(2);
    };
    let mut buffered = io::BufWriter::new(out);
    let written = if command == SBOM_COMMAND {
        sbom()
            .map_err(io::Error::other)
            .and_then(|sbom| buffered.write_all(sbom.json(format).as_bytes()))
    } else {
        write_notices(&mut buffered)
    }
    .and_then(|()| buffered.flush());
    Some(match written {
        Ok(()) => 0,
        // Read only in part, as by `head`.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(err, "{program} {command}: couldn't print {what}: {error}");
            1
        }
    })
}

#[cfg(test)]
mod tests;
