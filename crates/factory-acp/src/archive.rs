//! Unpacking downloaded archives: zip files and gzip-compressed tar files.
//!
//! Nothing lands outside the destination folder: an entry that is absolute or climbs out with
//! `..` fails the whole archive, files are never written through links, and symbolic links are
//! made last, once everything else is in place, and have to resolve to something inside the
//! folder. The total size and the number of entries are capped, so a hostile archive can't fill
//! the disk. Unpack into a new, empty folder and remove it if unpacking fails.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use factory_module_api::{CancelToken, ProgressReport, ProgressSink};

/// Caps on what an archive may unpack to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnpackLimits {
    /// The total size of the files, in bytes.
    pub max_bytes: u64,
    pub max_entries: u64,
}

impl UnpackLimits {
    pub fn new(max_bytes: u64, max_entries: u64) -> Self {
        Self {
            max_bytes,
            max_entries,
        }
    }
}

impl Default for UnpackLimits {
    /// 4 GiB and 100,000 entries. Claude's archive unpacks to under 500 MB in two files.
    fn default() -> Self {
        Self::new(4 * 1024 * 1024 * 1024, 100_000)
    }
}

/// The archive formats [`unpack`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArchiveFormat {
    Zip,
    /// A gzip-compressed tar file (`.tar.gz`, `.tgz`).
    TarGz,
}

impl ArchiveFormat {
    /// Recognises the format from the file's first bytes, whatever its name.
    pub fn detect(path: &Path) -> io::Result<Option<Self>> {
        let mut magic = [0; 4];
        let mut file = File::open(path)?;
        let mut filled = 0;
        while filled < magic.len() {
            match file.read(&mut magic[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(match &magic[..filled] {
            [0x50, 0x4b, 0x03, 0x04] | [0x50, 0x4b, 0x05, 0x06] | [0x50, 0x4b, 0x07, 0x08] => {
                Some(Self::Zip)
            }
            [0x1f, 0x8b, ..] => Some(Self::TarGz),
            _ => None,
        })
    }
}

/// Why an archive couldn't be unpacked. The messages read after "couldn't unpack it: ".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UnpackError {
    #[error("it isn't a zip file or a gzip-compressed tar file")]
    UnsupportedFormat,
    /// An entry that would land outside the folder, or that can't be unpacked safely.
    #[error("its entry `{entry}` {reason}")]
    UnsafeEntry { entry: String, reason: String },
    #[error("it unpacks to more than {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("it has more than {limit} entries")]
    TooManyEntries { limit: u64 },
    #[error("it's damaged: {message}")]
    Corrupt { message: String },
    #[error("{message}")]
    Io { message: String },
    #[error("cancelled")]
    Cancelled,
}

/// What [`unpack`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unpacked {
    /// Files and hard links (not folders or symbolic links).
    pub files: u64,
    pub bytes: u64,
}

/// Unpacks `archive` into `destination`, a new, empty folder (created if it doesn't exist),
/// reporting progress under `phase`. Files keep their executable bits; no file is made
/// writable by others, or setuid. On an error, part of the archive may have been written:
/// remove the folder.
pub fn unpack(
    archive: &Path,
    destination: &Path,
    limits: UnpackLimits,
    phase: &str,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<Unpacked, UnpackError> {
    let format = ArchiveFormat::detect(archive)
        .map_err(io_error)?
        .ok_or(UnpackError::UnsupportedFormat)?;
    fs::create_dir_all(destination).map_err(io_error)?;
    let root = fs::canonicalize(destination).map_err(io_error)?;
    let mut writer = Writer {
        root,
        limits,
        entries: 0,
        unpacked: Unpacked::default(),
        links: Vec::new(),
    };
    match format {
        ArchiveFormat::Zip => unpack_zip(archive, &mut writer, phase, progress, cancel)?,
        ArchiveFormat::TarGz => unpack_tar_gz(archive, &mut writer, phase, progress, cancel)?,
    }
    writer.make_links()?;
    Ok(writer.unpacked)
}

fn unpack_zip(
    archive: &Path,
    writer: &mut Writer,
    phase: &str,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<(), UnpackError> {
    let file = File::open(archive).map_err(io_error)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(zip_error)?;
    let total = zip.len() as u64;
    if total > writer.limits.max_entries {
        return Err(UnpackError::TooManyEntries {
            limit: writer.limits.max_entries,
        });
    }
    for index in 0..zip.len() {
        if cancel.is_cancelled() {
            return Err(UnpackError::Cancelled);
        }
        let mut entry = zip.by_index(index).map_err(zip_error)?;
        writer.count_entry()?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        if entry.is_symlink() {
            let mut target = String::new();
            (&mut entry)
                .take(4096)
                .read_to_string(&mut target)
                .map_err(read_error)?;
            writer.symlink(&name, &target)?;
        } else if entry.is_dir() {
            writer.dir(&name)?;
        } else {
            let mode = entry.unix_mode();
            writer.file(&name, mode, &mut entry)?;
        }
        progress.report(ProgressReport::steps(phase, index as u64 + 1, total));
    }
    Ok(())
}

fn unpack_tar_gz(
    archive: &Path,
    writer: &mut Writer,
    phase: &str,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<(), UnpackError> {
    let file = File::open(archive).map_err(io_error)?;
    let total = file.metadata().map_err(io_error)?.len();
    let read = Arc::new(AtomicU64::new(0));
    let counted = Counted {
        inner: file,
        read: read.clone(),
    };
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(BufReader::new(counted)));
    for entry in tar.entries().map_err(read_error)? {
        if cancel.is_cancelled() {
            return Err(UnpackError::Cancelled);
        }
        let mut entry = entry.map_err(read_error)?;
        let kind = entry.header().entry_type();
        // Extension headers carry the next entry's long name or attributes; the tar reader
        // applies them itself.
        if kind.is_pax_global_extensions()
            || kind.is_pax_local_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
        {
            continue;
        }
        writer.count_entry()?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let link_target = || {
            entry
                .link_name_bytes()
                .map(|target| String::from_utf8_lossy(&target).into_owned())
                .unwrap_or_default()
        };
        if kind.is_dir() {
            writer.dir(&name)?;
        } else if kind.is_symlink() {
            let target = link_target();
            writer.symlink(&name, &target)?;
        } else if kind.is_hard_link() {
            let target = link_target();
            writer.hard_link(&name, &target)?;
        } else if kind.is_file() || kind.is_contiguous() {
            let mode = entry.header().mode().ok();
            writer.file(&name, mode, &mut entry)?;
        } else {
            return Err(unsafe_entry(&name, "isn't a file, a folder or a link"));
        }
        progress.report(ProgressReport::bytes(
            phase,
            read.load(Ordering::Relaxed),
            Some(total),
        ));
    }
    Ok(())
}

struct Writer {
    /// The destination, canonicalised.
    root: PathBuf,
    limits: UnpackLimits,
    entries: u64,
    unpacked: Unpacked,
    /// Symbolic links to make once everything else is written: where, to what, and the entry's
    /// name for messages.
    links: Vec<(PathBuf, PathBuf, String)>,
}

impl Writer {
    fn count_entry(&mut self) -> Result<(), UnpackError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(UnpackError::TooManyEntries {
                limit: self.limits.max_entries,
            });
        }
        Ok(())
    }

    fn dir(&mut self, name: &str) -> Result<(), UnpackError> {
        match entry_path(name)? {
            Some(relative) => fs::create_dir_all(self.root.join(relative)).map_err(io_error),
            None => Ok(()),
        }
    }

    fn file(
        &mut self,
        name: &str,
        mode: Option<u32>,
        data: &mut dyn Read,
    ) -> Result<(), UnpackError> {
        let relative = entry_path(name)?.ok_or_else(|| unsafe_entry(name, "has no name"))?;
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| duplicate_or_io(name, err))?;
        let remaining = self.limits.max_bytes.saturating_sub(self.unpacked.bytes);
        let written =
            io::copy(&mut data.take(remaining.saturating_add(1)), &mut file).map_err(read_error)?;
        if written > remaining {
            return Err(UnpackError::TooLarge {
                limit: self.limits.max_bytes,
            });
        }
        self.unpacked.bytes += written;
        self.unpacked.files += 1;
        set_mode(&path, mode.unwrap_or(0o644))
    }

    fn symlink(&mut self, name: &str, target: &str) -> Result<(), UnpackError> {
        let relative = entry_path(name)?.ok_or_else(|| unsafe_entry(name, "has no name"))?;
        check_link_target(&relative, target, name)?;
        self.links
            .push((relative, PathBuf::from(target), name.to_owned()));
        Ok(())
    }

    fn hard_link(&mut self, name: &str, target: &str) -> Result<(), UnpackError> {
        let relative = entry_path(name)?.ok_or_else(|| unsafe_entry(name, "has no name"))?;
        let source = entry_path(target)?
            .map(|source| self.root.join(source))
            .filter(|source| fs::symlink_metadata(source).is_ok_and(|meta| meta.is_file()))
            .ok_or_else(|| unsafe_entry(name, "links to a file the archive doesn't have"))?;
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        fs::hard_link(source, &path).map_err(|err| duplicate_or_io(name, err))?;
        self.unpacked.files += 1;
        Ok(())
    }

    fn make_links(&mut self) -> Result<(), UnpackError> {
        for (relative, target, name) in &self.links {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(io_error)?;
            }
            make_symlink(target, &path, name)?;
        }
        // Each link was checked on its own; a chain of them could still lead out.
        for (relative, _, name) in &self.links {
            match fs::canonicalize(self.root.join(relative)) {
                Ok(resolved) if resolved.starts_with(&self.root) => {}
                Ok(_) => return Err(unsafe_entry(name, "links outside the folder")),
                Err(_) => {
                    return Err(unsafe_entry(
                        name,
                        "links to something the archive doesn't have",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// An entry's name as a path inside the folder: only plain components, no `..`, nothing
/// absolute. `None` for the folder itself (`"./"`).
fn entry_path(name: &str) -> Result<Option<PathBuf>, UnpackError> {
    if name.contains('\0') {
        return Err(unsafe_entry(name, "has a NUL in its name"));
    }
    let mut path = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(unsafe_entry(name, "climbs out of the folder with `..`"));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(unsafe_entry(name, "is an absolute path"));
            }
        }
    }
    Ok((!path.as_os_str().is_empty()).then_some(path))
}

/// Checks that a link at `link` (inside the folder) to `target` stays inside the folder, reading
/// `target` as written.
fn check_link_target(link: &Path, target: &str, name: &str) -> Result<(), UnpackError> {
    if target.is_empty() || target.contains('\0') {
        return Err(unsafe_entry(name, "is a link without a usable target"));
    }
    let mut depth: Vec<&OsStr> = link
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect();
    for component in Path::new(target).components() {
        match component {
            Component::Normal(part) => depth.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth.pop().is_none() {
                    return Err(unsafe_entry(name, "links outside the folder"));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(unsafe_entry(name, "links to an absolute path"));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), UnpackError> {
    use std::os::unix::fs::PermissionsExt;

    // Keep the executable bits, but nothing setuid or writable by others, and keep files
    // readable and writable by their owner so they can be removed with their version.
    let mode = (mode & 0o755) | 0o600;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_error)
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), UnpackError> {
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &Path, link: &Path, name: &str) -> Result<(), UnpackError> {
    std::os::unix::fs::symlink(target, link).map_err(|err| duplicate_or_io(name, err))
}

#[cfg(not(unix))]
fn make_symlink(_target: &Path, _link: &Path, name: &str) -> Result<(), UnpackError> {
    Err(unsafe_entry(
        name,
        "is a symbolic link, which can't be made here",
    ))
}

/// Counts the compressed bytes read, for progress.
struct Counted<R> {
    inner: R,
    read: Arc<AtomicU64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.read.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

fn unsafe_entry(name: &str, reason: &str) -> UnpackError {
    UnpackError::UnsafeEntry {
        entry: name.to_owned(),
        reason: reason.to_owned(),
    }
}

fn duplicate_or_io(name: &str, err: io::Error) -> UnpackError {
    if err.kind() == io::ErrorKind::AlreadyExists {
        unsafe_entry(name, "appears more than once")
    } else {
        io_error(err)
    }
}

fn io_error(err: io::Error) -> UnpackError {
    UnpackError::Io {
        message: err.to_string(),
    }
}

/// An error reading the archive's contents: damage when the data is invalid.
fn read_error(err: io::Error) -> UnpackError {
    match err.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof => {
            UnpackError::Corrupt {
                message: err.to_string(),
            }
        }
        _ => io_error(err),
    }
}

fn zip_error(err: zip::result::ZipError) -> UnpackError {
    match err {
        zip::result::ZipError::Io(err) => read_error(err),
        other => UnpackError::Corrupt {
            message: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_names_stay_inside_the_folder() {
        assert_eq!(
            entry_path("bin/agent").unwrap(),
            Some(PathBuf::from("bin/agent"))
        );
        assert_eq!(
            entry_path("./claude-agent-acp").unwrap(),
            Some(PathBuf::from("claude-agent-acp"))
        );
        assert_eq!(entry_path("./").unwrap(), None);
        for name in ["../evil", "a/../../evil", "/etc/passwd", "a/../b", "a\0b"] {
            assert!(
                matches!(entry_path(name), Err(UnpackError::UnsafeEntry { .. })),
                "{name}"
            );
        }
    }

    #[test]
    fn link_targets_are_read_from_the_link_folder() {
        let check = |link: &str, target: &str| check_link_target(Path::new(link), target, link);
        assert!(check("bin/node", "../lib/node").is_ok());
        assert!(check("Current", "A").is_ok());
        assert!(check("a/b/c", "../../d").is_ok());
        assert!(check("bin/node", "../../outside").is_err());
        assert!(check("top", "..").is_err());
        assert!(check("bin/sh", "/bin/sh").is_err());
        assert!(check("empty", "").is_err());
    }
}
