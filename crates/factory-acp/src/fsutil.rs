//! Small file, hashing and locking helpers.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError, TryLockError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use factory_module_api::{
    CancelToken, ModuleError,
    services::{Checksum, StorageError},
};
use sha2::{Digest, Sha256, Sha512};

use crate::install::InstallError;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `mutex`, giving up when `cancel` fires.
pub(crate) fn lock_cancellable<'a, T>(
    mutex: &'a Mutex<T>,
    cancel: &CancelToken,
) -> Result<MutexGuard<'a, T>, ModuleError> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if cancel.wait_timeout(Duration::from_millis(100)) {
            return Err(ModuleError::Cancelled);
        }
    }
}

/// Seconds since the Unix epoch.
#[allow(
    clippy::disallowed_methods,
    reason = "the agent modules' clock: as module libraries they can't reach factory-types' one"
)]
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// An RFC 3339 timestamp (`"2026-11-26T10:23:26.599Z"`, as npm writes them) in seconds since the
/// Unix epoch.
pub(crate) fn parse_timestamp(text: &str) -> Option<u64> {
    let time = chrono::DateTime::parse_from_rfc3339(text.trim()).ok()?;
    u64::try_from(time.timestamp()).ok()
}

/// A moment for people, in the Mac's time zone (`"30 November 2026 at 10:23"`).
pub(crate) fn describe_time(unix: u64) -> String {
    use chrono::TimeZone;

    i64::try_from(unix)
        .ok()
        .and_then(|secs| chrono::Local.timestamp_opt(secs, 0).single())
        .map_or_else(
            || format!("{unix} seconds after 1970"),
            |time| time.format("%-d %B %Y at %H:%M").to_string(),
        )
}

/// Writes `bytes` to a temporary file beside `path` and renames it into place, so readers see
/// either the old contents or the new ones.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no file name"))?;
    let temporary = path.with_file_name(format!("{}.tmp", name.to_string_lossy()));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

pub(crate) fn io_error(err: io::Error) -> ModuleError {
    ModuleError::from(StorageError::from(err))
}

/// Removes a file or a folder (without following links), and says nothing if it isn't there.
pub(crate) fn remove_path(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) => Err(err),
    };
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn digest_file<D: Digest>(path: &Path, cancel: &CancelToken) -> Result<Vec<u8>, InstallError> {
    let mut file = File::open(path).map_err(io_error)?;
    let mut hasher = D::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_error(err).into()),
        };
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_vec())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of a file, in lowercase hex.
pub(crate) fn sha256_file(path: &Path, cancel: &CancelToken) -> Result<String, InstallError> {
    digest_file::<Sha256>(path, cancel).map(|digest| hex(&digest))
}

/// The algorithm and digest of a Subresource Integrity string (`"sha512-<base64>"`, as npm
/// reports), taking the strongest hash Bruk can check when it lists several.
fn parse_sri(sri: &str) -> Option<(&'static str, Vec<u8>)> {
    let mut best: Option<(&'static str, Vec<u8>)> = None;
    for entry in sri.split_whitespace() {
        let (algorithm, rest) = entry.split_once('-')?;
        let digest = rest.split('?').next().unwrap_or_default();
        let algorithm = match algorithm {
            "sha512" => "sha512",
            "sha256" => "sha256",
            _ => continue,
        };
        let Ok(digest) = base64::engine::general_purpose::STANDARD.decode(digest) else {
            continue;
        };
        if best.as_ref().is_none_or(|(chosen, _)| *chosen == "sha256") {
            best = Some((algorithm, digest));
        }
    }
    best
}

/// Checks a file against `checksum`: `Ok(Err(actual))` when it doesn't match, with what the file
/// really has, written the way `checksum` is.
pub(crate) fn verify_file(
    path: &Path,
    checksum: &Checksum,
    cancel: &CancelToken,
) -> Result<Result<(), String>, InstallError> {
    match checksum {
        Checksum::Sha256Hex(expected) => {
            let actual = sha256_file(path, cancel)?;
            Ok(if actual.eq_ignore_ascii_case(expected.trim()) {
                Ok(())
            } else {
                Err(actual)
            })
        }
        Checksum::Sri(sri) => {
            let Some((algorithm, expected)) = parse_sri(sri) else {
                return Ok(Err(format!(
                    "no SHA-512 or SHA-256 in `{sri}` to check against"
                )));
            };
            let actual = match algorithm {
                "sha512" => digest_file::<Sha512>(path, cancel)?,
                _ => digest_file::<Sha256>(path, cancel)?,
            };
            Ok(if actual == expected {
                Ok(())
            } else {
                Err(format!(
                    "{algorithm}-{}",
                    base64::engine::general_purpose::STANDARD.encode(actual)
                ))
            })
        }
        other => Ok(Err(format!("a checksum Bruk can't check ({other})"))),
    }
}

/// Whether `command` is a file inside `root` (following links), making it executable.
pub(crate) fn make_runnable(root: &Path, command: &Path) -> bool {
    let (Ok(root), Ok(program)) = (fs::canonicalize(root), fs::canonicalize(root.join(command)))
    else {
        return false;
    };
    if !program.starts_with(&root) || !program.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let Ok(meta) = fs::metadata(&program) else {
            return false;
        };
        let mode = meta.permissions().mode();
        if mode & 0o111 != 0o111
            && fs::set_permissions(&program, fs::Permissions::from_mode(mode | 0o755)).is_err()
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_strings_are_checked_with_their_strongest_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("package.tgz");
        fs::write(&path, b"pnpm").unwrap();
        let sha512 = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(b"pnpm"));
        let sha256 = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(b"pnpm"));
        let cancel = CancelToken::new();

        let good = Checksum::Sri(format!("sha512-{sha512}"));
        assert_eq!(verify_file(&path, &good, &cancel).unwrap(), Ok(()));
        // The SHA-512 wins over a SHA-256 listed beside it, even a wrong one.
        let both = Checksum::Sri(format!("sha256-AAAA sha512-{sha512}"));
        assert_eq!(verify_file(&path, &both, &cancel).unwrap(), Ok(()));
        let only_256 = Checksum::Sri(format!("sha256-{sha256}"));
        assert_eq!(verify_file(&path, &only_256, &cancel).unwrap(), Ok(()));

        let wrong = Checksum::Sri(format!("sha512-{sha256}"));
        assert_eq!(
            verify_file(&path, &wrong, &cancel).unwrap(),
            Err(format!("sha512-{sha512}"))
        );
        let unknown = Checksum::Sri("sha1-AAAA".into());
        assert!(verify_file(&path, &unknown, &cancel).unwrap().is_err());

        let hex = hex(&Sha256::digest(b"pnpm"));
        let upper = Checksum::Sha256Hex(hex.to_ascii_uppercase());
        assert_eq!(verify_file(&path, &upper, &cancel).unwrap(), Ok(()));
    }

    #[test]
    fn npm_timestamps_read_as_unix_seconds() {
        assert_eq!(
            parse_timestamp("2026-11-26T10:23:26.599Z"),
            Some(1_795_688_606)
        );
        assert_eq!(parse_timestamp("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_timestamp("yesterday"), None);
        assert_eq!(parse_timestamp("1969-12-31T23:59:59Z"), None);
    }
}
