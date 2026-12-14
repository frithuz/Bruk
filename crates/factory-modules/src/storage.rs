//! Each module's own folders: `<Bruk home>/modules/<module id>/{data,cache,tmp}`.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use factory_module_api::{
    ModuleId,
    services::{StorageError, StorageService},
};

/// [`StorageService`] for one module. Paths it hands out are canonical (symlinks resolved), since
/// agents compare them literally: Claude names its Keychain item after a hash of its config
/// folder, and Codex only trusts a project by its canonical path.
pub(crate) struct HostStorageService {
    root: PathBuf,
}

impl HostStorageService {
    pub(crate) fn new(modules_dir: &Path, module_id: &ModuleId) -> Self {
        Self {
            root: modules_dir.join(module_id.as_str()),
        }
    }

    fn folder(&self, name: &str) -> Result<PathBuf, StorageError> {
        let modules = self.root.parent().expect("module root has a parent");
        private_directory(modules)?;
        private_directory(&self.root)?;
        let dir = self.root.join(name);
        private_directory(&dir)?;
        Ok(dir.canonicalize()?)
    }

    /// `destination` as a canonical path, if it is inside the module's data or cache folder.
    /// The file itself doesn't have to exist yet; folders that don't exist are allowed too, but
    /// `..` isn't.
    pub(crate) fn resolve_writable(&self, destination: &Path) -> Result<PathBuf, StorageError> {
        let roots = [self.folder("data")?, self.folder("cache")?];
        let resolved = resolve_within(&roots, destination)?;
        Ok(resolved)
    }
}

/// Create one directory at a time. An alias must fail before any child entry is created.
pub(crate) fn private_directory(dir: &Path) -> Result<(), StorageError> {
    if let Err(err) = fs::create_dir(dir)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err.into());
    }
    if fs::symlink_metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(invalid(
            dir,
            "module storage must be a directory inside this profile",
        ))
    }
}

fn invalid(path: &Path, reason: &str) -> StorageError {
    StorageError::InvalidPath {
        path: path.display().to_string(),
        reason: reason.to_owned(),
    }
}

/// `path` with symlinks resolved as far as it exists, if that lands inside one of `roots`
/// (which must be canonical).
pub(crate) fn resolve_within(roots: &[PathBuf], path: &Path) -> Result<PathBuf, StorageError> {
    if !path.is_absolute() {
        return Err(invalid(path, "the path has to be absolute"));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(invalid(path, "the path can't contain `..`"));
    }
    let resolved = crate::policy::resolve_path(path)?;
    if roots
        .iter()
        .any(|root| resolved.starts_with(root) && resolved != *root)
    {
        Ok(resolved)
    } else {
        Err(invalid(
            path,
            "the path is outside the module's data and cache folders",
        ))
    }
}

impl StorageService for HostStorageService {
    fn data_dir(&self) -> Result<PathBuf, StorageError> {
        self.folder("data")
    }

    fn cache_dir(&self) -> Result<PathBuf, StorageError> {
        self.folder("cache")
    }

    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, StorageError> {
        if prefix.contains(['/', '\\', '\0']) || prefix.contains("..") || prefix.starts_with('.') {
            return Err(StorageError::InvalidPath {
                path: prefix.to_owned(),
                reason: "a temporary folder's prefix can't contain path separators or `..`, or start with `.`".to_owned(),
            });
        }
        let temp = self.folder("tmp")?;
        loop {
            let suffix = uuid::Uuid::new_v4().simple().to_string();
            let dir = temp.join(format!("{prefix}{}", &suffix[..12]));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage(home: &Path) -> HostStorageService {
        HostStorageService::new(&home.join("modules"), &ModuleId::from_static("bruk.codex"))
    }

    #[test]
    fn folders_live_under_the_module_and_are_canonical() {
        let home = tempfile::tempdir().unwrap();
        let storage = storage(home.path());
        let data = storage.data_dir().unwrap();
        let root = home.path().canonicalize().unwrap();
        assert_eq!(data, root.join("modules/bruk.codex/data"));
        assert_eq!(
            storage.cache_dir().unwrap(),
            root.join("modules/bruk.codex/cache")
        );
        assert!(data.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn paths_are_canonical_through_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let real = home.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let storage = storage(&link);
        assert_eq!(
            storage.data_dir().unwrap(),
            real.canonicalize().unwrap().join("modules/bruk.codex/data")
        );
    }

    #[test]
    fn temp_folders_are_new_and_prefixes_are_checked() {
        let home = tempfile::tempdir().unwrap();
        let storage = storage(home.path());
        let a = storage.create_temp_dir("probe-").unwrap();
        let b = storage.create_temp_dir("probe-").unwrap();
        assert_ne!(a, b);
        assert!(
            a.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("probe-")
        );
        assert!(
            a.starts_with(
                home.path()
                    .canonicalize()
                    .unwrap()
                    .join("modules/bruk.codex/tmp")
            )
        );
        for bad in ["../x", "a/b", ".hidden"] {
            assert!(matches!(
                storage.create_temp_dir(bad),
                Err(StorageError::InvalidPath { .. })
            ));
        }
    }

    #[test]
    fn writable_paths_must_stay_in_data_or_cache() {
        let home = tempfile::tempdir().unwrap();
        let storage = storage(home.path());
        let data = storage.data_dir().unwrap();

        let inside = storage
            .resolve_writable(&data.join("versions/1.0/agent.tar.gz"))
            .unwrap();
        assert_eq!(inside, data.join("versions/1.0/agent.tar.gz"));

        for outside in [
            data.join("../../bruk.other/data/x"),
            home.path().join("elsewhere"),
            data.clone(),
            PathBuf::from("relative/path"),
        ] {
            assert!(
                storage.resolve_writable(&outside).is_err(),
                "{} was accepted",
                outside.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_aliased_module_cannot_discover_another_profiles_data() {
        use std::os::unix::fs::symlink;
        for dir in ["modules", "modules/bruk.codex", "modules/bruk.codex/data"] {
            let home = tempfile::tempdir().unwrap();
            let sibling = tempfile::tempdir().unwrap();
            let alias = home.path().join(dir);
            fs::create_dir_all(alias.parent().unwrap()).unwrap();
            symlink(sibling.path(), alias).unwrap();
            assert!(storage(home.path()).data_dir().is_err());
            assert_eq!(sibling.path().read_dir().unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_folder_is_refused() {
        use std::os::unix::fs::symlink;

        let home = tempfile::tempdir().unwrap();
        let storage = storage(home.path());
        let data = storage.data_dir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), data.join("escape")).unwrap();
        assert!(storage.resolve_writable(&data.join("escape/file")).is_err());

        // Dangling symlink pointing outside data/cache.
        symlink(outside.path().join("new_file"), data.join("dangling")).unwrap();
        assert!(storage.resolve_writable(&data.join("dangling")).is_err());

        // Chained dangling symlink pointing outside.
        symlink(outside.path().join("chained_new"), data.join("chain_b")).unwrap();
        symlink("chain_b", data.join("chain_a")).unwrap();
        assert!(storage.resolve_writable(&data.join("chain_a")).is_err());

        // Relative dangling symlink escaping via `..`.
        symlink("../../../../outside_new", data.join("rel_escape")).unwrap();
        assert!(storage.resolve_writable(&data.join("rel_escape")).is_err());

        // Dangling symlink to a missing outside folder, traversed further.
        symlink(outside.path().join("missing_dir"), data.join("missing")).unwrap();
        assert!(
            storage
                .resolve_writable(&data.join("missing/sub/file"))
                .is_err()
        );

        // Symlink loop is refused.
        symlink("loop_b", data.join("loop_a")).unwrap();
        symlink("loop_a", data.join("loop_b")).unwrap();
        assert!(storage.resolve_writable(&data.join("loop_a")).is_err());

        // A dangling symlink staying inside `data` is allowed and resolves to its target.
        symlink("versions/1.0/agent.tar.gz", data.join("inside_link")).unwrap();
        assert_eq!(
            storage.resolve_writable(&data.join("inside_link")).unwrap(),
            data.join("versions/1.0/agent.tar.gz")
        );
    }
}
