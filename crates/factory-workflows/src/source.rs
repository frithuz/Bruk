//! Checked writes for Git-tracked project definitions and their manifest.
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Publish a complete file only if the previous contents still match. A new
/// file (no expected source) must never replace one created in the meantime.
pub(crate) fn write_checked(
    path: &Path,
    expected_source: Option<&str>,
    source: &str,
) -> io::Result<()> {
    let conflict = || io::Error::new(io::ErrorKind::AlreadyExists, "file changed on disk");
    let verify = || match fs::read_to_string(path) {
        Ok(current) if expected_source == Some(current.as_str()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && expected_source.is_none() => Ok(()),
        Ok(_) => Err(conflict()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(conflict()),
        Err(e) => Err(e),
    };
    verify()?;
    if expected_source == Some(source) {
        return Ok(());
    }
    let tmp = path.with_file_name(format!(".bruk-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| {
        file.write_all(source.as_bytes())?;
        if expected_source.is_some() {
            file.set_permissions(fs::metadata(path)?.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        verify()?;
        if expected_source.is_some() {
            fs::rename(&tmp, path)
        } else {
            fs::hard_link(&tmp, path)
        }
    })();
    if result.is_err() || expected_source.is_none() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
