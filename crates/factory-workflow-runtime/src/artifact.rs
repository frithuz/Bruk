//! The runner passes bounded bytes and machine-owned identity to the profile
//! store. Neither an output directory nor an archive destination crosses it.
use cap_primitives::fs as at;
use factory_workflows::{artifacts::MAX_BYTES, machine::WorkId};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Capture<'a> {
    pub work: &'a WorkId,
    pub name: &'a str,
    pub media_type: &'a str,
    pub schema_version: Option<u32>,
    /// Remember a credential match without retaining the credential or label.
    pub sensitive: bool,
    pub bytes: &'a [u8],
    pub revision: Option<&'a str>,
    pub snapshot_sha256: Option<&'a str>,
}

pub struct Input<'a> {
    pub work: &'a WorkId,
    pub version: &'a str,
    pub producer: &'a WorkId,
    pub name: String,
    pub media_type: &'a str,
    pub max_bytes: u64,
}

/// Pin the parent before running a command. Neither a link in the output
/// slot nor a later replacement of its parent can redirect a read.
pub struct Directory {
    file: File,
    locked: AtomicBool,
}

impl Drop for Directory {
    fn drop(&mut self) {
        // A concurrent process launch may inherit a duplicate descriptor
        // until exec. Closing our handle alone can leave a finished reader
        // (including an export) blocking the next cleanup in that window.
        if *self.locked.get_mut() {
            let _ = self.file.unlock();
        }
    }
}

fn filename(name: &str) -> io::Result<&Path> {
    let path = Path::new(name);
    if path.file_name().is_none_or(|file| file != name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

impl Directory {
    fn new(file: File) -> Self {
        Self {
            file,
            locked: AtomicBool::new(false),
        }
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
                .map(Self::new)
        }
        #[cfg(not(unix))]
        {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            at::open_ambient_dir(path, cap_primitives::ambient_authority()).map(Self::new)
        }
    }

    pub fn read(&self, name: &str, limit: u64) -> Result<Vec<u8>, &'static str> {
        self.read_optional(name, limit)?
            .ok_or("Required artifact is missing")
    }

    fn open_regular(
        &self,
        name: &str,
        write: bool,
    ) -> Result<Option<(File, std::fs::Metadata)>, &'static str> {
        const INVALID: &str = "Artifact must be a regular, unlinked file";
        const READ: &str = "Cannot read artifact";
        let name = filename(name).map_err(|_| INVALID)?;
        match at::stat(&self.file, name, at::FollowSymlinks::No) {
            Ok(meta) if !meta.is_file() => return Err(INVALID),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(READ),
        }
        let mut options = at::OpenOptions::new();
        options
            .read(true)
            .write(write)
            ._cap_fs_ext_follow(at::FollowSymlinks::No);
        #[cfg(unix)]
        at::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = at::open(&self.file, name, &options).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => "Required artifact is missing",
            _ => READ,
        })?;
        let meta = file.metadata().map_err(|_| READ)?;
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return Err(INVALID);
        }
        if !meta.is_file() {
            return Err(INVALID);
        }
        Ok(Some((file, meta)))
    }

    /// Seek within a profile-owned result without following a symlink, opening
    /// a device, or allowing writes to a second hard link.
    pub fn result_file(&self, name: &str, write: bool, create: bool) -> io::Result<File> {
        if let Some((file, _)) = self.open_regular(name, write).map_err(io::Error::other)? {
            return Ok(file);
        }
        if !write || !create {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.create_result(name)
    }

    /// Reserve a new private result without ever overwriting an existing file.
    pub fn create_result(&self, name: &str) -> io::Result<File> {
        let mut options = at::OpenOptions::new();
        options.write(true).read(true).create_new(true);
        #[cfg(unix)]
        at::OpenOptionsExt::mode(&mut options, 0o600);
        let file = at::open(&self.file, filename(name)?, &options)?;
        self.sync()?;
        Ok(file)
    }

    /// Compare a package entry against the verified source bytes, including
    /// manifests that may exceed the size limit for one workflow file.
    pub fn verify_copy(&self, name: &str, expected: &[u8]) -> Result<(), &'static str> {
        const INVALID: &str = "Cannot verify the saved copy. Export stopped.";
        let (mut file, meta) = self.open_regular(name, false)?.ok_or(INVALID)?;
        if meta.len() != expected.len() as u64 {
            return Err(INVALID);
        }
        let mut buf = [0; 16384];
        for chunk in expected.chunks(buf.len()) {
            let part = &mut buf[..chunk.len()];
            file.read_exact(part).map_err(|_| INVALID)?;
            if part != chunk {
                return Err(INVALID);
            }
        }
        let after = file.metadata().map_err(|_| INVALID)?;
        if meta.len() != after.len() || meta.modified().ok() != after.modified().ok() {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn read_optional(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>, &'static str> {
        const LARGE: &str = "Artifact exceeds its size limit";
        const READ: &str = "Cannot read artifact";
        let Some((file, meta)) = self.open_regular(name, false)? else {
            return Ok(None);
        };
        if meta.len() > limit || limit > MAX_BYTES {
            return Err(LARGE);
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        (&file)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| READ)?;
        if bytes.len() as u64 > limit {
            return Err(LARGE);
        }
        let after = file.metadata().map_err(|_| READ)?;
        if bytes.len() as u64 != meta.len()
            || meta.len() != after.len()
            || meta.modified().ok() != after.modified().ok()
        {
            return Err("Artifact changed while reading");
        }
        Ok(Some(bytes))
    }

    /// Size only, without following links or opening an unexpected device.
    pub fn local_size(&self, name: &str) -> io::Result<Option<u64>> {
        match at::stat(&self.file, filename(name)?, at::FollowSymlinks::No) {
            Ok(meta) => Ok(meta.is_file().then_some(meta.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Hold through reservation and publication or a verified read. Closing the directory
    /// releases this lock, including when a worker exits unexpectedly.
    pub fn lock_for_access(&self) -> io::Result<()> {
        self.file.lock_shared()?;
        self.locked.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Cleanup runs under the SQLite writer lock, so it must never wait
    /// for an active capture that may itself be waiting for SQLite.
    pub fn try_lock_for_cleanup(&self) -> io::Result<bool> {
        match self.file.try_lock() {
            Ok(()) => {
                self.locked.store(true, Ordering::Relaxed);
                Ok(true)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    pub fn create(&self, version: &str) -> io::Result<File> {
        let mut options = at::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        at::OpenOptionsExt::mode(&mut options, 0o400);
        at::open(&self.file, filename(version)?, &options)
    }

    /// Create and pin a new child of the selected export folder. Use a
    /// readable descriptor on Unix so that the caller can sync the directory.
    pub fn create_private_dir(&self, name: &str) -> io::Result<Self> {
        let path = filename(name)?;
        #[cfg(unix)]
        let options = {
            let mut options = at::DirOptions::new();
            at::DirBuilderExt::mode(&mut options, 0o700);
            options
        };
        #[cfg(not(unix))]
        let options = at::DirOptions::new();
        at::create_dir(&self.file, path, &options)?;
        #[cfg(unix)]
        {
            let mut open = at::OpenOptions::new();
            open.read(true)._cap_fs_ext_follow(at::FollowSymlinks::No);
            at::OpenOptionsExt::custom_flags(&mut open, libc::O_DIRECTORY);
            at::open(&self.file, path, &open).map(Self::new)
        }
        #[cfg(not(unix))]
        at::open_dir_nofollow(&self.file, path).map(Self::new)
    }

    pub fn still_at(&self, path: &Path) -> io::Result<bool> {
        let current = path.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let pinned = self.file.metadata()?;
            Ok(current.dev() == pinned.dev() && current.ino() == pinned.ino())
        }
        #[cfg(not(unix))]
        Ok(current.is_dir())
    }

    pub fn remove_empty_dir(&self, name: &str) -> io::Result<()> {
        at::remove_dir(&self.file, filename(name)?)
    }

    pub fn remove(&self, version: &str) -> io::Result<()> {
        at::remove_file(&self.file, filename(version)?)
    }

    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }
}

#[cfg(all(test, unix))]
#[test]
fn finished_export_releases_its_lock_even_with_an_inherited_descriptor() {
    let path = std::env::temp_dir().join(format!(
        "bruk-reader-{}-{}",
        std::process::id(),
        factory_types::current_unix_millis()
    ));
    std::fs::create_dir(&path).unwrap();
    let reader = Directory::open(&path).unwrap();
    let cleanup = Directory::open(&path).unwrap();
    reader.lock_for_access().unwrap();
    let inherited = reader.file.try_clone().unwrap();
    assert!(!cleanup.try_lock_for_cleanup().unwrap());
    drop(reader);
    assert!(cleanup.try_lock_for_cleanup().unwrap());
    drop(inherited);
    std::fs::remove_dir(path).unwrap();
}
