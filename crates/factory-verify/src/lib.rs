//! Offline verification of version 1 artifact packages. Every export entry is
//! untrusted data. A reference must come from separately authenticated evidence.

mod command;
pub use command::{run, run_if_asked};

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("expected an original version and SHA-256 reference")]
    InvalidReference,
    #[error("no original file matches both the referenced version and digest")]
    NoMatch,
    #[error("cannot read the package directory")]
    Directory,
    #[error("incomplete package")]
    Incomplete,
    #[error("unexpected file in package")]
    UnexpectedFile,
    #[error("package contains a link or non-regular file")]
    UnsafeFile,
    #[error("missing or unreadable {0}")]
    Missing(String),
    #[error("empty or truncated manifest")]
    Truncated,
    #[error("manifest digest mismatch")]
    ManifestDigest,
    #[error("invalid manifest record on line {0}")]
    InvalidRecord(usize),
    #[error("unsupported manifest version on line {0}")]
    UnsupportedVersion(usize),
    #[error("invalid or duplicate version on line {0}")]
    InvalidVersion(usize),
    #[error("invalid file reference on line {0}")]
    InvalidFile(usize),
    #[error("modified file {0}")]
    Modified(String),
    #[error("package contents changed during verification")]
    Changed,
}

type Result<T> = std::result::Result<T, VerifyError>;

#[derive(Debug, PartialEq, Eq)]
pub struct Omission {
    pub version_id: String,
    pub availability: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub files: usize,
    pub omissions: Vec<Omission>,
    pub matched: Option<String>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for omission in &self.omissions {
            writeln!(f, "{} {}", omission.version_id, omission.availability)?;
        }
        if let Some(version) = &self.matched {
            writeln!(f, "Matched original version {version} and SHA-256 digest")?;
        }
        write!(
            f,
            "Verified {} files · {} omitted",
            self.files,
            self.omissions.len()
        )
    }
}

// Ignore contextual export fields (review references, media type, etc.).
// Both nullable fields must be present, even for an omission.
#[derive(Deserialize)]
struct Entry {
    manifest_version: u32,
    version_id: String,
    availability: String,
    #[serde(deserialize_with = "Option::deserialize")]
    file: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    representation: Option<String>,
    byte_count: u64,
    sha256: String,
}

fn lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

fn version(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                lower_hex(byte)
            }
        })
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(lower_hex)
}

fn reference(value: &str) -> Result<(&str, &str)> {
    value
        .strip_prefix("original:")
        .and_then(|text| text.split_once(":sha256:"))
        .filter(|(id, sha)| version(id) && digest(sha))
        .ok_or(VerifyError::InvalidReference)
}

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOFOLLOW);

#[derive(PartialEq, Eq)]
struct Identity {
    inode: u64,
    changed_ns: i128,
}

// Pin the folder. Check the exact on-disk names even on case-insensitive
// volumes and check every entry, including ignored legacy data.
fn inventory(dir: &File) -> Result<BTreeMap<String, Identity>> {
    let mut files = BTreeMap::new();
    for entry in Dir::read_from(dir).map_err(|_| VerifyError::Directory)? {
        let entry = entry.map_err(|_| VerifyError::Directory)?;
        let name = entry
            .file_name()
            .to_str()
            .map_err(|_| VerifyError::UnexpectedFile)?;
        if matches!(name, "." | "..") {
            continue;
        }
        if name == "INCOMPLETE" {
            return Err(VerifyError::Incomplete);
        }
        let info =
            statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| VerifyError::Directory)?;
        if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile || info.st_nlink != 1 {
            return Err(VerifyError::UnsafeFile);
        }
        files.insert(
            name.to_owned(),
            Identity {
                inode: entry.ino(),
                changed_ns: i128::from(info.st_ctime) * 1_000_000_000
                    + i128::from(info.st_ctime_nsec),
            },
        );
    }
    Ok(files)
}

struct Package {
    dir: File,
    files: BTreeMap<String, Identity>,
}

impl Package {
    fn open(folder: &Path) -> Result<Self> {
        // A trailing slash can otherwise make the OS follow a directory link.
        let dir = open(
            folder.components().as_path(),
            READ | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|_| VerifyError::Directory)?;
        let files = inventory(&dir)?;
        if !files.contains_key("COMPLETE") {
            return Err(VerifyError::Incomplete);
        }
        Ok(Self { dir, files })
    }

    fn unchanged(&self, folder: &Path) -> Result<()> {
        let pinned = self.dir.metadata().map_err(|_| VerifyError::Directory)?;
        let current = folder
            .components()
            .as_path()
            .symlink_metadata()
            .map_err(|_| VerifyError::Changed)?;
        if !current.is_dir()
            || (current.dev(), current.ino()) != (pinned.dev(), pinned.ino())
            || self.files != inventory(&self.dir)?
        {
            return Err(VerifyError::Changed);
        }
        Ok(())
    }

    // Only fixed marker names and filenames derived from canonical version
    // IDs reach openat. No path supplied by the manifest is ever opened.
    fn file(&self, name: &str) -> Result<File> {
        let missing = || VerifyError::Missing(name.to_owned());
        let expected = self.files.get(name).ok_or_else(missing)?;
        let file = File::from(openat(&self.dir, name, READ, Mode::empty()).map_err(|_| missing())?);
        let info = file.metadata().map_err(|_| missing())?;
        if !info.is_file() || info.nlink() != 1 || info.ino() != expected.inode {
            return Err(VerifyError::Changed);
        }
        Ok(file)
    }

    fn manifest(&self) -> Result<Vec<Entry>> {
        let mut reader = BufReader::new(self.file("manifest.jsonl")?);
        let mut hash = Sha256::new();
        let mut entries = Vec::new();
        let mut line = Vec::new();
        while reader
            .read_until(b'\n', &mut line)
            .map_err(|_| VerifyError::Truncated)?
            != 0
        {
            if !line.ends_with(b"\n") {
                return Err(VerifyError::Truncated);
            }
            hash.update(&line);
            let number = entries.len() + 1;
            // Serde may skip ignored string fields without decoding them.
            let text =
                std::str::from_utf8(&line).map_err(|_| VerifyError::InvalidRecord(number))?;
            // Derived structs also accept positional JSON arrays.
            if !text.trim_start().starts_with('{') {
                return Err(VerifyError::InvalidRecord(number));
            }
            let entry: Entry =
                serde_json::from_str(text).map_err(|_| VerifyError::InvalidRecord(number))?;
            entries.push(entry);
            line.clear();
        }
        if entries.is_empty() {
            return Err(VerifyError::Truncated);
        }
        let mut marker = Vec::new();
        self.file("COMPLETE")?
            .take(66)
            .read_to_end(&mut marker)
            .map_err(|_| VerifyError::ManifestDigest)?;
        if marker != format!("{}\n", hex::encode(hash.finalize())).as_bytes() {
            return Err(VerifyError::ManifestDigest);
        }
        Ok(entries)
    }

    fn original(&self, name: &str, entry: &Entry) -> Result<()> {
        let mut file = self.file(name)?;
        if file.metadata().map(|m| m.len()).ok() != Some(entry.byte_count) {
            return Err(VerifyError::Modified(name.to_owned()));
        }
        let mut hash = Sha256::new();
        let mut size = 0;
        let mut buf = [0; 65536];
        loop {
            let count = file
                .read(&mut buf)
                .map_err(|_| VerifyError::Modified(name.to_owned()))?;
            if count == 0 {
                break;
            }
            size += count as u64;
            if size > entry.byte_count {
                return Err(VerifyError::Modified(name.to_owned()));
            }
            hash.update(&buf[..count]);
        }
        if size != entry.byte_count || hex::encode(hash.finalize()) != entry.sha256 {
            return Err(VerifyError::Modified(name.to_owned()));
        }
        Ok(())
    }
}

/// Check the complete package before returning any report. A supplied reference
/// requires a single included original matching both the version and digest.
pub fn verify(folder: &Path, expected: Option<&str>) -> Result<Report> {
    let expected = expected.map(reference).transpose()?;
    let package = Package::open(folder)?;
    let mut seen = HashSet::new();
    let mut report = Report::default();
    for (index, entry) in package.manifest()?.into_iter().enumerate() {
        let line = index + 1;
        if entry.manifest_version != 1 {
            return Err(VerifyError::UnsupportedVersion(line));
        }
        if !version(&entry.version_id) || !seen.insert(entry.version_id.clone()) {
            return Err(VerifyError::InvalidVersion(line));
        }
        if !digest(&entry.sha256) {
            return Err(VerifyError::InvalidRecord(line));
        }
        match entry.availability.as_str() {
            "omitted" | "expired" | "unavailable"
                if entry.file.is_none() && entry.representation.is_none() =>
            {
                report.omissions.push(Omission {
                    version_id: entry.version_id,
                    availability: entry.availability,
                });
            }
            "exported" => {
                let name = format!("{}.bin", entry.version_id);
                if entry.file.as_deref() != Some(&name)
                    || entry.representation.as_deref() != Some("original")
                {
                    return Err(VerifyError::InvalidFile(line));
                }
                package.original(&name, &entry)?;
                report.files += 1;
                if expected == Some((&entry.version_id, &entry.sha256)) {
                    report.matched = Some(entry.version_id);
                }
            }
            _ => return Err(VerifyError::InvalidFile(line)),
        }
    }
    // Every counted original was present and unique. No other payload belongs
    // in the directory. Legacy verify.py is optional and never consulted.
    let payloads = package
        .files
        .keys()
        .filter(|name| {
            !matches!(
                name.as_str(),
                "manifest.jsonl" | "COMPLETE" | "verify.py" | ".DS_Store"
            )
        })
        .count();
    if payloads != report.files {
        return Err(VerifyError::UnexpectedFile);
    }
    package.unchanged(folder)?;
    if expected.is_some() && report.matched.is_none() {
        return Err(VerifyError::NoMatch);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_pinned_package_cannot_be_replaced_before_reporting_success() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("package");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("COMPLETE"), []).unwrap();
        let package = Package::open(&folder).unwrap();
        fs::rename(&folder, temp.path().join("moved")).unwrap();
        fs::create_dir(&folder).unwrap();
        assert_eq!(package.unchanged(&folder), Err(VerifyError::Changed));
    }
}
