//! Undo operates relative to open directories. Each lookup after opening the working directory
//! takes a single name, so a concurrent replacement of a parent with a link can't redirect it.

use std::collections::hash_map::RandomState;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path};

use cap_primitives::fs as at;

use super::{
    AgentSettingsChange, ChangedSettingsFile, Kept, MAX_KEPT_FILE_BYTES, Seen, SettingsFileContent,
    file_diff, file_mode, is_agent_settings_path, same,
};
use crate::util::metadata_is_executable;

impl AgentSettingsChange {
    /// Removes files added by the turn and restores the saved ones. Reports each problem so
    /// callers can keep the change pending. Unchecked files have no entry to undo.
    pub fn undo(&self, working_dir: &Path) -> Result<(), String> {
        if self.files.is_empty() {
            return Ok(());
        }
        let root = open_root(working_dir).map_err(|err| {
            format!(
                "couldn't open working directory `{}`: {err}",
                working_dir.display()
            )
        })?;
        let mut problems = Vec::new();
        // Remove recorded additions first, including a file or link that replaced a directory.
        let added = self.files.iter().filter(|file| file.before.is_none());
        let saved = self.files.iter().filter(|file| file.before.is_some());
        let hasher = RandomState::new();
        for file in added.chain(saved) {
            // An earlier Undo that the run didn't go on with put it back already. Anything that
            // can't be told for sure is undone, which says what is in the way (BRUK-924).
            if self.is_as_before(&root, file, &hasher).unwrap_or(false) {
                continue;
            }
            if let Err(problem) = undo_file(&root, file) {
                problems.push(problem);
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(self.with_limit_notes(problems.join("; ")))
        }
    }

    /// The changed files that aren't in `dir` as they were before the change. Leaves out those Bruk
    /// kept no copy of, which [`Self::undo`] reports. Follows no link within `dir`, and a path it
    /// can't look at is an error: only one that is surely absent counts as absent.
    pub fn differing_in(&self, dir: &Path) -> Result<Vec<&str>, String> {
        let root = open_root(dir).map_err(|err| format!("couldn't open a folder: {err}"))?;
        let hasher = RandomState::new();
        let mut differing = Vec::new();
        for file in &self.files {
            if !file
                .before
                .as_ref()
                .is_none_or(SettingsFileContent::is_kept)
            {
                continue;
            }
            if !self
                .is_as_before(&root, file, &hasher)
                .map_err(|err| format!("couldn't check `{}`: {err}", file.path))?
            {
                differing.push(file.path.as_str());
            }
        }
        Ok(differing)
    }

    /// Files confirmed restored after an incomplete Undo. Check each file
    /// against the entire change, since it can also restore a parent link.
    pub fn restored_paths(&self, dir: &Path) -> Vec<&str> {
        let Ok(root) = open_root(dir) else {
            return Vec::new();
        };
        let hasher = RandomState::new();
        self.files
            .iter()
            .filter(|file| self.is_as_before(&root, file, &hasher).unwrap_or(false))
            .map(|file| file.path.as_str())
            .collect()
    }

    /// Whether `file`, one of this change's, is under `root` as it was before the change. Never for
    /// one Bruk kept no copy of.
    fn is_as_before(
        &self,
        root: &File,
        file: &ChangedSettingsFile,
        hasher: &RandomState,
    ) -> io::Result<bool> {
        if !file
            .before
            .as_ref()
            .is_none_or(SettingsFileContent::is_kept)
        {
            return Ok(false);
        }
        let was = file.before.as_ref().and_then(SettingsFileContent::seen);
        match look_at(root, &file.path) {
            Ok(now) => Ok(same(was.as_ref(), now.as_ref(), hasher)),
            // The change had a folder with this file in place of a link, and the link is back.
            Err(_) if file.before.is_none() && self.parent_is_back(root, file, hasher) => Ok(true),
            Err(err) => Err(err),
        }
    }

    /// Whether what this change had replaced with a folder that `file` was added in is back.
    fn parent_is_back(
        &self,
        root: &File,
        file: &ChangedSettingsFile,
        hasher: &RandomState,
    ) -> bool {
        self.files.iter().any(|parent| {
            parent.path != file.path
                && Path::new(&file.path).starts_with(&parent.path)
                && parent
                    .before
                    .as_ref()
                    .and_then(SettingsFileContent::seen)
                    .is_some_and(|was| {
                        look_at(root, &parent.path)
                            .is_ok_and(|now| same(Some(&was), now.as_ref(), hasher))
                    })
        })
    }

    /// Goes by what `dir` holds now, once something other than the turn changed it there, such as a
    /// merge: leaves out each file that is as it was before the change, and shows how each other one
    /// differs from that. A file that can't be compared stays as it is here.
    pub fn refresh(&mut self, dir: &Path, redact: impl Fn(&str) -> String) {
        let Ok(root) = open_root(dir) else { return };
        let hasher = RandomState::new();
        self.files.retain_mut(|file| {
            if !file
                .before
                .as_ref()
                .is_none_or(SettingsFileContent::is_kept)
            {
                return true;
            }
            let was = file.before.as_ref().and_then(SettingsFileContent::seen);
            let Ok(now) = look_at(&root, &file.path) else {
                return true;
            };
            if same(was.as_ref(), now.as_ref(), &hasher) {
                return false;
            }
            file.diff = file_diff(&file.path, was.as_ref(), now.as_ref(), &redact);
            true
        });
    }
}

/// What is at `path` under `root`. `None` when nothing is, or only a folder.
fn look_at(root: &File, path: &str) -> io::Result<Option<Seen>> {
    let relative = Path::new(path);
    if !is_undo_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it isn't a path Bruk puts back",
        ));
    }
    let stat = |dir: &File, name: &Path| match at::stat(dir, name, at::FollowSymlinks::No) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    };
    let mut dir = root.try_clone()?;
    for component in relative
        .parent()
        .expect("validated settings path")
        .components()
    {
        let name = Path::new(component.as_os_str());
        match stat(&dir, name)? {
            Some(meta) if meta.is_symlink() => {
                return Err(io::Error::other(format!(
                    "parent `{}` is a symbolic link",
                    name.display()
                )));
            }
            Some(meta) if meta.is_dir() => dir = at::open_dir_nofollow(&dir, name)?,
            _ => return Ok(None),
        }
    }
    let name = Path::new(relative.file_name().expect("validated settings path"));
    let Some(meta) = stat(&dir, name)? else {
        return Ok(None);
    };
    if meta.is_symlink() {
        return at::read_link_contents(&dir, name).map(|target| Some(Seen::Link(target)));
    }
    if meta.is_dir() {
        return Ok(None);
    }
    if !meta.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    let mut options = at::OpenOptions::new();
    options
        .read(true)
        ._cap_fs_ext_follow(at::FollowSymlinks::No);
    #[cfg(unix)]
    at::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = at::open(&dir, name, &options)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("the settings file changed during review"));
    }
    // A file can grow between checking its size and reading it. Keep the
    // same bound as a snapshot, even when a writer is still appending.
    let mut bytes = Vec::new();
    if meta.len() <= MAX_KEPT_FILE_BYTES {
        file.take(MAX_KEPT_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    }
    let len = meta.len().max(bytes.len() as u64);
    let content = if len > MAX_KEPT_FILE_BYTES {
        Kept::Fingerprint { len, hash: 0 }
    } else {
        Kept::Whole(bytes)
    };
    Ok(Some(Seen::File {
        content,
        executable: metadata_is_executable(&meta),
        mode: file_mode(&meta),
    }))
}

fn is_undo_path(path: &str) -> bool {
    is_agent_settings_path(path)
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(unix)]
fn open_root(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_root(path: &Path) -> io::Result<File> {
    at::open_ambient_dir(path, cap_primitives::ambient_authority())
}

fn undo_file(root: &File, file: &ChangedSettingsFile) -> Result<(), String> {
    if matches!(file.before, Some(SettingsFileContent::Sensitive)) {
        return Err(format!(
            "`{}` contained a credential. Bruk kept no undo copy. Restore the file manually.",
            file.path
        ));
    }
    let relative = Path::new(&file.path);
    if !is_undo_path(&file.path) {
        return Err(format!("`{}` isn't a path Bruk puts back", file.path));
    }
    if matches!(file.before, Some(SettingsFileContent::TooLarge)) {
        return Err(format!(
            "`{}` was too large for Bruk to keep a copy of, so it's left as it is",
            file.path
        ));
    }
    if matches!(file.before, Some(SettingsFileContent::Merged)) {
        return Err(format!(
            "`{}` was merged from changes of more than one lane that were kept before this one, so Bruk has no single version to put back. Edit the file yourself, then keep the change",
            file.path
        ));
    }
    let name = Path::new(relative.file_name().expect("validated settings path"));
    let result =
        open_parent(root, relative, file.before.is_some()).and_then(|parent| match &file.before {
            Some(content) => put_back(&parent, name, content),
            None => at::remove_file(&parent, name),
        });
    match result {
        Ok(()) => Ok(()),
        Err(err) if file.before.is_none() && err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            let action = if file.before.is_some() {
                "put back"
            } else {
                "remove"
            };
            Err(format!("couldn't {action} `{}`: {err}", file.path))
        }
    }
}

fn open_parent(root: &File, relative: &Path, create: bool) -> io::Result<File> {
    let mut dir = root.try_clone()?;
    for component in relative
        .parent()
        .expect("validated settings path")
        .components()
    {
        let name = Path::new(component.as_os_str());
        let opened = match at::open_dir_nofollow(&dir, name) {
            Err(err) if create && err.kind() == io::ErrorKind::NotFound => {
                match at::create_dir(&dir, name, &at::DirOptions::new()) {
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    result => result?,
                }
                at::open_dir_nofollow(&dir, name)
            }
            result => result,
        };
        dir = opened.map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "couldn't open parent `{}` without following symbolic links: {err}",
                    name.display()
                ),
            )
        })?;
    }
    Ok(dir)
}

fn put_back(parent: &File, name: &Path, content: &SettingsFileContent) -> io::Result<()> {
    match at::stat(parent, name, at::FollowSymlinks::No) {
        Ok(meta) if meta.is_dir() => remove_empty_tree(parent, name)?,
        Ok(_) => at::remove_file(parent, name)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    match content {
        SettingsFileContent::Text {
            text,
            executable,
            mode,
        } => write_file(parent, name, text.as_bytes(), *executable, *mode),
        SettingsFileContent::Bytes {
            bytes,
            executable,
            mode,
        } => write_file(parent, name, bytes, *executable, *mode),
        #[cfg(unix)]
        SettingsFileContent::Link { target } => at::symlink_contents(target, parent, name),
        #[cfg(not(unix))]
        SettingsFileContent::Link { .. } => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symbolic links can't be made here",
        )),
        SettingsFileContent::TooLarge
        | SettingsFileContent::Sensitive
        | SettingsFileContent::Merged => {
            unreachable!("reported before restoring")
        }
    }
}

/// A turn can replace a file with a nested directory. After removing the recorded additions,
/// only empty directories may be cleared to make room. An unchecked file keeps its directory.
fn remove_empty_tree(parent: &File, name: &Path) -> io::Result<()> {
    let dir = at::open_dir_nofollow(parent, name)?;
    for entry in at::read_base_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                "the folder contains a file outside this Undo",
            ));
        }
        remove_empty_tree(&dir, Path::new(&entry.file_name()))?;
    }
    at::remove_dir(parent, name)
}

fn write_file(
    parent: &File,
    name: &Path,
    bytes: &[u8],
    executable: bool,
    mode: Option<u32>,
) -> io::Result<()> {
    let mut options = at::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        at::OpenOptionsExt::mode(&mut options, mode & 0o777);
    }
    let mut file = at::open(parent, name, &options)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let wanted = match mode {
            Some(mode) => mode & 0o777,
            None => {
                // Older records kept only whether the file was executable.
                let created = file.metadata()?.permissions().mode() & 0o777;
                if executable {
                    created | ((created & 0o444) >> 2)
                } else {
                    created & !0o111
                }
            }
        };
        file.set_permissions(std::fs::Permissions::from_mode(wanted))?;
    }
    #[cfg(not(unix))]
    let _ = (executable, mode);
    Ok(())
}
