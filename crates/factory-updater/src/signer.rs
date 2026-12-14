//! Checking that an update is signed by Bruk's own developer before it replaces the app.
//!
//! nsh-updater runs `codesign --verify --deep --strict` on the new app before the swap, which any
//! valid signature passes, an ad-hoc one included, and an app replacing itself doesn't go through
//! Gatekeeper. So whoever held the key update manifests are signed with could ship any code to
//! every install. Bruk also requires the new app to satisfy the running app's own designated
//! requirement, which in a release names Bruk's identifier and the Developer ID team that signed
//! it, so that they'd need that team's certificate too.
//!
//! nsh-updater unpacks, checks and stages the new app in one call, leaving Bruk no point between
//! unpacking and swapping to look at it. So Bruk first unpacks the archive, already checked against
//! the signed manifest's SHA-256, into a folder of its own the way nsh-updater does, checks the app
//! there, and only then hands the same archive to nsh-updater.

use std::{
    fs,
    io::{Read as _, Seek as _},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

const CODESIGN: &str = "/usr/bin/codesign";

/// Checks that the app in `archive` satisfies the designated requirement of the signature of
/// `running_app`, the running `Bruk.app`.
pub(crate) fn check_update_signed_like(archive: &Path, running_app: &Path) -> Result<(), String> {
    let requirement = designated_requirement(running_app)?;
    check_update_satisfies(archive, &requirement)
}

/// Checks that the app in `archive` satisfies `requirement`. It's unpacked into a folder beside
/// the archive, removed again before this returns.
pub(crate) fn check_update_satisfies(archive: &Path, requirement: &str) -> Result<(), String> {
    let scratch = Scratch::beside(archive)?;
    unpack_tar_gz(archive, &scratch.0)
        .map_err(|err| format!("could not unpack it to check its signature: {err}"))?;
    let new_app = single_entry(&scratch.0)?;
    let output = Command::new(CODESIGN)
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(&new_app)
        .output()
        .map_err(|err| format!("could not check its signature: {err}"))?;
    if output.status.success() {
        super::identity::validate_candidate(&new_app)
    } else {
        Err(format!(
            "it isn't signed by the developer who signed this copy of Bruk ({})",
            codesign_error(&output, &new_app)
        ))
    }
}

/// The designated requirement of the signature of the app at `app`. A release's names its
/// identifier and the Developer ID team that signed it (`identifier "dev.frithuz.bruk" and anchor
/// apple generic and … and certificate leaf[subject.OU] = <team>`); an ad-hoc signature's names
/// its code directory hashes (`cdhash H"…"`), which codesign prints after `# ` since the
/// signature doesn't hold it.
pub(crate) fn designated_requirement(app: &Path) -> Result<String, String> {
    let output = Command::new(CODESIGN)
        .args(["--display", "-r-"])
        .arg(app)
        .output()
        .map_err(|err| format!("could not read this app's code signature: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not read this app's code signature ({})",
            codesign_error(&output, app)
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let line = line.trim_start_matches(['#', ' ']);
            line.strip_prefix("designated => ")
        })
        .map(str::trim)
        .filter(|requirement| !requirement.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "this app's code signature names no designated requirement".to_owned())
}

/// The last line codesign wrote to stderr, without the path it starts with.
fn codesign_error(output: &Output, path: &Path) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("codesign failed");
    let prefix = format!("{}: ", path.display());
    line.strip_prefix(&prefix).unwrap_or(line).to_owned()
}

/// A folder of its own beside an archive, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn beside(archive: &Path) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let parent = archive
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("check-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).map_err(|err| {
            format!(
                "could not make a folder to check its signature in ({}): {err}",
                dir.display()
            )
        })?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Unpacks a `.tar.gz` as nsh-updater's `Installation::stage` does, so the app checked here is
/// the one it puts in place: the same reader and settings, entries outside `into` left out,
/// AppleDouble files (`._<name>`) skipped, and directories last and deepest first, since a
/// directory's mode may not let files in. Bruk's releases are `.tar.gz`, so any other archive is
/// refused.
fn unpack_tar_gz(archive: &Path, into: &Path) -> std::io::Result<()> {
    let mut file = fs::File::open(archive)?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)?;
    file.rewind()?;
    if magic != [0x1f, 0x8b] {
        return Err(std::io::Error::other("it isn't a .tar.gz"));
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    tar.set_preserve_permissions(true);
    let mut directories = Vec::new();
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("._"))
        {
            continue;
        }
        if entry.header().entry_type().is_dir() {
            directories.push(entry);
        } else {
            entry.unpack_in(into)?;
        }
    }
    directories.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut directory in directories {
        directory.unpack_in(into)?;
    }
    Ok(())
}

/// The one folder the archive held, the app, as nsh-updater requires.
fn single_entry(dir: &Path) -> Result<PathBuf, String> {
    let mut entries = fs::read_dir(dir)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|err| format!("could not read what it unpacked to: {err}"))?;
    match (entries.pop(), entries.is_empty()) {
        (Some(entry), true) if entry.path().is_dir() => Ok(entry.path()),
        _ => Err("the archive must hold one folder, the app".to_owned()),
    }
}

/// Apps signed for the tests, and archives of them.
#[cfg(all(test, target_os = "macos"))]
pub(crate) mod test_apps {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use factory_types::Channel;

    /// The Developer ID requirement for `team`, as the release workflow checks it.
    pub(crate) fn developer_id_requirement(team: &str) -> String {
        format!(
            "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and \
             certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \
             \"{team}\""
        )
    }

    /// Sign a minimal native image carrying the same build marker as the real executable.
    fn image(channel: &str) -> &'static [u8] {
        use std::sync::OnceLock;
        static RELEASE: OnceLock<Vec<u8>> = OnceLock::new();
        static DEV: OnceLock<Vec<u8>> = OnceLock::new();
        let cached = if channel == "dev" { &DEV } else { &RELEASE };
        cached.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("main.c");
            let output = dir.path().join("Bruk");
            fs::write(
                &source,
                format!(
                    r#"
                #include <stdio.h>
                const char channel[] = "BRUK-CHANNEL:{channel}!";
                int main(void) {{ puts(channel); return 0; }}
            "#
                ),
            )
            .unwrap();
            assert!(
                std::process::Command::new("/usr/bin/cc")
                    .arg(source)
                    .arg("-o")
                    .arg(&output)
                    .status()
                    .unwrap()
                    .success()
            );
            fs::read(output).unwrap()
        })
    }

    /// A `Bruk.app` in `dir` laid out as `nsh package` makes it, holding `config` as its
    /// `nsh-updater.json`, and `build` in its Info.plist so that apps of different builds have
    /// different signatures. Signed ad hoc when `signed`.
    pub(crate) fn bruk_app(dir: &Path, config: &[u8], build: &str, signed: bool) -> PathBuf {
        app_with_channel(dir, config, build, signed, Channel::Release, "release")
    }

    pub(crate) fn app_with_channel(
        dir: &Path,
        config: &[u8],
        build: &str,
        signed: bool,
        identity: Channel,
        channel: &str,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let name = identity.name();
        let id = identity.identifier();
        let app = dir.join(format!("{name}.app"));
        let contents = app.join("Contents");
        let resources = contents.join("Resources").join("nsh");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::create_dir_all(resources.join("assets")).unwrap();
        let exe = contents.join("MacOS/Bruk");
        fs::write(&exe, image(channel)).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            contents.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Bruk</string>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleName</key><string>{name}</string>
<key>CFBundleDisplayName</key><string>{name}</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>{build}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        fs::write(
            resources.join("assets").join(nsh_updater::CONFIG_ASSET),
            config,
        )
        .unwrap();
        fs::write(
            resources.join("app.json"),
            serde_json::json!({"id":id, "name":name, "version":"0.1.0",
                               "window":{"restoreBounds":identity == Channel::Release}})
            .to_string(),
        )
        .unwrap();
        if signed {
            let output = std::process::Command::new(super::CODESIGN)
                .args(["--force", "--sign", "-", "--timestamp=none"])
                .arg(&app)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        app
    }

    /// A `.tar.gz` at `archive` holding the folder `root`, as the release workflow makes it.
    pub(crate) fn tar_gz(root: &Path, archive: &Path) -> PathBuf {
        let gz = flate2::write::GzEncoder::new(
            fs::File::create(archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(root.file_name().unwrap(), root).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        archive.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    #[cfg(target_os = "macos")]
    use super::test_apps::*;
    use super::*;

    /// What a check left beside the archive.
    fn left_beside(dir: &Path) -> Vec<String> {
        let mut left: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("check-"))
            .collect();
        left.sort();
        left
    }

    #[test]
    fn an_archive_must_be_a_tar_gz_holding_one_folder() {
        let tmp = TempDir::new().unwrap();
        let garbage = tmp.path().join("garbage.tar.gz");
        fs::write(&garbage, "not an archive").unwrap();
        let err = check_update_satisfies(&garbage, "anchor apple").unwrap_err();
        assert!(err.contains("isn't a .tar.gz"), "{err}");

        let build = tmp.path().join("build");
        fs::create_dir_all(build.join("One.app")).unwrap();
        fs::create_dir_all(build.join("Two.app")).unwrap();
        let two = tmp.path().join("two.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            fs::File::create(&two).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(".", &build).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        let err = check_update_satisfies(&two, "anchor apple").unwrap_err();
        assert_eq!(err, "the archive must hold one folder, the app");

        assert_eq!(left_beside(tmp.path()), Vec::<String>::new());
    }

    #[test]
    fn apple_double_files_are_left_out_as_nsh_updater_leaves_them() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("update.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(
                fs::File::create(&archive).unwrap(),
                flate2::Compression::fast(),
            );
            let mut tar = tar::Builder::new(gz);
            for (path, body) in [
                ("Bruk.app/Contents/Info.plist", "plist"),
                ("Bruk.app/Contents/._Info.plist", "xattrs"),
                ("._Bruk.app", "xattrs"),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                tar.append_data(&mut header, path, body.as_bytes()).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
        }

        let into = tmp.path().join("into");
        fs::create_dir(&into).unwrap();
        unpack_tar_gz(&archive, &into).unwrap();
        assert_eq!(single_entry(&into).unwrap(), into.join("Bruk.app"));
        let contents: Vec<_> = fs::read_dir(into.join("Bruk.app/Contents"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(contents, ["Info.plist"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_designated_requirement_comes_from_the_apps_signature() {
        let tmp = TempDir::new().unwrap();
        let signed = bruk_app(&tmp.path().join("signed"), b"{}", "1", true);
        let requirement = designated_requirement(&signed).unwrap();
        assert!(requirement.starts_with("cdhash H\""), "{requirement}");

        // A bundle with no signature of its own has none to name: nothing would satisfy it.
        let unsigned = tmp.path().join("Unsigned.app");
        fs::create_dir_all(unsigned.join("Contents/MacOS")).unwrap();
        fs::write(unsigned.join("Contents/MacOS/Unsigned"), "#!/bin/sh\n").unwrap();
        assert!(designated_requirement(&unsigned).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_ad_hoc_signed_update_does_not_satisfy_a_developer_id_team() {
        let tmp = TempDir::new().unwrap();
        let app = bruk_app(&tmp.path().join("build"), b"{}", "2", true);
        let archive = tar_gz(&app, &tmp.path().join("update.tar.gz"));

        let err =
            check_update_satisfies(&archive, &developer_id_requirement("ABCDE12345")).unwrap_err();
        assert!(
            err.starts_with("it isn't signed by the developer who signed this copy of Bruk"),
            "{err}"
        );
        assert_eq!(left_beside(tmp.path()), Vec::<String>::new());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn even_a_correctly_signed_dev_image_in_a_release_bundle_is_refused() {
        let tmp = TempDir::new().unwrap();
        let swapped = app_with_channel(
            tmp.path(),
            b"{}",
            "1",
            true,
            factory_types::Channel::Release,
            "dev",
        );
        let archive = tar_gz(&swapped, &tmp.path().join("update.tar.gz"));
        let err = check_update_signed_like(&archive, &swapped).unwrap_err();
        assert!(err.contains("Cannot install Bruk Dev"), "{err}");
        assert_eq!(left_beside(tmp.path()), Vec::<String>::new());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_update_must_be_signed_as_the_running_app_is() {
        let tmp = TempDir::new().unwrap();
        let running = bruk_app(&tmp.path().join("Applications"), b"{}", "1", true);

        // The same signature: the app as it was built and signed.
        let same = tar_gz(&running, &tmp.path().join("same.tar.gz"));
        check_update_signed_like(&same, &running).unwrap();

        // Signed by someone else (here ad hoc, as anyone can), or not at all.
        let other = bruk_app(&tmp.path().join("other"), b"{}", "2", true);
        let other = tar_gz(&other, &tmp.path().join("other.tar.gz"));
        let err = check_update_signed_like(&other, &running).unwrap_err();
        assert!(err.contains("isn't signed by the developer"), "{err}");

        let unsigned = bruk_app(&tmp.path().join("unsigned"), b"{}", "1", false);
        let unsigned = tar_gz(&unsigned, &tmp.path().join("unsigned.tar.gz"));
        assert!(check_update_signed_like(&unsigned, &running).is_err());

        assert_eq!(left_beside(tmp.path()), Vec::<String>::new());
    }
}
