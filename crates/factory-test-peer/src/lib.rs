//! Only tests depend on this crate. Install a separate executable in the
//! disposable package, even when replacing an already running peer.
mod mode;
pub use mode::Peer;

use std::{
    fs::{self, Permissions},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

impl Peer {
    pub fn install(self, directory: &Path) -> io::Result<PathBuf> {
        let target = directory.join(self.name());
        let file = tempfile::NamedTempFile::new_in(directory)?;
        fs::copy(concat!(env!("OUT_DIR"), "/bruk-test-peer"), file.path())?;
        file.as_file()
            .set_permissions(Permissions::from_mode(0o755))?;
        file.persist(&target)?;
        Ok(target)
    }
}

#[test]
fn installed_modes_share_executable_bytes_but_replace_only_the_requested_copy() {
    use std::os::unix::fs::MetadataExt;
    let home = tempfile::tempdir().unwrap();
    let package = home.path().join("Notes package");
    fs::create_dir(&package).unwrap();
    let first = Peer::Notes.install(&package).unwrap();
    let second = Peer::Approval.install(&package).unwrap();
    assert_ne!(
        first.metadata().unwrap().ino(),
        second.metadata().unwrap().ino()
    );
    assert_eq!(first.metadata().unwrap().mode() & 0o777, 0o755);
    assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
    fs::write(&first, b"broken").unwrap();
    Peer::Notes.install(&package).unwrap();
    assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
}
