//! Module folders under a temporary directory.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    ModuleId,
    services::{StorageError, StorageService},
};

/// A [`StorageService`] with real folders, laid out as Bruk lays them out:
/// `<root>/modules/<module id>/{data,cache,tmp}`.
#[derive(Debug)]
pub struct TempStorageService {
    root: PathBuf,
    next: AtomicU64,
}

impl TempStorageService {
    /// Folders for `module_id` under `bruk_home` (a temporary directory in tests).
    pub fn new(bruk_home: impl AsRef<Path>, module_id: &ModuleId) -> Self {
        Self {
            root: bruk_home.as_ref().join("modules").join(module_id.as_str()),
            next: AtomicU64::new(0),
        }
    }

    /// `<bruk home>/modules/<module id>`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where [`StorageService::data_dir`] is, whether or not it exists yet.
    pub fn data_root(&self) -> PathBuf {
        self.root.join("data")
    }

    /// Where [`StorageService::cache_dir`] is, whether or not it exists yet.
    pub fn cache_root(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Where [`StorageService::create_temp_dir`] creates folders.
    pub fn temp_root(&self) -> PathBuf {
        self.root.join("tmp")
    }
}

fn created(dir: PathBuf) -> Result<PathBuf, StorageError> {
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

impl StorageService for TempStorageService {
    fn data_dir(&self) -> Result<PathBuf, StorageError> {
        created(self.data_root())
    }

    fn cache_dir(&self) -> Result<PathBuf, StorageError> {
        created(self.cache_root())
    }

    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, StorageError> {
        if prefix.contains(['/', '\\']) || prefix.contains("..") || prefix.starts_with('.') {
            return Err(StorageError::InvalidPath {
                path: prefix.to_owned(),
                reason: "a temporary folder's prefix can't contain path separators or `..`, or start with `.`".to_owned(),
            });
        }
        let temp = created(self.temp_root())?;
        loop {
            let dir = temp.join(format!(
                "{prefix}{}",
                self.next.fetch_add(1, Ordering::SeqCst)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}
