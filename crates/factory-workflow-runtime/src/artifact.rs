//! The runner passes bounded bytes and machine-owned identity to the profile
//! store. Neither an output directory nor an archive destination crosses it.
use cap_primitives::fs as at;
use factory_workflows::{artifacts::MAX_BYTES, machine::WorkId};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub struct Capture<'a> {
    pub work: &'a WorkId,
    pub name: &'a str,
    pub media_type: &'a str,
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
pub struct Directory(File);

fn filename(name: &str) -> io::Result<&Path> {
    let path = Path::new(name);
    if path.file_name().is_none_or(|file| file != name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
                .map(Self)
        }
        #[cfg(not(unix))]
        {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            at::open_ambient_dir(path, cap_primitives::ambient_authority()).map(Self)
        }
    }

    pub fn read(&self, name: &str, limit: u64) -> Result<Vec<u8>, &'static str> {
        self.read_optional(name, limit)?
            .ok_or("Required artifact is missing")
    }

    pub fn read_optional(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>, &'static str> {
        const INVALID: &str = "Artifact must be a regular, unlinked file";
        const LARGE: &str = "Artifact exceeds its size limit";
        const READ: &str = "Cannot read artifact";
        let name = filename(name).map_err(|_| INVALID)?;
        match at::stat(&self.0, name, at::FollowSymlinks::No) {
            Ok(meta) if !meta.is_file() => return Err(INVALID),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(READ),
        }
        let mut options = at::OpenOptions::new();
        options
            .read(true)
            ._cap_fs_ext_follow(at::FollowSymlinks::No);
        #[cfg(unix)]
        at::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = at::open(&self.0, name, &options).map_err(|err| match err.kind() {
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
        match at::stat(&self.0, filename(name)?, at::FollowSymlinks::No) {
            Ok(meta) => Ok(meta.is_file().then_some(meta.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Hold through reservation and publication or a verified read. Closing the directory
    /// releases this lock, including when a worker exits unexpectedly.
    pub fn lock_for_access(&self) -> io::Result<()> {
        self.0.lock_shared()
    }

    /// Cleanup runs under the SQLite writer lock, so it must never wait
    /// for an active capture that may itself be waiting for SQLite.
    pub fn try_lock_for_cleanup(&self) -> io::Result<bool> {
        match self.0.try_lock() {
            Ok(()) => Ok(true),
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    pub fn create(&self, version: &str) -> io::Result<File> {
        let mut options = at::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        at::OpenOptionsExt::mode(&mut options, 0o400);
        at::open(&self.0, filename(version)?, &options)
    }

    pub fn remove(&self, version: &str) -> io::Result<()> {
        at::remove_file(&self.0, filename(version)?)
    }

    pub fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }
}
