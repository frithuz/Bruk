use std::{collections::BTreeSet, ffi::OsString};

use super::*;

// The build script's own parts, which need nothing the build script has: its clarifications and
// checks, and its reading of the standard library's notices and of two-face's licenses.
#[path = "../build/clarify.rs"]
mod clarify;
#[path = "../build/embedded.rs"]
mod embedded;
#[path = "../build/guards.rs"]
mod guards;
#[path = "../build/std_notice.rs"]
#[allow(dead_code)]
mod std_notice;
#[path = "../build/text.rs"]
mod text;

/// The licenses a TOML file lists under `path` (`["licenses", "allow"]`).
fn listed_licenses(file: &str, path: &[&str]) -> BTreeSet<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(dir.join(file)).unwrap();
    let mut value: toml::Value = toml::from_str(&text).unwrap();
    for key in path {
        value = value
            .get(*key)
            .unwrap_or_else(|| panic!("{file} has no {key}"))
            .clone();
    }
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|license| license.as_str().unwrap().to_owned())
        .collect()
}

fn allowed() -> BTreeSet<String> {
    listed_licenses("about.toml", &["accepted"])
}

#[test]
fn the_notices_and_the_ci_check_allow_the_same_licenses() {
    assert_eq!(
        allowed(),
        listed_licenses("../../deny.toml", &["licenses", "allow"])
    );
}

#[test]
fn the_fonts_notice_is_their_license_with_its_copyright_and_reserved_names() {
    assert_eq!(
        FONTS.title(),
        "Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono"
    );
    assert!(
        FONTS
            .text
            .starts_with("Copyright 2020, Braille Institute of America, Inc.")
    );
    assert!(FONTS.text.contains("Reserved Font Names"), "{}", FONTS.text);
    assert!(FONTS.text.contains("SIL OPEN FONT LICENSE Version 1.1"));
}

#[test]
fn the_crates_are_grouped_by_an_allowed_license() {
    if let Some(reason) = missing_crates() {
        assert!(crate_licenses().is_empty());
        assert_eq!(crate_count(), 0);
        assert!(!reason.is_empty());
        return;
    }
    let allowed: BTreeSet<String> = allowed()
        .iter()
        .map(|license| license.split(" WITH ").next().unwrap().to_owned())
        .collect();
    let groups = crate_licenses();
    assert!(crate_count() > 0);
    let mut everyone = BTreeSet::new();
    for group in groups {
        assert!(allowed.contains(group.id), "{} isn't allowed", group.id);
        assert!(!group.name.is_empty());
        assert!(!group.texts.is_empty(), "{}", group.id);
        let mut crates = BTreeSet::new();
        for text in group.texts {
            assert!(!text.text.trim().is_empty(), "{}", group.id);
            assert_eq!(text.text, text.text.trim_matches('\n'));
            assert!(!text.used_by.is_empty(), "{}", group.id);
            assert!(
                text.used_by
                    .is_sorted_by_key(|package| (package.name, package.version))
            );
            crates.extend(text.used_by.iter().copied());
        }
        assert_eq!(group.crates, crates.len(), "{}", group.id);
        everyone.extend(crates);
    }
    assert_eq!(crate_count(), everyone.len());
    assert!(groups.is_sorted_by(|a, b| a.crates >= b.crates));

    let group_of = |name: &str| {
        groups
            .iter()
            .find(|group| {
                group
                    .texts
                    .iter()
                    .any(|text| text.used_by.iter().any(|package| package.name == name))
            })
            .map(|group| group.id)
    };
    // Bruk's own crates have no license to list.
    assert_eq!(group_of("factory-app"), None);
    // The Dev workflow launcher now ships the headless engine.
    assert_eq!(group_of("nsh-testing"), Some("Apache-2.0"));
}

#[test]
fn the_notices_as_text_hold_every_license_text() {
    let mut out = Vec::new();
    write_notices(&mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.starts_with("Bruk includes the fonts, Rust code and other works below"));
    assert!(out.contains(&format!(
        "{RULE}\nAtkinson Hyperlegible Next and Atkinson Hyperlegible Mono\nSIL Open Font License 1.1\n{RULE}\n\n"
    )));
    assert!(out.contains(FONTS.text.trim_end()));
    match std_library() {
        Ok(std) => {
            assert!(out.contains(&format!(
                "{RULE}\n{STD_TITLE}\nBuilt into Bruk by {}\n{RULE}\n\n{}\n",
                std.toolchain, std.about
            )));
            for notice in std.notices {
                assert!(out.contains(notice.text), "{:?}", notice.covers);
                assert!(out.contains(&format!("Covers {}", notice.covers[0])));
            }
        }
        Err(reason) => assert!(out.contains(reason), "{out}"),
    }
    match missing_crates() {
        Some(reason) => assert!(out.contains(reason), "{out}"),
        None => {
            for group in crate_licenses() {
                assert!(
                    out.contains(&format!("\n{}\n{} ({}): ", RULE, group.name, group.id)),
                    "{}",
                    group.id
                );
                for text in group.texts {
                    assert!(out.contains(text.text), "{}", group.id);
                    assert!(out.contains(&format!("Used by {}", text.used_by[0])));
                }
            }
        }
    }
    let standard = crate_licenses()
        .iter()
        .any(|group| group.texts.iter().any(|text| text.standard));
    let note = wrap(&format!("({STANDARD_TEXT_NOTE})"), RULE.len()).join("\n");
    assert_eq!(out.contains(&note), standard);
    for works in embedded() {
        assert!(out.contains(&format!(
            "{RULE}\n{}\nEmbedded in {}\n{RULE}\n",
            works.title, works.by
        )));
        for notice in works.notices {
            assert!(out.contains(notice.text), "{:?}", notice.covers);
        }
    }
    assert!(
        out.lines()
            .all(|line| line.len() <= RULE.len() || !line.starts_with("Used by"))
    );
}

/// Every text the crate `name` is listed under, when it's on the list.
fn texts_of(name: &str) -> Vec<&'static LicenseText> {
    crate_licenses()
        .iter()
        .flat_map(|group| group.texts)
        .filter(|text| text.used_by.iter().any(|package| package.name == name))
        .collect()
}

fn listed(name: &str) -> Option<Package> {
    crate_licenses()
        .iter()
        .flat_map(|group| group.texts)
        .flat_map(|text| text.used_by)
        .find(|package| package.name == name)
        .copied()
}

// These check the notices the build made against what has to hold whatever the versions of the
// crates and the toolchain: never their versions, names or words, so updating them alone fails no
// test.

#[test]
fn the_rust_standard_library_has_its_notices() {
    let std = match std_library() {
        Ok(std) => std,
        Err(reason) => {
            assert!(!reason.is_empty());
            return;
        }
    };
    assert!(std.toolchain.starts_with("rustc "), "{}", std.toolchain);
    assert!(!std.about.trim().is_empty());
    assert!(std.crates > 0);
    assert!(!std.notices.is_empty());
    let covers: usize = std.notices.iter().map(|notice| notice.covers.len()).sum();
    assert!(covers >= std.notices.len());
    // As text, without the HTML it's read from.
    for text in std::iter::once(std.about).chain(std.notices.iter().map(|notice| notice.text)) {
        for html in ["<p>", "</p>", "<pre>", "<div", "<h3>", "&lt;", "&#"] {
            assert!(!text.contains(html), "{html} in {text}");
        }
    }
    for notice in std.notices {
        assert!(!notice.covers.is_empty());
        assert!(!notice.text.trim().is_empty(), "{:?}", notice.covers);
    }
}

#[test]
fn code_crates_build_in_from_elsewhere_is_listed_with_its_license() {
    if missing_crates().is_some() {
        return;
    }
    for bundled in clarify::BUNDLED {
        if listed(bundled.krate).is_none() {
            continue;
        }
        for (path, license) in bundled.files {
            let group = crate_licenses().iter().find(|group| group.id == *license);
            assert!(
                group.is_some_and(|group| group.texts.iter().any(|text| {
                    !text.standard
                        && text
                            .used_by
                            .iter()
                            .any(|package| package.name == bundled.krate)
                })),
                "{} is listed without the {license} license in its {path}",
                bundled.krate
            );
        }
    }
}

#[test]
fn crates_with_license_files_cargo_about_cant_read_are_listed_with_theirs() {
    if missing_crates().is_some() {
        return;
    }
    for clarified in clarify::CLARIFIED {
        if listed(clarified.krate).is_some() {
            assert!(
                texts_of(clarified.krate).iter().all(|text| !text.standard),
                "{}",
                clarified.krate
            );
        }
    }
}

#[test]
fn the_clarified_crates_are_taken_under_licenses_bruk_allows() {
    let allowed = allowed();
    for files in clarify::CLARIFIED.iter().chain(clarify::BUNDLED) {
        assert!(!files.files.is_empty(), "{}", files.krate);
        for (path, license) in files.files {
            assert!(
                allowed.contains(*license),
                "{}'s {path}: {license}",
                files.krate
            );
        }
    }
}

#[test]
fn what_crates_embed_is_listed_while_they_are_in_the_app() {
    let mut expected = 0;
    for name in ["two-face", "tiktoken-rs"] {
        let Some(by) = listed(name) else { continue };
        expected += 1;
        let works = embedded()
            .iter()
            .find(|works| works.by == by)
            .unwrap_or_else(|| panic!("nothing says what {name} embeds"));
        assert!(works.about.contains(&by.to_string()));
        assert!(!works.notices.is_empty());
        for notice in works.notices {
            assert!(!notice.covers.is_empty());
            assert!(!notice.text.trim().is_empty(), "{:?}", notice.covers);
        }
    }
    assert_eq!(embedded().len(), expected);
}

#[test]
fn tiktokens_license_names_its_authors() {
    let dir = std::path::Path::new("unused");
    let (works, problems) = embedded::read([("tiktoken-rs", "1.2.3", dir)]);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(works.len(), 1);
    assert_eq!(works[0].by, ("tiktoken-rs".to_owned(), "1.2.3".to_owned()));
    assert_eq!(works[0].notices.len(), 1);
    assert!(
        works[0].notices[0]
            .text
            .contains("Copyright (c) 2022 OpenAI, Shantanu Jain")
    );
}

fn crate_with(name: &str, texts: &[(&str, bool)], files: &[&str]) -> guards::Listed {
    guards::Listed {
        name: name.to_owned(),
        version: "1.2.3".to_owned(),
        texts: texts
            .iter()
            .map(|&(license, from_file)| guards::ListedText {
                license: license.to_owned(),
                from_file,
            })
            .collect(),
        license_files: files.iter().map(|&file| file.to_owned()).collect(),
    }
}

#[test]
fn the_build_fails_on_the_standard_text_of_a_crate_with_its_own_license() {
    let standard = crate_with("some-crate", &[("MIT", false)], &["LICENSE.txt"]);
    let problems = guards::check(&[standard]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with(
            "some-crate 1.2.3 ships its own license (LICENSE.txt), but the list has the standard text of MIT"
        ),
        "{}",
        problems[0]
    );
    assert!(problems[0].contains("build/clarify.rs"));

    // One listed with its own file passes, and one without a file can only have the standard text.
    let own = crate_with("some-crate", &[("MIT", true)], &["LICENSE-MIT"]);
    let none = crate_with("other-crate", &[("MIT", false)], &[]);
    assert!(guards::check(&[own, none]).is_empty());
}

/// cargo-about's reading of a crate: its texts, each a license and whether it's from a file.
fn entries_of(krate: &str, texts: &[(&str, bool)]) -> Vec<clarify::Entry> {
    texts
        .iter()
        .map(|&(license, from_file)| clarify::Entry {
            license: license.to_owned(),
            name: format!("{license} License"),
            text: format!("cargo-about's {license} text"),
            from_file,
            krate: krate.to_owned(),
            version: "1.2.3".to_owned(),
        })
        .collect()
}

fn package(krate: &str) -> (String, String, std::path::PathBuf) {
    (
        krate.to_owned(),
        "1.2.3".to_owned(),
        format!("/pkg/{krate}").into(),
    )
}

/// Reads `files` (path, text), and fails on any other path.
fn reading(files: &[(&str, &str)]) -> impl Fn(&Path) -> io::Result<String> {
    let files: Vec<(String, String)> = files
        .iter()
        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
        .collect();
    move |path: &Path| {
        files
            .iter()
            .find(|(known, _)| Path::new(known) == path)
            .map(|(_, text)| text.clone())
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

fn summary(entries: &[clarify::Entry]) -> Vec<(String, String, bool)> {
    entries
        .iter()
        .map(|entry| (entry.license.clone(), entry.text.clone(), entry.from_file))
        .collect()
}

#[test]
fn a_clarified_crate_cargo_about_cant_read_is_listed_with_its_files_whatever_its_version() {
    // libm, which cargo-about lists with the standard text of MIT.
    let mut entries = entries_of("libm", &[("MIT", false)]);
    let (warnings, problems) = clarify::apply(
        &mut entries,
        &[package("libm")],
        reading(&[("/pkg/libm/LICENSE.txt", "libm's own MIT license")]),
    );
    assert!(
        warnings.is_empty() && problems.is_empty(),
        "{warnings:?} {problems:?}"
    );
    assert_eq!(
        summary(&entries),
        [("MIT".to_owned(), "libm's own MIT license".to_owned(), true)]
    );
    assert_eq!(entries[0].name, "MIT License");

    // A version cargo-about reads itself is left as it reads it.
    let mut entries = entries_of("libm", &[("MIT", true)]);
    let (warnings, problems) = clarify::apply(&mut entries, &[package("libm")], reading(&[]));
    assert!(warnings.is_empty() && problems.is_empty());
    assert_eq!(
        summary(&entries),
        [("MIT".to_owned(), "cargo-about's MIT text".to_owned(), true)]
    );

    // One that moved the file is left as cargo-about reads it too, with a warning; the check on
    // standard texts then decides whether that's a problem.
    let mut entries = entries_of("libm", &[("MIT", false)]);
    let (warnings, problems) = clarify::apply(&mut entries, &[package("libm")], reading(&[]));
    assert!(problems.is_empty());
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].starts_with("libm 1.2.3: its LICENSE.txt couldn't be read"),
        "{}",
        warnings[0]
    );
    assert_eq!(
        summary(&entries),
        [("MIT".to_owned(), "cargo-about's MIT text".to_owned(), false)]
    );
}

#[test]
fn windows_crates_use_the_mit_notice_they_ship() {
    for krate in [
        "windows-link",
        "windows-sys",
        "windows-targets",
        "windows_aarch64_msvc",
    ] {
        let mut entries = entries_of(krate, &[("MIT", false)]);
        let path = format!("/pkg/{krate}/license-mit");
        let (warnings, problems) = clarify::apply(
            &mut entries,
            &[package(krate)],
            reading(&[(&path, "Microsoft's MIT notice")]),
        );
        assert!(warnings.is_empty() && problems.is_empty(), "{krate}");
        assert_eq!(
            summary(&entries),
            [("MIT".to_owned(), "Microsoft's MIT notice".to_owned(), true)],
            "{krate}"
        );
    }
}

#[test]
fn built_in_code_is_listed_with_its_license_and_the_build_fails_without_it() {
    let mut entries = entries_of("onig_sys", &[("MIT", true)]);
    let (warnings, problems) = clarify::apply(
        &mut entries,
        &[package("onig_sys")],
        reading(&[("/pkg/onig_sys/oniguruma/COPYING", "Oniguruma's BSD license")]),
    );
    assert!(warnings.is_empty() && problems.is_empty());
    assert_eq!(
        summary(&entries),
        [
            ("MIT".to_owned(), "cargo-about's MIT text".to_owned(), true),
            (
                "BSD-2-Clause".to_owned(),
                "Oniguruma's BSD license".to_owned(),
                true
            ),
        ]
    );

    let mut entries = entries_of("onig_sys", &[("MIT", true)]);
    let (_, problems) = clarify::apply(&mut entries, &[package("onig_sys")], reading(&[]));
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].starts_with("onig_sys 1.2.3 builds in code from elsewhere"),
        "{}",
        problems[0]
    );

    // Once the app stops using it, it isn't asked for.
    let mut entries = entries_of("serde", &[("MIT", true)]);
    let (warnings, problems) = clarify::apply(&mut entries, &[package("serde")], reading(&[]));
    assert!(warnings.is_empty() && problems.is_empty());
    assert_eq!(entries.len(), 1);
}

#[test]
fn license_files_are_told_apart_from_other_files() {
    for name in [
        "LICENSE",
        "LICENSE-MIT",
        "license.md",
        "LICENCE.txt",
        "COPYING",
        "UNLICENSE",
    ] {
        assert!(guards::is_license_file(name), "{name}");
    }
    for name in [
        "README.md",
        "COPYRIGHT",
        "NOTICE",
        "Cargo.toml",
        "THIRD_PARTY",
    ] {
        assert!(!guards::is_license_file(name), "{name}");
    }
}

#[test]
fn clarifications_cargo_about_couldnt_apply_are_found_in_what_it_printed() {
    let stderr = "2026-12-08T17:01:05.971632Z [\u{1b}[33mWARN\u{1b}[0m] failed to validate all files \
                  specified in clarification for crate some-crate 1.2.3: checksum mismatch, expected 'abc'\u{1b}[0m\n\
                  2026-12-08T17:01:06Z [\u{1b}[33mWARN\u{1b}[0m] crate 'x' has no license\n";
    assert_eq!(
        guards::clarification_failures(stderr),
        [
            "failed to validate all files specified in clarification for crate some-crate 1.2.3: checksum mismatch, expected 'abc'"
        ]
    );
    assert!(guards::clarification_failures("").is_empty());
}

#[test]
fn two_faces_licenses_are_labelled_by_what_they_cover() {
    assert_eq!(
        embedded::label("syntaxes/01_Packages/Rust/LICENSE.txt"),
        "Rust syntax"
    );
    assert_eq!(
        embedded::label("syntaxes/02_Extra/vscode-wgsl/LICENSE"),
        "vscode-wgsl syntax"
    );
    assert_eq!(
        embedded::label("themes/Nord-sublime/LICENSE"),
        "Nord-sublime theme"
    );
    assert_eq!(embedded::label("elsewhere/LICENSE"), "elsewhere/LICENSE");
    assert_eq!(embedded::label("themes/LICENSE"), "themes/LICENSE");
}

/// A package folder for two-face whose licenses file holds `data`, zlib-compressed.
fn two_face_package(name: &str, data: &[u8]) -> std::path::PathBuf {
    use std::io::Write as _;
    let dir = std::env::temp_dir().join(format!("factory-licenses-{}-{name}", std::process::id()));
    let generated = dir.join("generated");
    std::fs::create_dir_all(&generated).unwrap();
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    std::fs::write(
        generated.join("acknowledgements_full.bin"),
        encoder.finish().unwrap(),
    )
    .unwrap();
    dir
}

/// Licenses as two-face keeps them: bincode's lists of (variant, text, path), syntaxes' then themes'.
fn acknowledgements(syntaxes: &[(&str, &str)], themes: &[(&str, &str)]) -> Vec<u8> {
    let mut data = Vec::new();
    for list in [syntaxes, themes] {
        data.extend((list.len() as u64).to_le_bytes());
        for (path, text) in list {
            data.extend(1u32.to_le_bytes());
            for part in [text, path] {
                data.extend((part.len() as u64).to_le_bytes());
                data.extend(part.as_bytes());
            }
        }
    }
    data
}

#[test]
fn two_faces_licenses_are_read_each_text_once() {
    let mit = "Copyright (c) 2014 Someone\r\n\r\nPermission is hereby granted";
    let data = acknowledgements(
        &[
            ("syntaxes/01_Packages/Rust/LICENSE.txt", mit),
            ("syntaxes/02_Extra/TOML/LICENSE", mit),
        ],
        &[("themes/zenburn/LICENSE", "Copyright (c) Zenburn")],
    );
    let dir = two_face_package("good", &data);
    let (works, problems) = embedded::read([("two-face", "1.2.3", dir.as_path())]);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(works.len(), 1);
    assert_eq!(works[0].by, ("two-face".to_owned(), "1.2.3".to_owned()));
    assert_eq!(works[0].title, "Syntax definitions and themes");
    assert!(
        works[0]
            .about
            .starts_with("two-face 1.2.3 embeds these syntax definitions and themes")
    );
    let notices: Vec<(&[String], &str)> = works[0]
        .notices
        .iter()
        .map(|notice| (notice.covers.as_slice(), notice.text.as_str()))
        .collect();
    assert_eq!(
        notices,
        [
            (
                &["Rust syntax".to_owned(), "TOML syntax".to_owned()][..],
                "Copyright (c) 2014 Someone\n\nPermission is hereby granted"
            ),
            (&["zenburn theme".to_owned()][..], "Copyright (c) Zenburn"),
        ]
    );
    // Other crates embed nothing it knows of.
    let (works, problems) = embedded::read([("serde", "1.0.0", dir.as_path())]);
    assert!(works.is_empty() && problems.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_faces_licenses_in_a_format_it_doesnt_know_fail_the_build() {
    let data = acknowledgements(&[("syntaxes/01_Packages/Rust/LICENSE.txt", "MIT")], &[]);
    for (name, data) in [
        ("short", data[..data.len() - 2].to_vec()),
        ("long", [data.as_slice(), &[0]].concat()),
        ("empty", acknowledgements(&[], &[])),
    ] {
        let dir = two_face_package(name, &data);
        let (works, problems) = embedded::read([("two-face", "1.2.3", dir.as_path())]);
        assert!(works.is_empty(), "{name}");
        assert_eq!(problems.len(), 1, "{name}");
        assert!(
            problems[0].starts_with("two-face 1.2.3 embeds syntax definitions and themes, but their licenses couldn't be read from it: "),
            "{name}: {}",
            problems[0]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    let missing = std::env::temp_dir().join("factory-licenses-no-such-package");
    let (_, problems) = embedded::read([("two-face", "1.2.3", missing.as_path())]);
    assert_eq!(problems.len(), 1);
}

/// A `COPYRIGHT-library.html` as the Rust project writes it, in short.
const STD_HTML: &str = r##"<!DOCTYPE html>
<html><head><title>Copyright notices for The Rust Standard Library</title></head>
<body>
<h1>Copyright notices for The Rust Standard Library</h1>
<h2>Table of Contents</h2>
<ul><li><a href="#short-version">Short version for non-lawyers</a></li></ul>
<h2 id="short-version">Short version for non-lawyers</h2>

The Rust Standard Library is dual-licensed under Apache 2.0 and MIT terms.

<h2 id="longer-version">Longer version</h2>
<p>Copyrights in the Rust Standard Library are retained by their contributors.</p>
<h2 id="in-tree-files">In-tree files</h2>
<div style="border:1px solid black; padding: 5px;">
    <p>
    <b>File/Directory:</b> <code>.</code>
    </p>
    <p><b>License:</b> Apache-2.0 OR MIT</p>
    <p><b>Exceptions:</b></p>
<div style="border:1px solid black; padding: 5px;">
    <p><b>File/Directory:</b> <code>library/core/src/unicode</code></p>
    <p><b>Copyright:</b> 1991-2024 Unicode, Inc</p>
</div>
</div>
<h2 id="out-of-tree-dependencies">Out-of-tree dependencies</h2>
<p>The following licenses cover the out-of-tree crates:</p>
    <h3>📦 adler2-2.0.1</h3>
    <p><b>URL:</b> <a href="https://crates.io/crates/adler2/2.0.1">https://crates.io/crates/adler2/2.0.1</a></p>
    <p><b>License:</b> 0BSD OR MIT OR Apache-2.0</p>
        <p><b>Notices:</b>
            <details>
                <summary><code>LICENSE-MIT</code></summary>
                <pre>
Copyright (c) 2018 Jonas Schievink &#60;jonasschievink@gmail.com&#62;

THE SOFTWARE IS PROVIDED &#34;AS IS&#34;
                </pre>
            </details>
        </p>
    <h3>📦 md-5-0.10.6</h3>
    <p><b>URL:</b> <a href="https://crates.io/crates/md-5/0.10.6">https://crates.io/crates/md-5/0.10.6</a></p>
    <p><b>License:</b> MIT</p>
            <details>
                <summary><code>LICENSE</code></summary>
                <pre>
Copyright (c) 2018 Jonas Schievink &#60;jonasschievink@gmail.com&#62;

THE SOFTWARE IS PROVIDED &#34;AS IS&#34;
                </pre>
            </details>
    <h3>📦 wasip1-1.0.0</h3>
    <p><b>URL:</b> <a href="https://crates.io/crates/wasip1/1.0.0">https://crates.io/crates/wasip1/1.0.0</a></p>
    <p><b>License:</b> Apache-2.0 OR MIT</p>
</body>
</html>"##;

#[test]
fn the_standard_librarys_notices_are_read_as_text_each_once() {
    let notice = std_notice::parse(STD_HTML).unwrap();
    assert_eq!(notice.crates, 3);
    assert_eq!(
        notice.about,
        "Short version for non-lawyers\n\n\
         The Rust Standard Library is dual-licensed under Apache 2.0 and MIT terms.\n\n\
         Longer version\n\n\
         Copyrights in the Rust Standard Library are retained by their contributors.\n\n\
         In-tree files\n\n\
         File/Directory: .\n\
         License: Apache-2.0 OR MIT\n\
         Exceptions:\n\n\
         \x20 File/Directory: library/core/src/unicode\n\
         \x20 Copyright: 1991-2024 Unicode, Inc\n\n\
         Out-of-tree dependencies\n\n\
         The following licenses cover the out-of-tree crates:\n\n\
         These crates come without a notice file of their own:\n\
         - wasip1 1.0.0: Apache-2.0 OR MIT"
    );
    // Two crates' copies of the same text, once, by their names from crates.io (`md-5`, though its
    // heading reads `md-5-0.10.6`).
    assert_eq!(notice.notices.len(), 1);
    assert_eq!(
        notice.notices[0].covers,
        ["adler2 2.0.1 (LICENSE-MIT)", "md-5 0.10.6 (LICENSE)"]
    );
    assert_eq!(
        notice.notices[0].text,
        "Copyright (c) 2018 Jonas Schievink <jonasschievink@gmail.com>\n\nTHE SOFTWARE IS PROVIDED \"AS IS\""
    );
}

#[test]
fn a_file_that_isnt_the_standard_librarys_notices_is_refused() {
    let err = std_notice::parse("<html><h1>Something else</h1></html>")
        .err()
        .unwrap();
    assert!(
        err.contains("Copyright notices for The Rust Standard Library"),
        "{err}"
    );
    let without_crates = STD_HTML.split("<h3>").next().unwrap();
    assert!(std_notice::parse(without_crates).is_err());
}

#[test]
fn wrap_breaks_between_words() {
    assert_eq!(
        wrap("Used by a 1.0, bb 2.0, ccc 3.0", 14),
        ["Used by a 1.0,", "bb 2.0, ccc", "3.0"]
    );
    assert_eq!(wrap("averyveryverylongword", 5), ["averyveryverylongword"]);
    assert!(wrap("", 10).is_empty());
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// What `run` gives for `args`, with what it printed to stdout and stderr.
fn run_with(args: &[&str]) -> (Option<i32>, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        &OsString::from("/Applications/Bruk.app/Contents/MacOS/Bruk"),
        os(args),
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn the_app_starts_unless_asked_for_the_licenses_or_sbom() {
    assert_eq!(run_with(&[]), (None, String::new(), String::new()));
    assert_eq!(
        run_with(&["--bruk-mcp-relay", "/tmp/bruk-1/1.sock"]),
        (None, String::new(), String::new())
    );
    assert_eq!(run_with(&["licenses"]).0, None);
}

#[test]
fn the_notices_and_sbom_match_the_build_target() {
    use std::env::consts::{ARCH, OS};

    if missing_crates().is_some() || std_library().is_err() {
        return;
    }
    let target = match (ARCH, OS) {
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("x86_64", "windows") => "x86_64-pc-windows-msvc",
        ("aarch64", "windows") => "aarch64-pc-windows-msvc",
        ("aarch64", "macos") => "aarch64-apple-darwin",
        _ => return,
    };
    let bom: serde_json::Value =
        serde_json::from_str(sbom().unwrap().json(SbomFormat::CycloneDx)).unwrap();
    let properties = bom["metadata"]["properties"].as_array().unwrap();
    assert!(
        properties
            .iter()
            .any(|p| p["name"] == "bruk:target" && p["value"] == target)
    );

    let components = bom["components"].as_array().unwrap();
    for (os, name) in [
        ("linux", "dbus-secret-service-keyring-store"),
        ("windows", "windows-native-keyring-store"),
        ("macos", "security-framework"),
    ] {
        assert_eq!(listed(name).is_some(), OS == os, "{name} in notices");
        assert_eq!(
            components.iter().any(|c| c["name"] == name),
            OS == os,
            "{name} in SBOM"
        );
    }
}

#[test]
fn sbom_prints_only_the_embedded_json_or_fails_on_stderr() {
    let cyclonedx = sbom().map(|documents| documents.cyclonedx);
    let spdx = sbom().map(|documents| documents.spdx);
    for (args, expected) in [
        (vec!["sbom"], cyclonedx),
        (vec!["sbom", "--format", "cyclonedx"], cyclonedx),
        (vec!["sbom", "--format", "spdx"], spdx),
    ] {
        let (code, out, err) = run_with(&args);
        match expected {
            Ok(json) => {
                assert_eq!(code, Some(0), "{err}");
                assert!(err.is_empty());
                assert_eq!(out, json);
                assert!(out.ends_with('\n'));
                assert!(!out.contains(env!("CARGO_MANIFEST_DIR")));
                assert!(!out.contains("file://"));
            }
            Err(reason) => {
                assert_eq!(code, Some(1));
                assert!(out.is_empty());
                assert!(err.contains(reason));
            }
        }
    }
}

#[test]
fn spdx_matches_the_schema_and_the_cyclonedx_inventory() {
    if missing_crates().is_some() || std_library().is_err() {
        return;
    }
    // The same Ajv installation as the protocol tests, with a local copy of the schema.
    let status = std::process::Command::new("node")
        .arg("tests/sbom.mjs")
        .arg(concat!(env!("OUT_DIR"), "/bruk.cdx.json"))
        .arg(concat!(env!("OUT_DIR"), "/bruk.spdx.json"))
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn cyclonedx_lists_the_app_crates_and_dependencies() {
    if missing_crates().is_some() || std_library().is_err() {
        return;
    }
    let bom: serde_json::Value =
        serde_json::from_str(sbom().unwrap().json(SbomFormat::CycloneDx)).unwrap();
    assert_eq!(bom["bomFormat"], "CycloneDX");
    assert_eq!(bom["specVersion"], "1.6");
    let app = &bom["metadata"]["component"];
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../nsh.json")).unwrap();
    assert_eq!(app["name"], config["name"]);
    assert_eq!(app["version"], config["version"]);
    assert_eq!(app["type"], "application");

    let components = bom["components"].as_array().unwrap();
    let root = app["bom-ref"].as_str().unwrap();
    let mut ids = BTreeSet::from([root]);
    let mut packages = BTreeSet::new();
    for component in components {
        let id = component["bom-ref"].as_str().unwrap();
        assert!(ids.insert(id), "repeated {id}");
        if let Some(purl) = component["purl"].as_str() {
            let name = component["name"].as_str().unwrap();
            let version = component["version"].as_str().unwrap();
            assert_eq!(
                purl,
                format!("pkg:cargo/{name}@{}", version.replace('+', "%2B"))
            );
            let hash = &component["hashes"][0];
            assert_eq!(hash["alg"], "SHA-256");
            assert_eq!(hash["content"].as_str().unwrap().len(), 64);
            assert!(packages.insert((name, version)));
            assert!(!component["licenses"].as_array().unwrap().is_empty());
        }
    }
    assert_eq!(packages.len(), crate_count());
    for krate in crate_licenses()
        .iter()
        .flat_map(|g| g.texts)
        .flat_map(|t| t.used_by)
    {
        assert!(packages.contains(&(krate.name, krate.version)), "{krate}");
    }
    for family in FONTS.families {
        assert!(components.iter().any(|c| c["name"] == *family));
    }
    let mut referenced = BTreeSet::from([root]);
    for edge in bom["dependencies"].as_array().unwrap() {
        let parent = edge["ref"].as_str().unwrap();
        assert!(ids.contains(parent));
        for child in edge["dependsOn"].as_array().unwrap() {
            let child = child.as_str().unwrap();
            assert_ne!(parent, child);
            referenced.insert(child);
        }
    }
    assert_eq!(ids, referenced);
}

#[test]
fn sbom_handles_help_invalid_arguments_and_closed_pipes() {
    let usage = "usage: Bruk sbom [--format cyclonedx|spdx]\n";
    for flag in ["-h", "--help"] {
        let (code, out, err) = run_with(&["sbom", flag]);
        assert_eq!(code, Some(0));
        assert!(out.starts_with(usage));
        assert!(out.contains("CycloneDX 1.6 JSON (default)"));
        assert!(out.contains("SPDX 2.3 JSON"));
        assert!(err.is_empty());
    }
    for args in [
        vec!["sbom", "extra"],
        vec!["sbom", "--format"],
        vec!["sbom", "--format", "other"],
        vec!["sbom", "--format", "spdx", "extra"],
        vec!["sbom", "--format", "spdx", "--format", "cyclonedx"],
    ] {
        let (code, out, err) = run_with(&args);
        assert_eq!(code, Some(2));
        assert!(out.is_empty());
        assert!(err.starts_with(usage));
    }
    if sbom().is_ok() {
        for format in ["cyclonedx", "spdx"] {
            let mut err = Vec::new();
            let code = run(
                &OsString::from("Bruk"),
                os(&["sbom", "--format", format]),
                &mut Failing(io::ErrorKind::BrokenPipe),
                &mut err,
            );
            assert_eq!(code, Some(0));
            assert!(err.is_empty());
        }
    }
}

#[test]
fn license_prints_the_notices() {
    let (code, out, err) = run_with(&["license"]);
    assert_eq!(code, Some(0));
    let mut expected = Vec::new();
    write_notices(&mut expected).unwrap();
    assert_eq!(out.as_bytes(), expected);
    assert_eq!(err, "");
}

#[test]
fn license_with_more_arguments_prints_its_usage() {
    let (code, out, err) = run_with(&["license", "--help"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("usage: Bruk license\n"), "{out}");
    assert_eq!(err, "");

    assert_eq!(run_with(&["license", "--format", "spdx"]).0, Some(2));
    let (code, out, err) = run_with(&["license", "serde"]);
    assert_eq!(code, Some(2));
    assert_eq!(out, "");
    assert!(err.starts_with("usage: Bruk license\n"), "{err}");
}

/// A writer that fails every write with `kind`.
struct Failing(io::ErrorKind);

impl Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(self.0.into())
    }
}

#[test]
fn license_read_only_in_part_still_succeeds() {
    let mut err = Vec::new();
    let code = run(
        &OsString::from("Bruk"),
        os(&["license"]),
        &mut Failing(io::ErrorKind::BrokenPipe),
        &mut err,
    );
    assert_eq!(code, Some(0));
    assert!(err.is_empty());
}

#[test]
fn license_that_cant_print_says_so() {
    let mut err = Vec::new();
    let code = run(
        &OsString::from("Bruk"),
        os(&["license"]),
        &mut Failing(io::ErrorKind::StorageFull),
        &mut err,
    );
    assert_eq!(code, Some(1));
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.starts_with("Bruk license: couldn't print the licenses: "),
        "{err}"
    );
}
