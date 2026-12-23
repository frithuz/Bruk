//! The project text files an agent's `include_files` names.
//!
//! They're read with the definitions that name them, from the same checkout, and kept in the
//! catalog. So a run keeps the text it started with, and a chat turn gets the text of the
//! definitions it was sent with, as with attached skills.

use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{self, Read},
    path::{Component, Path},
    sync::Arc,
};

use cap_primitives::fs as at;
use serde::Serialize;

/// The longest file an agent can include.
pub const MAX_INCLUDED_FILE_BYTES: u64 = 256 * 1024;
/// The most files one agent can include, with its bases'.
pub const MAX_INCLUDED_FILES: usize = 32;

/// Why a file an agent includes has no text to give.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IncludedFileError {
    #[error(
        "it isn't a path inside the project. Use one from the project folder, like docs/style.md"
    )]
    InvalidPath,
    #[error("there's no file there")]
    Missing,
    #[error("it leads outside the project")]
    OutsideProject,
    #[error("it isn't a file")]
    NotAFile,
    #[error("it isn't UTF-8 text")]
    NotText,
    #[error("it's over {} KiB", MAX_INCLUDED_FILE_BYTES / 1024)]
    TooLarge,
    #[error("an agent can include {MAX_INCLUDED_FILES} files at most, with its bases'")]
    TooMany,
    #[error("it can't be read: {0}")]
    Unreadable(String),
}

/// `path` as one path from the project folder: `./docs//style.md` is `docs/style.md`. Refuses
/// one that starts anywhere else, goes up, or is inside `.git`.
pub fn normalize_included_path(path: &str) -> Result<String, IncludedFileError> {
    let mut parts = Vec::new();
    for part in Path::new(path.trim()).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) => {
                let name = name.to_str().ok_or(IncludedFileError::InvalidPath)?;
                if name.contains(['\\', '\0', '\n', '\r']) || name.eq_ignore_ascii_case(".git") {
                    return Err(IncludedFileError::InvalidPath);
                }
                parts.push(name);
            }
            _ => return Err(IncludedFileError::InvalidPath),
        }
    }
    if parts.is_empty() {
        return Err(IncludedFileError::InvalidPath);
    }
    Ok(parts.join("/"))
}

/// A file an agent includes, and which agent of its chain names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IncludedFileRef {
    /// From the project folder. As it was written when it isn't a path Bruk can use.
    pub path: String,
    /// The canonical id of the agent that names it: the first, when several do.
    pub agent: String,
}

/// The text of the files read for some agents, by normalized path.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct IncludedFiles(BTreeMap<String, Result<Arc<str>, IncludedFileError>>);

/// Sizes only: what this holds must not reach a log.
impl fmt::Debug for IncludedFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(
                self.0
                    .iter()
                    .map(|(path, file)| (path, file.as_ref().map(|text| text.len()))),
            )
            .finish()
    }
}

impl IncludedFiles {
    /// Reads `paths` in the checkout `root`. A path that can't be used keeps the reason.
    pub fn read<'a>(root: &Path, paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut files = BTreeMap::new();
        let mut dir = None;
        for path in paths {
            let Ok(path) = normalize_included_path(path) else {
                continue;
            };
            if files.contains_key(&path) {
                continue;
            }
            let dir = dir.get_or_insert_with(|| {
                at::open_ambient_dir(root, cap_primitives::ambient_authority())
            });
            let text = match dir {
                Ok(dir) => read(dir, Path::new(&path)),
                Err(err) => Err(IncludedFileError::Unreadable(err.kind().to_string())),
            };
            files.insert(path, text);
        }
        Self(files)
    }

    /// The text of the file at `path`.
    pub fn text(&self, path: &str) -> Result<&str, IncludedFileError> {
        match self.0.get(&normalize_included_path(path)?) {
            Some(Ok(text)) => Ok(text),
            Some(Err(err)) => Err(err.clone()),
            None => Err(IncludedFileError::Unreadable("it wasn't loaded".to_owned())),
        }
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Opens `path` below `dir`. A link is followed only as far as it stays below `dir`.
fn read(dir: &File, path: &Path) -> Result<Arc<str>, IncludedFileError> {
    let mut options = at::OpenOptions::new();
    options.read(true);
    // A pipe must not hold up loading the project.
    #[cfg(unix)]
    at::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = at::open(dir, path, &options).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => IncludedFileError::Missing,
        io::ErrorKind::PermissionDenied if err.raw_os_error().is_none() => {
            IncludedFileError::OutsideProject
        }
        io::ErrorKind::IsADirectory => IncludedFileError::NotAFile,
        kind => IncludedFileError::Unreadable(kind.to_string()),
    })?;
    let unreadable = |err: io::Error| IncludedFileError::Unreadable(err.kind().to_string());
    if !file.metadata().map_err(unreadable)?.is_file() {
        return Err(IncludedFileError::NotAFile);
    }
    let mut bytes = Vec::new();
    file.take(MAX_INCLUDED_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_INCLUDED_FILE_BYTES {
        return Err(IncludedFileError::TooLarge);
    }
    let text = String::from_utf8(bytes).map_err(|_| IncludedFileError::NotText)?;
    if text.contains('\0') {
        return Err(IncludedFileError::NotText);
    }
    // As definition files are read.
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    Ok(text.into())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn text_of(root: &Path, path: &str) -> Result<String, IncludedFileError> {
        IncludedFiles::read(root, [path])
            .text(path)
            .map(str::to_owned)
    }

    #[test]
    fn a_path_has_to_stay_in_the_project() {
        for (path, normal) in [
            ("docs/style.md", "docs/style.md"),
            (" ./docs//style.md ", "docs/style.md"),
            ("docs/./style.md", "docs/style.md"),
            (".agents/notes.md", ".agents/notes.md"),
        ] {
            assert_eq!(normalize_included_path(path).as_deref(), Ok(normal));
        }
        for path in [
            "",
            ".",
            "/etc/passwd",
            "../secrets.md",
            "docs/../../secrets.md",
            "docs/../style.md",
            ".git/config",
            "vendor/.GIT/config",
            "docs\\style.md",
            "a\nb.md",
        ] {
            assert_eq!(
                normalize_included_path(path),
                Err(IncludedFileError::InvalidPath),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_file_that_cant_be_used_says_why() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(
            root.join("docs/style.md"),
            "\u{feff}Be brief.\r\nThen stop.\n",
        )
        .unwrap();
        fs::write(root.join("empty.md"), "").unwrap();
        fs::write(root.join("latin1.txt"), b"caf\xe9").unwrap();
        fs::write(root.join("image.bin"), b"a\0b").unwrap();
        let limit = MAX_INCLUDED_FILE_BYTES as usize;
        fs::write(root.join("full.md"), "a".repeat(limit)).unwrap();
        fs::write(root.join("over.md"), "a".repeat(limit + 1)).unwrap();

        assert_eq!(
            text_of(root, "docs/style.md").unwrap(),
            "Be brief.\nThen stop.\n"
        );
        // Empty is what the file says, not a failure.
        assert_eq!(text_of(root, "empty.md").unwrap(), "");
        assert_eq!(text_of(root, "full.md").unwrap().len(), limit);
        for (path, expected) in [
            ("docs/gone.md", IncludedFileError::Missing),
            ("docs/style.md/more", IncludedFileError::Missing),
            ("docs", IncludedFileError::NotAFile),
            ("latin1.txt", IncludedFileError::NotText),
            ("image.bin", IncludedFileError::NotText),
            ("over.md", IncludedFileError::TooLarge),
            ("../style.md", IncludedFileError::InvalidPath),
        ] {
            assert_eq!(text_of(root, path), Err(expected), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_only_inside_the_project() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        fs::write(temp.path().join("secret.md"), "secret").unwrap();
        fs::write(root.join("AGENTS.md"), "Rules.").unwrap();
        symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
        symlink("../secret.md", root.join("up.md")).unwrap();
        symlink(temp.path().join("secret.md"), root.join("absolute.md")).unwrap();
        symlink(temp.path(), root.join("folder")).unwrap();

        assert_eq!(text_of(&root, "CLAUDE.md").unwrap(), "Rules.");
        for path in ["up.md", "absolute.md", "folder/secret.md"] {
            assert_eq!(
                text_of(&root, path),
                Err(IncludedFileError::OutsideProject),
                "{path}"
            );
        }
    }

    #[test]
    fn the_text_of_a_file_stays_out_of_debug_output() {
        let temp = TempDir::new().unwrap();
        fs::write(temp.path().join("a.md"), "private words").unwrap();
        let files = IncludedFiles::read(temp.path(), ["a.md", "b.md"]);
        let shown = format!("{files:?}");
        assert!(!shown.contains("private"), "{shown}");
        assert!(
            shown.contains("a.md") && shown.contains("Missing"),
            "{shown}"
        );
    }
}
