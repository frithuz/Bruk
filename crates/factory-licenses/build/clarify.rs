//! License files the build script lists for crates itself, where cargo-about can't. They're read
//! from whatever version of each crate the app is built with, and named by path, so an update
//! needs nothing here unless it moves one.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

/// One license text a crate is listed under.
pub struct Entry {
    /// The license's SPDX id.
    pub license: String,
    /// The license's name: "MIT License".
    pub name: String,
    pub text: String,
    /// Whether it's from a file of the crate's, rather than the license's standard text.
    pub from_file: bool,
    pub krate: String,
    pub version: String,
}

/// License files of a crate's, by their paths in its package, each with the license it is.
pub struct Files {
    pub krate: &'static str,
    pub files: &'static [(&'static str, &'static str)],
}

/// Crates whose own license files cargo-about can't read alone, so that it lists them with the
/// license's standard text: their files instead, when it does. When it reads them itself (in a
/// later version, say), these go unused.
pub const CLARIFIED: &[Files] = &[
    // The SDK includes its licensing transition notice alongside the license.
    Files {
        krate: "rmcp",
        files: &[("LICENSE", "Apache-2.0")],
    },
    Files {
        krate: "rmcp-macros",
        files: &[("LICENSE", "Apache-2.0")],
    },
    // chrono's license file holds both of its licenses, after a notice with its copyright.
    Files {
        krate: "chrono",
        files: &[("LICENSE.txt", "MIT")],
    },
    // libm's license file has the MIT license, then the notices of musl, which much of it comes
    // from.
    Files {
        krate: "libm",
        files: &[("LICENSE.txt", "MIT")],
    },
    // curve25519-dalek's has the BSD license, then the notices of the code it adapts.
    Files {
        krate: "curve25519-dalek",
        files: &[("LICENSE", "BSD-3-Clause")],
    },
    // brotli-decompressor is under "BSD-3-Clause OR MIT" but ships only the BSD license, with
    // Dropbox's copyright: Bruk takes it under that one.
    Files {
        krate: "brotli-decompressor",
        files: &[("LICENSE", "BSD-3-Clause")],
    },
    // granit-parser's is a notice that names whose code it holds, and asks for the licenses it
    // points to as well.
    Files {
        krate: "granit-parser",
        files: &[
            ("LICENSE", "MIT"),
            (".licenses/ChenYuheng-MIT", "MIT"),
            (".licenses/Ethiraric-MIT", "MIT"),
        ],
    },
    // constant_time_eq is under "CC0-1.0 OR MIT-0 OR Apache-2.0"; its copy of the Apache license
    // leaves out the appendix, so cargo-about doesn't recognise it.
    Files {
        krate: "constant_time_eq",
        files: &[("LICENSE-APACHE", "Apache-2.0")],
    },
    // cargo-about can miss Microsoft's lowercase license-mit on case-sensitive filesystems.
    Files {
        krate: "windows-link",
        files: &[("license-mit", "MIT")],
    },
    Files {
        krate: "windows-sys",
        files: &[("license-mit", "MIT")],
    },
    Files {
        krate: "windows-targets",
        files: &[("license-mit", "MIT")],
    },
    Files {
        krate: "windows_aarch64_msvc",
        files: &[("license-mit", "MIT")],
    },
    // ring's are read by cargo-about's own workaround for it (about.toml), with the notices at the
    // top of its files; these stand in should that stop matching a later version.
    Files {
        krate: "ring",
        files: &[
            ("LICENSE", "ISC"),
            ("LICENSE-BoringSSL", "Apache-2.0"),
            ("LICENSE-other-bits", "ISC"),
            ("src/polyfill/once_cell/LICENSE-MIT", "MIT"),
        ],
    },
];

/// Code crates build in from elsewhere, under a license of its own in a file of the crate's:
/// listed with the crate for as long as it's on the list, and the build fails without it.
pub const BUNDLED: &[Files] = &[
    // onig_sys builds in Oniguruma, the C regular expression library syntect uses through
    // nsh-base.
    Files {
        krate: "onig_sys",
        files: &[("oniguruma/COPYING", "BSD-2-Clause")],
    },
];

/// Applies [`CLARIFIED`] and [`BUNDLED`] to `entries`, for the crates in `packages` (each by
/// name, version and package folder), reading their files with `read`. Gives what it only warns
/// about (a clarified file it couldn't read, when cargo-about's reading stands), then what it
/// couldn't do that the build needs.
pub fn apply(
    entries: &mut Vec<Entry>,
    packages: &[(String, String, PathBuf)],
    read: impl Fn(&Path) -> io::Result<String>,
) -> (Vec<String>, Vec<String>) {
    let names: BTreeMap<String, String> = entries
        .iter()
        .map(|entry| (entry.license.clone(), entry.name.clone()))
        .collect();
    let entry = |krate: &str, version: &str, (license, text): (&str, String)| Entry {
        name: names
            .get(license)
            .cloned()
            .unwrap_or_else(|| license.to_owned()),
        license: license.to_owned(),
        text,
        from_file: true,
        krate: krate.to_owned(),
        version: version.to_owned(),
    };
    let mut warnings = Vec::new();
    let mut problems = Vec::new();
    for (krate, version, dir) in packages {
        let of_crate = |entry: &Entry| entry.krate == *krate && entry.version == *version;
        if let Some(clarified) = CLARIFIED.iter().find(|files| files.krate == krate)
            && entries
                .iter()
                .any(|entry| of_crate(entry) && !entry.from_file)
        {
            match read_all(clarified, dir, &read) {
                Ok(texts) => {
                    entries.retain(|entry| !of_crate(entry));
                    entries.extend(texts.into_iter().map(|text| entry(krate, version, text)));
                }
                Err(err) => warnings.push(format!(
                    "{krate} {version}: {err}, so it's listed as cargo-about reads it"
                )),
            }
        }
        if let Some(bundled) = BUNDLED.iter().find(|files| files.krate == krate) {
            match read_all(bundled, dir, &read) {
                Ok(texts) => {
                    entries.extend(texts.into_iter().map(|text| entry(krate, version, text)));
                }
                Err(err) => problems.push(format!(
                    "{krate} {version} builds in code from elsewhere, whose license the list has \
                     to hold, but {err}: name the file it's in now in build/clarify.rs"
                )),
            }
        }
    }
    (warnings, problems)
}

/// The text of each of `files`, in the package in `dir`, with its license.
fn read_all(
    files: &Files,
    dir: &Path,
    read: &impl Fn(&Path) -> io::Result<String>,
) -> Result<Vec<(&'static str, String)>, String> {
    files
        .files
        .iter()
        .map(|&(path, license)| {
            read(&dir.join(path))
                .map(|text| (license, text))
                .map_err(|err| format!("its {path} couldn't be read ({err})"))
        })
        .collect()
}
