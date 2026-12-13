//! Undo operates relative to open directories. Each lookup after opening the working directory
//! takes a single name, so a concurrent replacement of a parent with a link can't redirect it.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Component, Path};

use cap_primitives::fs as at;

use super::{
    AgentSettingsChange, ChangedSettingsFile, SettingsFileContent, is_agent_settings_path,
};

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
        for file in added.chain(saved) {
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
    if !is_agent_settings_path(&file.path)
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!("`{}` isn't a path Bruk puts back", file.path));
    }
    if matches!(file.before, Some(SettingsFileContent::TooLarge)) {
        return Err(format!(
            "`{}` was too large for Bruk to keep a copy of, so it's left as it is",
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
        SettingsFileContent::TooLarge | SettingsFileContent::Sensitive => {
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
