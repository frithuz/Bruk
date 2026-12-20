//! Generates the SBOM and notices of what Bruk ships that others made, which `src/lib.rs`
//! includes:
//!
//! - the Rust crates the app is built with, grouped by the license Bruk uses each under, with the
//!   license texts. cargo-about, which `pnpm install` installs, lists them from the crate the app
//!   is built from: `factory-desktop` under Cargo, or the crate nsh builds the app through, whose
//!   manifest `scripts/nsh.sh` names in [`APP_MANIFEST_ENV`] for `nsh run` and `nsh package`;
//! - the Rust standard library's notices, from the toolchain building it ([`std_notice`]);
//! - and the licenses of what crates on the list embed from elsewhere, while they're on it
//!   ([`embedded`]).
//!
//! Where cargo-about can't read a crate's license files, it lists them itself ([`clarify`]). Then
//! it checks that they hold everything that has to ship while it's in the app ([`guards`]). A
//! release build, and any build in CI, fails on anything missing; any other build (rust-analyzer's,
//! or a clone set up without pnpm) warns and goes without it, which the app and `bruk license` say.

mod clarify;
mod embedded;
mod guards;
mod sbom;
mod std_notice;
mod text;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;

use clarify::Entry;
use embedded::Embedded;
use guards::{Listed, ListedText};
use std_notice::StdNotice;
use text::{Notice, tidy};

/// Names the manifest of the crate the app is built from, when it isn't `factory-desktop`.
const APP_MANIFEST_ENV: &str = "BRUK_LICENSES_APP_MANIFEST";

fn main() {
    let crate_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets it"));
    let repo = crate_dir
        .parent()
        .and_then(Path::parent)
        .expect("the crate is in the workspace's crates folder")
        .to_path_buf();
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets it"));
    let target = env::var("TARGET").expect("Cargo sets TARGET");
    let manifest = env::var_os(APP_MANIFEST_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repo.join("crates")
                .join("factory-desktop")
                .join("Cargo.toml")
        });
    let tool = cargo_about(&repo);
    let toolchain = Toolchain::find();

    println!("cargo:rerun-if-changed=about.toml");
    println!("cargo:rerun-if-changed=build");
    println!("cargo:rerun-if-env-changed={APP_MANIFEST_ENV}");
    println!("cargo:rerun-if-env-changed=CI");
    // What the notices come from: the lockfiles, the manifest the app is built from, cargo-about
    // and its version (so a build made before `pnpm install` lists the crates once it's done),
    // and the toolchain's notices. Only paths that exist, as Cargo runs a script again on every
    // build while one it watches is missing.
    let watched = [
        repo.join("pnpm-lock.yaml"),
        repo.join("node_modules").join(".bin"),
        repo.join("nsh.json"),
        repo.join("Cargo.toml"),
        manifest.clone(),
    ]
    .into_iter()
    .chain(lockfile_of(&manifest))
    .chain(tool.clone())
    .chain(
        toolchain
            .as_ref()
            .ok()
            .map(|toolchain| toolchain.notice.clone()),
    );
    for path in watched.filter(|path| path.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    // A feature or dependency edge can change without changing the lockfile.
    for entry in fs::read_dir(repo.join("crates")).unwrap().flatten() {
        let path = entry.path().join("Cargo.toml");
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    let required = env::var("PROFILE").is_ok_and(|profile| profile == "release")
        || env::var("CI").is_ok_and(|ci| !ci.is_empty() && ci != "false");
    let mut warnings = Vec::new();
    let mut problems = Vec::new();

    let listing = tool
        .ok_or_else(|| "cargo-about isn't installed (`pnpm install` installs it)".to_owned())
        .and_then(|tool| {
            list(
                &tool,
                &repo,
                &crate_dir.join("about.toml"),
                &manifest,
                &target,
                &out_dir,
            )
        });
    let (crates, embedded) =
        match listing {
            Ok(listing) => {
                warnings.extend(listing.warnings);
                problems.extend(listing.problems);
                problems.extend(guards::check(&listing.crates));
                let (embedded, unread) =
                    embedded::read(listing.packages.iter().map(|(name, version, dir)| {
                        (name.as_str(), version.as_str(), dir.as_path())
                    }));
                problems.extend(unread);
                (Ok(listing.groups), embedded)
            }
            Err(err) => {
                problems.push(format!(
                    "couldn't list the crates Bruk is built with and their licenses: {err}"
                ));
                (Err(err), Vec::new())
            }
        };

    let std = toolchain.and_then(|toolchain| {
        fs::read_to_string(&toolchain.notice)
            .map_err(|err| err.to_string())
            .and_then(|html| std_notice::parse(&html))
            .map(|notice| (toolchain.version, notice))
            .map_err(|err| format!("{}: {err}", toolchain.notice.display()))
    });
    if let Err(err) = &std {
        problems.push(format!(
            "couldn't read the Rust standard library's notices: {err}"
        ));
    }

    let sbom = match (&crates, &std) {
        (Ok(groups), Ok((toolchain, _))) => {
            sbom::generate(&repo, &manifest, &target, groups, toolchain, &embedded)
        }
        _ => Err("the license inventory is unavailable".to_owned()),
    };
    if let Err(err) = &sbom {
        problems.push(format!("couldn't generate Bruk's SBOM: {err}"));
    }

    for warning in &warnings {
        println!(
            "cargo:warning={}",
            warning.lines().next().unwrap_or_default()
        );
    }
    if !problems.is_empty() {
        if required {
            panic!(
                "Bruk's notices or SBOM are incomplete:\n- {}",
                problems.join("\n- ")
            );
        }
        for problem in &problems {
            println!(
                "cargo:warning={}",
                problem.lines().next().unwrap_or_default()
            );
        }
    }
    let mut generated = code(&crates, &std, &embedded);
    generated.push_str("pub(crate) const SBOM: Result<super::Sbom, &str> = ");
    match sbom {
        Ok(documents) => {
            generated.push_str("Ok(super::Sbom {\n");
            for (field, file, json) in [
                ("cyclonedx", "bruk.cdx.json", documents.cyclonedx),
                ("spdx", "bruk.spdx.json", documents.spdx),
            ] {
                fs::write(out_dir.join(file), json).expect("OUT_DIR can be written");
                writeln!(
                    generated,
                    "    {field}: include_str!(concat!(env!(\"OUT_DIR\"), \"/{file}\")),"
                )
                .unwrap();
            }
            generated.push_str("});\n");
        }
        Err(reason) => writeln!(generated, "Err({reason:?});").unwrap(),
    }
    fs::write(out_dir.join("notices.rs"), generated).expect("OUT_DIR can be written");
}

/// The cargo-about pnpm installs, else one on `PATH`.
fn cargo_about(repo: &Path) -> Option<PathBuf> {
    // The tool runs on the host, even when generating notices for a different target.
    // On Windows use the executable directly. pnpm puts gh-release tools in .pnpm-tools.
    let binary = format!("cargo-about{}", env::consts::EXE_SUFFIX);
    let dir = if cfg!(windows) {
        ".pnpm-tools/cargo-about"
    } else {
        ".bin"
    };
    let installed = repo.join("node_modules").join(dir).join(&binary);
    if installed.is_file() {
        return Some(installed);
    }
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(&binary))
        .find(|path| path.is_file())
}

/// The lockfile of the workspace `manifest` is in: the first `Cargo.lock` from its folder up.
fn lockfile_of(manifest: &Path) -> Option<PathBuf> {
    manifest
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("Cargo.lock"))
        .find(|path| path.is_file())
}

/// The toolchain building this crate, which builds its standard library into the app.
struct Toolchain {
    /// As `rustc -V` gives it: `rustc 1.100.0 (67f5b7529 2026-11-26)`.
    version: String,
    /// Its standard library's notices.
    notice: PathBuf,
}

impl Toolchain {
    fn find() -> Result<Self, String> {
        let rustc = env::var_os("RUSTC").map_or_else(|| PathBuf::from("rustc"), PathBuf::from);
        let ask = |args: &[&str]| -> Result<String, String> {
            let output = Command::new(&rustc)
                .args(args)
                .output()
                .map_err(|err| format!("couldn't run {}: {err}", rustc.display()))?;
            if !output.status.success() {
                return Err(format!(
                    "{} {} failed ({})",
                    rustc.display(),
                    args.join(" "),
                    output.status
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        };
        let version = ask(&["-V"])?;
        let notice = std_notice::path_in(Path::new(&ask(&["--print", "sysroot"])?));
        if !notice.is_file() {
            return Err(format!("{version} has no {}", notice.display()));
        }
        Ok(Self { version, notice })
    }
}

/// What cargo-about writes (`--format json`), as far as the notices need it.
#[derive(Deserialize)]
struct About {
    licenses: Vec<AboutLicense>,
}

/// A license text and the crates that use it.
#[derive(Deserialize)]
struct AboutLicense {
    id: String,
    name: String,
    text: String,
    /// The file it's from; none for the license's standard text, for a crate without a copy.
    source_path: Option<String>,
    used_by: Vec<UsedBy>,
}

#[derive(Deserialize)]
struct UsedBy {
    #[serde(rename = "crate")]
    krate: AboutPackage,
}

#[derive(Deserialize)]
struct AboutPackage {
    name: String,
    version: String,
    /// None for a crate of the workspace's own, or one given by path.
    source: Option<String>,
    manifest_path: PathBuf,
}

/// What cargo-about lists, as the notices and their checks need it.
struct Listing {
    groups: Vec<Group>,
    crates: Vec<Listed>,
    /// Each crate's name, version and package folder.
    packages: Vec<(String, String, PathBuf)>,
    /// What's only worth a warning: what cargo-about couldn't do but the list makes up for.
    warnings: Vec<String>,
    /// What the build needs that couldn't be done.
    problems: Vec<String>,
}

/// One license and the texts it's used under, each with the crates that use it.
struct Group {
    id: String,
    name: String,
    texts: Vec<Text>,
}

struct Text {
    text: String,
    used_by: BTreeSet<(String, String)>,
    /// Whether it's the license's standard text, for crates that ship no copy of their own.
    standard: bool,
}

impl Group {
    fn crates(&self) -> BTreeSet<&(String, String)> {
        self.texts.iter().flat_map(|text| &text.used_by).collect()
    }
}

fn list(
    tool: &Path,
    repo: &Path,
    config: &Path,
    manifest: &Path,
    target: &str,
    out_dir: &Path,
) -> Result<Listing, String> {
    let json = out_dir.join("about.json");
    // From the repository, whose Cargo configuration takes the crates from those pnpm vendors.
    let output = Command::new(tool)
        .args([
            "generate",
            "--format",
            "json",
            "--frozen",
            "--fail",
            "--all-features",
            "--target",
            target,
        ])
        .arg("--config")
        .arg(config)
        .arg("--manifest-path")
        .arg(manifest)
        .arg("--output-file")
        .arg(&json)
        .current_dir(repo)
        .output()
        .map_err(|err| format!("couldn't run {}: {err}", tool.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let tail: Vec<&str> = stderr.lines().rev().take(30).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(format!(
            "cargo-about failed ({}) on {}:\n{}",
            output.status,
            manifest.display(),
            tail.join("\n")
        ));
    }
    let about: About = fs::read(&json)
        .map_err(|err| err.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|err| err.to_string()))
        .map_err(|err| format!("couldn't read what cargo-about wrote: {err}"))?;

    let (mut entries, packages) = entries(about);
    let mut warnings: Vec<String> = guards::clarification_failures(&stderr)
        .into_iter()
        .map(|failure| format!("cargo-about: {failure}"))
        .collect();
    let (unread, problems) =
        clarify::apply(&mut entries, &packages, |path| fs::read_to_string(path));
    warnings.extend(unread);
    Ok(Listing {
        groups: group(&entries),
        crates: listed(&entries, &packages),
        packages,
        warnings,
        problems,
    })
}

/// Each license text cargo-about lists for each crate others made; and each of those crates'
/// name, version and package folder.
fn entries(about: About) -> (Vec<Entry>, Vec<(String, String, PathBuf)>) {
    let mut entries = Vec::new();
    let mut packages = BTreeMap::new();
    for license in about.licenses {
        for used in license.used_by {
            let krate = used.krate;
            if krate.source.is_none() {
                continue;
            }
            let dir = krate
                .manifest_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            packages
                .entry((krate.name.clone(), krate.version.clone()))
                .or_insert(dir);
            entries.push(Entry {
                license: license.id.clone(),
                name: license.name.clone(),
                text: license.text.clone(),
                from_file: license.source_path.is_some(),
                krate: krate.name,
                version: krate.version,
            });
        }
    }
    let packages = packages
        .into_iter()
        .map(|((name, version), dir)| (name, version, dir))
        .collect();
    (entries, packages)
}

/// The licenses by id, each text once with every crate that uses it, the licenses that most
/// crates use first, and each license's texts by the first crate that uses them.
fn group(entries: &[Entry]) -> Vec<Group> {
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for entry in entries {
        let text = tidy(&entry.text);
        let used_by = (entry.krate.clone(), entry.version.clone());
        let group = groups.entry(&entry.license).or_insert_with(|| Group {
            id: entry.license.clone(),
            name: entry.name.clone(),
            texts: Vec::new(),
        });
        match group.texts.iter_mut().find(|known| known.text == text) {
            Some(known) => {
                known.used_by.insert(used_by);
                known.standard &= !entry.from_file;
            }
            None => group.texts.push(Text {
                text,
                used_by: BTreeSet::from([used_by]),
                standard: !entry.from_file,
            }),
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    for group in &mut groups {
        group
            .texts
            .sort_by(|a, b| a.used_by.first().cmp(&b.used_by.first()));
    }
    groups.sort_by(|a, b| {
        b.crates()
            .len()
            .cmp(&a.crates().len())
            .then_with(|| a.name.cmp(&b.name))
    });
    groups
}

/// Each crate in `packages` with the texts it's listed under and the license files it ships, for
/// the checks.
fn listed(entries: &[Entry], packages: &[(String, String, PathBuf)]) -> Vec<Listed> {
    packages
        .iter()
        .map(|(name, version, dir)| Listed {
            name: name.clone(),
            version: version.clone(),
            texts: entries
                .iter()
                .filter(|entry| entry.krate == *name && entry.version == *version)
                .map(|entry| ListedText {
                    license: entry.license.clone(),
                    from_file: entry.from_file,
                })
                .collect(),
            license_files: license_files(dir),
        })
        .collect()
}

/// The license files at the top of the package in `dir`, by name.
fn license_files(dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| guards::is_license_file(name))
        .collect();
    files.sort();
    files
}

/// The code `src/lib.rs` includes, in its `generated` module.
fn code(
    crates: &Result<Vec<Group>, String>,
    std: &Result<(String, StdNotice), String>,
    embedded: &[Embedded],
) -> String {
    let mut code = String::new();
    match crates {
        Ok(groups) => {
            let count = groups
                .iter()
                .flat_map(Group::crates)
                .collect::<BTreeSet<_>>()
                .len();
            writeln!(code, "pub(crate) const MISSING: Option<&str> = None;").unwrap();
            writeln!(code, "pub(crate) const CRATES: usize = {count};").unwrap();
            writeln!(
                code,
                "pub(crate) static GROUPS: &[super::LicenseGroup] = &["
            )
            .unwrap();
            for group in groups {
                writeln!(
                    code,
                    "    super::LicenseGroup {{ id: {:?}, name: {:?}, crates: {}, texts: &[",
                    group.id,
                    group.name,
                    group.crates().len()
                )
                .unwrap();
                for text in &group.texts {
                    write!(code, "        super::LicenseText {{ used_by: &[").unwrap();
                    for (name, version) in &text.used_by {
                        write!(
                            code,
                            "super::Package {{ name: {name:?}, version: {version:?} }}, "
                        )
                        .unwrap();
                    }
                    writeln!(
                        code,
                        "], text: {:?}, standard: {} }},",
                        text.text, text.standard
                    )
                    .unwrap();
                }
                writeln!(code, "    ] }},").unwrap();
            }
            writeln!(code, "];").unwrap();
        }
        Err(reason) => {
            writeln!(
                code,
                "pub(crate) const MISSING: Option<&str> = Some({reason:?});"
            )
            .unwrap();
            writeln!(code, "pub(crate) const CRATES: usize = 0;").unwrap();
            writeln!(
                code,
                "pub(crate) static GROUPS: &[super::LicenseGroup] = &[];"
            )
            .unwrap();
        }
    }
    match std {
        Ok((toolchain, notice)) => {
            write!(
                code,
                "pub(crate) static STD: Result<super::StdLibrary, &str> = Ok(super::StdLibrary {{ \
                 toolchain: {toolchain:?}, about: {:?}, crates: {}, notices: ",
                notice.about, notice.crates
            )
            .unwrap();
            notices_code(&mut code, &notice.notices);
            writeln!(code, " }});").unwrap();
        }
        Err(reason) => writeln!(
            code,
            "pub(crate) static STD: Result<super::StdLibrary, &str> = Err({reason:?});"
        )
        .unwrap(),
    }
    writeln!(code, "pub(crate) static EMBEDDED: &[super::Embedded] = &[").unwrap();
    for works in embedded {
        write!(
            code,
            "    super::Embedded {{ title: {:?}, by: super::Package {{ name: {:?}, version: {:?} }}, \
             about: {:?}, notices: ",
            works.title, works.by.0, works.by.1, works.about
        )
        .unwrap();
        notices_code(&mut code, &works.notices);
        writeln!(code, " }},").unwrap();
    }
    writeln!(code, "];").unwrap();
    code
}

fn notices_code(code: &mut String, notices: &[Notice]) {
    code.push_str("&[\n");
    for notice in notices {
        write!(code, "        super::Notice {{ covers: &[").unwrap();
        for cover in &notice.covers {
            write!(code, "{cover:?}, ").unwrap();
        }
        writeln!(code, "], text: {:?} }},", notice.text).unwrap();
    }
    code.push_str("    ]");
}
