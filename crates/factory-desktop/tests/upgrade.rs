//! `Bruk upgrade`, run as people run it: the desktop executable inside a signed `Bruk.app`, against
//! a release server on this machine.
//!
//! Only a Release build updates itself, and a checkout builds Bruk Dev, so these are ignored here.
//! `bats scripts/check-upgrade.bats` runs them all in a Release copy of the checkout.
use std::{
    ffi::CString,
    fs,
    net::TcpListener,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{MetadataExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    time::Duration,
};

use factory_types::{Channel, ChildCommand, ChildOutput};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "upgrade/server.rs"]
mod server;
use server::{ARCHIVE, MANIFEST, Requests, SIGNATURE};

const SECRET_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const PUBLIC_KEY: &str = "iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w=";
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Runs a system tool the fixture needs, which has to succeed.
fn tool(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
}

/// What the release server answers with.
struct Release {
    manifest: Vec<u8>,
    signature: Vec<u8>,
    archive: Vec<u8>,
}

/// An installed Bruk, and the server its updates come from.
struct Fixture {
    temp: TempDir,
    /// The folder `Bruk.app` is installed in.
    folder: PathBuf,
    /// The installed `Contents`, which an update replaces.
    contents: u64,
    listener: TcpListener,
}

impl Fixture {
    fn new(version: &str) -> Self {
        Self::in_folder(version, "Applications")
    }

    fn in_folder(version: &str, folder: &str) -> Self {
        assert_eq!(
            Channel::current(),
            Channel::Release,
            "run these through scripts/check-upgrade.bats, which builds Release"
        );
        let temp = tempfile::tempdir().unwrap();
        // The executable knows itself by its real path, so /var has to be /private/var.
        let folder = temp.path().canonicalize().unwrap().join(folder);
        let mut fixture = Self {
            temp,
            folder,
            contents: 0,
            listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        };
        let desktop = Path::new(env!("CARGO_BIN_EXE_factory-desktop"));
        let app = fixture.bundle(
            &fixture.folder,
            version,
            desktop,
            Channel::Release.identifier(),
        );
        fixture.contents = inode(&app.join("Contents"));
        fixture
    }

    fn root(&self) -> PathBuf {
        self.temp.path().canonicalize().unwrap()
    }

    fn app(&self) -> PathBuf {
        self.folder.join("Bruk.app")
    }

    fn exe(&self) -> PathBuf {
        self.app().join("Contents/MacOS/Bruk")
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    /// The new app leaves this behind if anything starts it.
    fn launched(&self) -> PathBuf {
        self.root().join("launched")
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.listener.local_addr().unwrap())
    }

    /// A `Bruk.app` laid out as `nsh package` makes it. Its signature asks an update to have
    /// Bruk's identifier, as a release's does, so that a newer build signed ad hoc satisfies it.
    fn bundle(&self, folder: &Path, version: &str, exe: &Path, signed_as: &str) -> PathBuf {
        let (name, id) = (Channel::Release.name(), Channel::Release.identifier());
        let app = folder.join("Bruk.app");
        let contents = app.join("Contents");
        let resources = contents.join("Resources/nsh");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::create_dir_all(resources.join("assets")).unwrap();
        let image = contents.join("MacOS/Bruk");
        fs::copy(exe, &image).unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let plist = contents.join("Info.plist");
        let info = json!({
            "CFBundleExecutable": "Bruk",
            "CFBundleIdentifier": id,
            "CFBundleName": name,
            "CFBundleDisplayName": name,
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": "1",
        });
        fs::write(&plist, info.to_string()).unwrap();
        tool(
            Command::new("/usr/bin/plutil")
                .args(["-convert", "xml1"])
                .arg(&plist),
        );
        let identity = json!({
            "id": id, "name": name, "version": version, "window": {"restoreBounds": true},
        });
        fs::write(resources.join("app.json"), identity.to_string()).unwrap();
        let updater = json!({
            "id": id, "name": name, "version": version,
            "url": self.url(MANIFEST), "publicKey": PUBLIC_KEY,
        });
        fs::write(
            resources.join("assets/nsh-updater.json"),
            updater.to_string(),
        )
        .unwrap();
        tool(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--timestamp=none"])
                .args(["--identifier", signed_as])
                .arg(format!("-r=designated => identifier \"{signed_as}\""))
                .arg(&app),
        );
        app
    }

    /// A signed release of `version`.
    fn release(&self, version: &str) -> Release {
        self.release_signed_as(version, Channel::Release.identifier())
    }

    fn release_signed_as(&self, version: &str, signed_as: &str) -> Release {
        let build = self.root().join("build");
        fs::create_dir(&build).unwrap();
        // Carries a Release build's marker, as an update has to, and only says it was started.
        let source = build.join("main.c");
        fs::write(
            &source,
            format!(
                "#include <stdio.h>\n\
                 const char channel[] = \"BRUK-CHANNEL:release!\";\n\
                 int main(void) {{ fclose(fopen({:?}, \"w\")); puts(channel); return 0; }}\n",
                self.launched()
            ),
        )
        .unwrap();
        let exe = build.join("main");
        tool(Command::new("/usr/bin/cc").arg(&source).arg("-o").arg(&exe));
        self.bundle(&build, version, &exe, signed_as);
        let archive = build.join("update.tar.gz");
        tool(
            Command::new("/usr/bin/tar")
                .env("COPYFILE_DISABLE", "1")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&build)
                .arg("Bruk.app"),
        );
        let archive = fs::read(archive).unwrap();
        let mut release = Release {
            manifest: Vec::new(),
            signature: Vec::new(),
            archive,
        };
        self.describe(&mut release, version, |_| {});
        release
    }

    /// Writes and signs the manifest of `release`, with `edit` made to its entry for this Mac.
    fn describe(&self, release: &mut Release, version: &str, edit: impl FnOnce(&mut Value)) {
        let mut asset = json!({
            "url": self.url(ARCHIVE),
            "sha256": nsh_updater::sha256(&release.archive),
            "size": release.archive.len(),
        });
        edit(&mut asset);
        let manifest = json!({
            "id": Channel::Release.identifier(),
            "version": version,
            "platforms": {nsh_updater::platform(): asset},
        });
        release.manifest = manifest.to_string().into_bytes();
        release.signature = nsh_updater::sign(SECRET_KEY, &release.manifest)
            .unwrap()
            .into_bytes();
    }

    fn serve(&self, release: Release) -> Requests {
        self.serve_and(release, || {})
    }

    /// Serves `release`, calling `on_archive` once its archive is asked for and before it's sent.
    fn serve_and(&self, release: Release, on_archive: impl Fn() + Send + 'static) -> Requests {
        server::serve(self.listener.try_clone().unwrap(), move |path| match path {
            MANIFEST => Some(release.manifest.clone()),
            SIGNATURE => Some(release.signature.clone()),
            ARCHIVE => {
                on_archive();
                Some(release.archive.clone())
            }
            _ => None,
        })
    }

    fn command(&self, args: &[&str]) -> ChildCommand {
        ChildCommand::new(self.exe())
            .args(args.iter().copied())
            .env_clear()
            .env("PATH", PATH)
            .env("HOME", self.home())
            .env("CFFIXED_USER_HOME", self.home())
            .current_dir(self.root())
            .timeout(Duration::from_secs(60))
    }

    fn upgrade(&self) -> ChildOutput {
        self.command(&["upgrade"]).run().unwrap()
    }

    fn version(&self) -> String {
        let app = fs::read(self.app().join("Contents/Resources/nsh/app.json")).unwrap();
        let app: Value = serde_json::from_slice(&app).unwrap();
        app["version"].as_str().unwrap().to_owned()
    }

    /// The installed app is the one from before, with nothing left beside it, and still starts.
    fn assert_untouched(&self, version: &str) {
        assert_eq!(self.version(), version);
        assert_eq!(inode(&self.app().join("Contents")), self.contents);
        self.assert_signed_and_alone();
        let help = self.command(&["sbom", "--help"]).run().unwrap();
        assert!(
            help.success(),
            "Bruk no longer starts: {}",
            help.stderr_text()
        );
        assert!(!self.launched().exists(), "started the new app");
    }

    fn assert_signed_and_alone(&self) {
        tool(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(self.app()),
        );
        assert_eq!(names(&self.folder), ["Bruk.app"]);
    }

    /// Bruk made no profile, folder or settings: at most it kept a download in its cache.
    fn assert_no_profile(&self) {
        for (dir, only) in [
            (self.home(), "Library"),
            (self.home().join("Library"), "Caches"),
        ] {
            if dir.exists() {
                assert_eq!(names(&dir), [only], "in {}", dir.display());
            }
        }
    }

    /// The upgrade failed, said why in Terminal in words that include one of `reasons`, and left
    /// the installed app usable.
    fn assert_refused(&self, output: &ChildOutput, version: &str, reasons: &[&str]) {
        assert_refused(output, reasons);
        self.assert_untouched(version);
        self.assert_no_profile();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // So that the temporary folder can be removed after a test made this read-only.
        let _ = fs::set_permissions(&self.folder, fs::Permissions::from_mode(0o755));
    }
}

fn assert_refused(output: &ChildOutput, reasons: &[&str]) {
    let stderr = output.stderr_text();
    let code = output.status.code();
    assert!(
        code.is_some_and(|code| code != 0),
        "expected a nonzero exit, got {}: {}{stderr}",
        output.status,
        output.stdout_text()
    );
    let said = stderr.to_lowercase();
    assert!(
        reasons.iter().any(|reason| said.contains(reason)),
        "expected one of {reasons:?} in Terminal, got: {stderr}"
    );
}

/// Asks to quit Bruk, or to update in the app instead.
fn assert_asks_to_quit(output: &ChildOutput) {
    assert_refused(output, &["quit"]);
    assert_refused(output, &["update in the app", "update from the app"]);
}

fn assert_succeeded(output: &ChildOutput, says: &str) {
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr_text());
    let stdout = output.stdout_text();
    assert!(
        stdout.contains(says),
        "expected {says} in Terminal, got: {stdout}"
    );
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Bruk's own executable started as the app, held before its first instruction. To the system it's
/// the process an open Bruk is, with that executable and those arguments, first-run setup
/// included, but it opens no window on the screen of whoever runs the tests.
struct OpenBruk(libc::pid_t);

impl OpenBruk {
    fn start(exe: &Path, args: &[&str]) -> Self {
        let exe = CString::new(exe.as_os_str().as_bytes()).unwrap();
        let args: Vec<_> = args.iter().map(|arg| CString::new(*arg).unwrap()).collect();
        let mut argv = vec![exe.as_ptr().cast_mut()];
        argv.extend(args.iter().map(|arg| arg.as_ptr().cast_mut()));
        argv.push(ptr::null_mut());
        let envp = [ptr::null_mut()];
        let mut pid = 0;
        let mut attr = ptr::null_mut();
        // SAFETY: `attr` is initialized before it's used and destroyed once, and `argv` and `envp`
        // are null-terminated arrays of strings that outlive the call.
        let error = unsafe {
            assert_eq!(libc::posix_spawnattr_init(&mut attr), 0);
            let flags = libc::POSIX_SPAWN_START_SUSPENDED as libc::c_short;
            assert_eq!(libc::posix_spawnattr_setflags(&mut attr, flags), 0);
            let error = libc::posix_spawn(
                &mut pid,
                exe.as_ptr(),
                ptr::null(),
                &attr,
                argv.as_ptr(),
                envp.as_ptr(),
            );
            libc::posix_spawnattr_destroy(&mut attr);
            error
        };
        assert_eq!(error, 0, "{}", std::io::Error::from_raw_os_error(error));
        Self(pid)
    }
}

impl Drop for OpenBruk {
    fn drop(&mut self) {
        // SAFETY: the pid is this process's own child, which nothing else reaps.
        unsafe {
            libc::kill(self.0, libc::SIGKILL);
            libc::waitpid(self.0, ptr::null_mut(), 0);
        }
    }
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_newer_release_is_installed_and_reported_without_starting_bruk() {
    let bruk = Fixture::new("0.1.0");
    let requests = bruk.serve(bruk.release("0.2.0"));

    let output = bruk.upgrade();

    assert_succeeded(&output, "0.2.0");
    assert_eq!(requests.seen(), [MANIFEST, SIGNATURE, ARCHIVE]);
    assert_eq!(bruk.version(), "0.2.0");
    bruk.assert_signed_and_alone();
    bruk.assert_no_profile();
    // A restart waits for this process to exit first, so give one the time to show.
    #[allow(
        clippy::disallowed_methods,
        reason = "nothing announces an app that isn't started"
    )]
    std::thread::sleep(Duration::from_secs(1));
    assert!(!bruk.launched().exists(), "started the new app");
    // What was installed is the release's app, and it runs.
    let new = bruk.command(&[]).run().unwrap();
    assert_eq!(new.stdout_text(), "BRUK-CHANNEL:release!\n");
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn an_up_to_date_bruk_reports_its_version_without_downloading_an_archive() {
    for latest in ["0.2.0", "0.1.0"] {
        let bruk = Fixture::new("0.2.0");
        let requests = bruk.serve(bruk.release(latest));

        let output = bruk.upgrade();

        assert_succeeded(&output, "0.2.0");
        assert_eq!(requests.seen(), [MANIFEST, SIGNATURE], "latest {latest}");
        bruk.assert_untouched("0.2.0");
        bruk.assert_no_profile();
    }
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn an_upgrade_leaves_an_existing_bruk_folder_alone() {
    let bruk = Fixture::new("0.1.0");
    let _requests = bruk.serve(bruk.release("0.2.0"));
    let data = bruk.root().join("Data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("notes.txt"), "mine").unwrap();

    let output = bruk
        .command(&["upgrade"])
        .env("BRUK_HOME", &data)
        .run()
        .unwrap();

    assert_succeeded(&output, "0.2.0");
    // Opening a profile would have locked the folder and made its subfolders.
    assert_eq!(names(&data), ["notes.txt"]);
    assert_eq!(fs::read(data.join("notes.txt")).unwrap(), b"mine");
    bruk.assert_no_profile();
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn an_open_bruk_is_asked_to_quit_before_anything_is_downloaded() {
    let bruk = Fixture::new("0.1.0");
    let requests = bruk.serve(bruk.release("0.2.0"));
    // As Finder opens it, with and without the arguments the app takes from it.
    for args in [
        &[][..],
        &["-psn_0_12345"],
        &["-AppleLanguages", "(en)"],
        &["--fps"],
    ] {
        let open = OpenBruk::start(&bruk.exe(), args);

        let output = bruk.upgrade();

        assert_asks_to_quit(&output);
        assert_eq!(requests.seen(), [""; 0], "with Bruk open as {args:?}");
        bruk.assert_untouched("0.1.0");
        bruk.assert_no_profile();
        drop(open);
    }
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_running_mcp_helper_does_not_block_the_upgrade() {
    let bruk = Fixture::new("0.1.0");
    let _requests = bruk.serve(bruk.release("0.2.0"));
    // It serves until its input ends, as it does for an agent.
    let helper = bruk.command(&["mcp"]).spawn_piped().unwrap();

    let output = bruk.upgrade();

    assert_succeeded(&output, "0.2.0");
    assert_eq!(bruk.version(), "0.2.0");
    assert!(
        helper.try_wait().unwrap().is_none(),
        "the helper wasn't running during the upgrade"
    );
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn opening_bruk_during_the_download_stops_the_install() {
    let bruk = Fixture::new("0.1.0");
    let (opened, open) = std::sync::mpsc::channel();
    let exe = bruk.exe();
    let _requests = bruk.serve_and(bruk.release("0.2.0"), move || {
        opened.send(OpenBruk::start(&exe, &[])).unwrap();
    });

    let output = bruk.upgrade();

    assert_refused(&output, &["quit"]);
    let _open = open.try_recv().expect("the archive was never asked for");
    bruk.assert_untouched("0.1.0");
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_server_that_fails_is_explained() {
    // A release that can't be found, then no server at all.
    let bruk = Fixture::new("0.1.0");
    let _requests = server::serve(bruk.listener.try_clone().unwrap(), |_| None);
    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["404"]);

    let mut bruk = Fixture::new("0.1.0");
    bruk.listener = TcpListener::bind("127.0.0.1:0").unwrap();
    bruk.assert_refused(
        &bruk.upgrade(),
        "0.1.0",
        &["network", "connect", "check for updates"],
    );
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_manifest_signed_with_another_key_is_refused_without_a_download() {
    let bruk = Fixture::new("0.1.0");
    let mut release = bruk.release("0.2.0");
    let other_key = SECRET_KEY.replace("AQEB", "AgIC");
    release.signature = nsh_updater::sign(&other_key, &release.manifest)
        .unwrap()
        .into_bytes();
    let requests = bruk.serve(release);

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["signature"]);
    assert_eq!(requests.seen(), [MANIFEST, SIGNATURE]);
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn an_archive_that_does_not_match_its_checksum_is_refused() {
    let bruk = Fixture::new("0.1.0");
    let mut release = bruk.release("0.2.0");
    // The same size, so only the checksum can tell.
    *release.archive.last_mut().unwrap() ^= 1;
    let requests = bruk.serve(release);

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["checksum", "sha-256", "sha256"]);
    assert_eq!(requests.seen(), [MANIFEST, SIGNATURE, ARCHIVE]);
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_release_without_a_checksum_is_refused() {
    let bruk = Fixture::new("0.1.0");
    let mut release = bruk.release("0.2.0");
    bruk.describe(&mut release, "0.2.0", |asset| {
        asset.as_object_mut().unwrap().remove("sha256");
    });
    let _requests = bruk.serve(release);

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["verif", "checksum", "sha"]);
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn an_app_signed_by_another_developer_is_refused() {
    let bruk = Fixture::new("0.1.0");
    let _requests = bruk.serve(bruk.release_signed_as("0.2.0", "com.example.other"));

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["isn't signed by the developer"]);
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_folder_bruk_cannot_write_to_is_explained() {
    let bruk = Fixture::new("0.1.0");
    let _requests = bruk.serve(bruk.release("0.2.0"));
    fs::set_permissions(&bruk.folder, fs::Permissions::from_mode(0o555)).unwrap();

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["write", "permission"]);
}

#[test]
#[ignore = "requires a Release build: scripts/check-upgrade.bats"]
fn a_translocated_bruk_says_to_move_it_to_applications() {
    // Where macOS runs a downloaded app from until it's moved.
    let bruk = Fixture::in_folder("0.1.0", "AppTranslocation/4F2A/d");
    let _requests = bruk.serve(bruk.release("0.2.0"));

    bruk.assert_refused(&bruk.upgrade(), "0.1.0", &["/applications"]);
}
