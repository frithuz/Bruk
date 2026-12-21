//! Copy only regular files and directories into a new private staging folder. The caller
//! discards the whole folder on failure and validates the staged manifest before activation.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
};

use factory_module_api::CancelToken;
use zip::unstable::read::ZipIterable;

use super::{MAX_ENTRIES, check_directory};

const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024;
const TOO_LARGE: &str = "Module packages and ZIP archives cannot exceed 1 GiB";
const TOO_MANY: &str = "Too many files or directories in the module package";
const BAD_TYPE: &str = "Module packages may contain only regular files and directories";

#[cfg(unix)]
pub(super) fn open_source(dir: impl std::os::fd::AsFd, path: &Path) -> io::Result<File> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};

    let stat = statat(&dir, path, AtFlags::SYMLINK_NOFOLLOW)?;
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => flags |= OFlags::DIRECTORY,
        FileType::RegularFile => (),
        _ => return Err(io::Error::other(BAD_TYPE)),
    }
    Ok(openat(dir, path, flags, Mode::empty())?.into())
}

pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = open_source(rustix::fs::CWD, path)?;
    #[cfg(not(unix))]
    let file = {
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other(BAD_TYPE));
        }
        File::open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(BAD_TYPE));
    }
    Ok(file)
}

pub(super) fn copy_package(
    source: &Path,
    destination: &Path,
    cancel: &CancelToken,
) -> Result<(), String> {
    Stage {
        root: destination,
        cancel,
        entries_left: MAX_ENTRIES,
        bytes_left: MAX_BYTES,
    }
    .copy(source)
    .map_err(|err| err.to_string())
}

struct Stage<'a> {
    root: &'a Path,
    cancel: &'a CancelToken,
    entries_left: usize,
    bytes_left: u64,
}

impl Stage<'_> {
    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("Module installation cancelled"));
        }
        Ok(())
    }

    fn copy(&mut self, source: &Path) -> io::Result<()> {
        self.check_cancelled()?;
        check_directory(self.root)?;
        if self.root.read_dir()?.next().is_some() {
            return Err(io::Error::other("Module staging directory must be empty"));
        }
        // A trailing separator would make lstat follow a final directory symlink.
        let source = source.components().as_path();
        if source.symlink_metadata()?.is_dir() {
            if self
                .root
                .canonicalize()?
                .starts_with(source.canonicalize()?)
            {
                return Err(io::Error::other(
                    "Cannot install a directory containing the staging folder",
                ));
            }
            self.copy_directory(source)?;
        } else {
            self.extract_zip(open_regular(source)?)?;
        }
        self.check_cancelled()
    }

    fn reserve(&mut self, relative: &Path) -> io::Result<PathBuf> {
        self.check_cancelled()?;
        if relative.as_os_str().len() > MAX_PATH_BYTES {
            return Err(io::Error::other("Module package path is too long"));
        }
        self.entries_left = self
            .entries_left
            .checked_sub(1)
            .ok_or_else(|| io::Error::other(TOO_MANY))?;
        Ok(self.root.join(relative))
    }

    fn file(
        &mut self,
        relative: &Path,
        mut data: impl Read,
        size: u64,
        mode: u32,
    ) -> io::Result<()> {
        if size > self.bytes_left {
            return Err(io::Error::other(TOO_LARGE));
        }
        let mut output = File::create_new(self.reserve(relative)?)?;
        let mut remaining = size;
        let mut buffer = [0; 64 * 1024];
        loop {
            self.check_cancelled()?;
            let n = data.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            // Neither a ZIP size field nor a snapshot of a growing file bounds a read.
            remaining = remaining
                .checked_sub(n as u64)
                .ok_or_else(|| io::Error::other("Module file exceeds its declared size"))?;
            output.write_all(&buffer[..n])?;
        }
        if remaining != 0 {
            return Err(io::Error::other("Incomplete module file"));
        }
        self.bytes_left -= size;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Preserve executable bits, keeping owner access and dropping special bits
            // and write access for other users.
            output.set_permissions(fs::Permissions::from_mode(0o600 | (mode & 0o755)))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    }

    #[cfg(unix)]
    fn copy_directory(&mut self, source: &Path) -> io::Result<()> {
        use rustix::fs::{CWD, Dir};
        use std::{
            ffi::OsStr,
            os::unix::{ffi::OsStrExt, fs::PermissionsExt},
        };

        // Open each child relative to a pinned parent. Swapping a source ancestor for
        // a symlink while the copy runs cannot redirect later reads.
        let mut stack = vec![(Dir::new(open_source(CWD, source)?)?, PathBuf::new())];
        while let Some((dir, relative)) = stack.last_mut() {
            self.check_cancelled()?;
            let Some(entry) = dir.read() else {
                stack.pop();
                continue;
            };
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            let name = Path::new(OsStr::from_bytes(name));
            let file = open_source(dir.fd()?, name)?;
            let metadata = file.metadata()?;
            let path = relative.join(name);
            if metadata.is_dir() {
                fs::create_dir(self.reserve(&path)?)?;
                stack.push((Dir::new(file)?, path));
            } else if metadata.is_file() {
                self.file(&path, file, metadata.len(), metadata.permissions().mode())?;
            } else {
                return Err(io::Error::other(BAD_TYPE));
            }
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn copy_directory(&mut self, source: &Path) -> io::Result<()> {
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            self.check_cancelled()?;
            let dir = source.join(&relative);
            check_directory(&dir)?;
            for entry in fs::read_dir(dir)? {
                self.check_cancelled()?;
                let entry = entry?;
                let path = relative.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    fs::create_dir(self.reserve(&path)?)?;
                    pending.push(path);
                } else {
                    let file = open_regular(&entry.path())?;
                    let metadata = file.metadata()?;
                    self.file(&path, file, metadata.len(), 0)?;
                }
            }
        }
        Ok(())
    }

    fn extract_zip(&mut self, file: File) -> io::Result<()> {
        let mut compressed_left = file.metadata()?.len();
        if compressed_left > MAX_BYTES {
            return Err(io::Error::other(TOO_LARGE));
        }
        // Stream the central directory. An eager archive index would allocate for every
        // advertised entry (including comments and extra fields) before we could bound it.
        let mut archive = ZipIterable::try_new(BufReader::new(file), Default::default())?;
        if archive.len() > MAX_ENTRIES {
            return Err(io::Error::other(TOO_MANY));
        }
        let mut names = HashSet::new();
        let mut prefix = String::new();
        for entry in archive.files()? {
            self.check_cancelled()?;
            let entry = entry?;
            let name = entry.name()?;
            check_zip_name(&name)?;
            if names.is_empty() {
                if let Some((first, _)) = name.split_once('/') {
                    prefix = format!("{first}/");
                }
            } else if !name.starts_with(&prefix) {
                prefix.clear();
            }
            if !names.insert(name.into_owned()) {
                return Err(io::Error::other("Duplicate path in module ZIP"));
            }
        }

        let mut directories = HashSet::new();
        let mut archive = archive.enforce_header_consistency(true);
        let entries = archive.files()?;
        while let Some(entry) = entries.next() {
            self.check_cancelled()?;
            let entry = entry?;
            let name = entry.name()?;
            // Only use names checked in the first pass, even if the ZIP changed meanwhile.
            if !names.remove(name.as_ref()) {
                return Err(io::Error::other("Module ZIP changed during installation"));
            }
            let relative = Path::new(name.strip_prefix(&prefix).unwrap());
            let mode = entry.unix_mode().unwrap_or(0);
            let kind = mode & 0o170000;
            let directory = entry.is_dir();
            if (kind != 0 && kind != if directory { 0o040000 } else { 0o100000 })
                || (directory && entry.size() != 0)
            {
                return Err(io::Error::other(BAD_TYPE));
            }
            compressed_left = compressed_left
                .checked_sub(entry.compressed_size())
                .ok_or_else(|| io::Error::other("Invalid compressed size in module ZIP"))?;
            // Count parents omitted from the ZIP too. create_dir and create_new reject
            // collisions, including names that alias each other on the target volume.
            let mut parents = relative
                .ancestors()
                .skip(usize::from(!directory))
                .take_while(|p| !p.as_os_str().is_empty() && !directories.contains(*p))
                .collect::<Vec<_>>();
            while let Some(parent) = parents.pop() {
                fs::create_dir(self.reserve(parent)?)?;
                directories.insert(parent.to_owned());
            }
            if !directory {
                let size = entry.size();
                let path = relative.to_owned();
                let data = entry.with_reader(entries.reader_mut(), Default::default())?;
                self.file(&path, data, size, mode)?;
            }
        }
        Ok(())
    }
}

fn check_zip_name(name: &str) -> io::Result<()> {
    // Check before stripping a common wrapper or letting Path normalize separators and dots.
    let name = name.strip_suffix('/').unwrap_or(name);
    if name.len() > MAX_PATH_BYTES
        || name.contains(['\\', ':', '\0'])
        || name
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.len() > 255)
    {
        return Err(io::Error::other("Unsafe path in module ZIP"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn archive(names: &[&str]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().unix_permissions(0o751);
        for name in names {
            if name.ends_with('/') {
                zip.add_directory(*name, options).unwrap();
            } else {
                zip.start_file(name, options).unwrap();
                zip.write_all(b"notes").unwrap();
            }
        }
        zip.finish().unwrap().into_inner()
    }

    fn rejected(bytes: &[u8]) -> String {
        let temp = tempdir().unwrap();
        let source = temp.path().join("module.zip");
        fs::write(&source, bytes).unwrap();
        let stage = tempfile::tempdir_in(temp.path()).unwrap();
        let result = copy_package(&source, stage.path(), &CancelToken::new());
        assert!(!temp.path().join("outside").exists());
        result.unwrap_err()
    }

    #[test]
    fn unsafe_names_fail_before_removing_the_wrapper() {
        for name in [
            "../outside",
            "/outside",
            "pkg/../outside",
            "./outside",
            "pkg//outside",
            "pkg/./outside",
            "pkg/..\\outside",
            "C:/outside",
            "pkg/notes:stream",
            &"a".repeat(256),
            &"part/".repeat(210),
        ] {
            let error = rejected(&archive(&[name]));
            assert!(error.contains("Unsafe path"), "{name}: {error}");
        }
    }

    #[test]
    fn rejects_links_special_files_and_conflicting_paths() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.add_symlink("link", "../outside", SimpleFileOptions::default())
            .unwrap();
        assert!(rejected(&zip.finish().unwrap().into_inner()).contains(BAD_TYPE));

        // ZipWriter only creates regular files. Mark one as a FIFO in the central directory.
        let mut fifo = archive(&["pipe"]);
        let header = fifo.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
        fifo[header + 40..header + 42].copy_from_slice(&0o010644u16.to_le_bytes());
        assert!(rejected(&fifo).contains(BAD_TYPE));

        let mut duplicate = archive(&["first", "other"]);
        while let Some(offset) = duplicate.windows(5).position(|b| b == b"other") {
            duplicate[offset..offset + 5].copy_from_slice(b"first");
        }
        assert!(rejected(&duplicate).contains("Duplicate"));
        rejected(&archive(&["item", "item/resource"]));
        rejected(&archive(&["item/resource", "item"]));
    }

    #[test]
    fn limits_count_implicit_directories_and_cumulative_file_sizes() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("module.zip");
        fs::write(
            &source,
            archive(&["pkg/", "pkg/bin/notes", "pkg/module.json"]),
        )
        .unwrap();
        for (count, bytes, error) in [(2, 10, TOO_MANY), (3, 9, TOO_LARGE)] {
            let stage = tempdir().unwrap();
            let mut copy = Stage {
                root: stage.path(),
                cancel: &CancelToken::new(),
                entries_left: count,
                bytes_left: bytes,
            };
            assert_eq!(copy.copy(&source).unwrap_err().to_string(), error);
        }
        let stage = tempdir().unwrap();
        copy_package(&source, stage.path(), &CancelToken::new()).unwrap();
        let notes = stage.path().join("bin/notes");
        assert_eq!(fs::read(&notes).unwrap(), b"notes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                notes.metadata().unwrap().permissions().mode() & 0o777,
                0o751
            );
        }
    }

    #[test]
    fn streaming_copy_checks_actual_bytes_and_cancellation_between_chunks() {
        struct Interrupt<'a>(&'a CancelToken);
        impl Read for Interrupt<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.0.cancel();
                bytes[0] = 1;
                Ok(1)
            }
        }
        let stage = tempdir().unwrap();
        let cancel = CancelToken::new();
        let mut copy = Stage {
            root: stage.path(),
            cancel: &cancel,
            entries_left: MAX_ENTRIES,
            bytes_left: 3,
        };
        assert!(copy.file(Path::new("long"), &b"more"[..], 3, 0).is_err());
        assert_eq!(fs::read(stage.path().join("long")).unwrap(), b"");
        assert!(copy.file(Path::new("short"), &b"a"[..], 3, 0).is_err());
        let err = copy
            .file(Path::new("interrupted"), Interrupt(&cancel), 3, 0)
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!(
            fs::metadata(stage.path().join("interrupted"))
                .unwrap()
                .len()
                < 3
        );
    }

    #[test]
    fn directory_copy_requires_empty_unrelated_staging() {
        let source = tempdir().unwrap();
        let dest = tempfile::tempdir_in(source.path()).unwrap();
        assert!(copy_package(source.path(), dest.path(), &CancelToken::new()).is_err());
        let other = tempdir().unwrap();
        fs::write(dest.path().join("keep"), b"retained").unwrap();
        assert!(copy_package(other.path(), dest.path(), &CancelToken::new()).is_err());
        assert_eq!(fs::read(dest.path().join("keep")).unwrap(), b"retained");
    }

    #[cfg(unix)]
    #[test]
    fn directory_copy_does_not_follow_links_or_read_special_files() {
        use std::os::unix::{fs::symlink, net::UnixListener};
        let source = tempdir().unwrap();
        let dest = tempdir().unwrap();
        let other = tempdir().unwrap();
        let link = source.path().join("link");
        symlink(other.path(), &link).unwrap();
        assert!(copy_package(&link, dest.path(), &CancelToken::new()).is_err());
        assert!(copy_package(&link.join(""), dest.path(), &CancelToken::new()).is_err());
        assert!(copy_package(source.path(), dest.path(), &CancelToken::new()).is_err());
        fs::remove_file(link).unwrap();
        let _listener = UnixListener::bind(source.path().join("socket")).unwrap();
        assert!(copy_package(source.path(), dest.path(), &CancelToken::new()).is_err());
        assert!(dest.path().read_dir().unwrap().next().is_none());
    }
}
