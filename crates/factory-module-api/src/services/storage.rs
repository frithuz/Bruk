//! Folders the host sets aside for a module.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Why a storage or settings call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StorageError {
    /// The module's capabilities don't cover the call.
    #[error("{reason}")]
    Denied { reason: String },
    /// A path or name that would leave the module's folder, or isn't usable as a name.
    #[error("`{path}`: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("{message}")]
    Io { message: String },
    /// Stored data that can't be read back.
    #[error("{message}")]
    Corrupt { message: String },
}

impl From<std::io::Error> for StorageError {
    fn from(err: std::io::Error) -> Self {
        Self::Io {
            message: err.to_string(),
        }
    }
}

/// The module's own folders, all under `<Bruk home>/modules/<module id>/`. The host creates them
/// on first use. Requires [`Capability::Storage`](crate::Capability::Storage).
pub trait StorageService: Send + Sync {
    /// Kept until the module is removed: installed agent versions, a private `CODEX_HOME` or
    /// `GEMINI_HOME` (`.../data/`).
    fn data_dir(&self) -> Result<PathBuf, StorageError>;

    /// Rebuildable: downloaded archives, cached registry JSON, a pnpm store (`.../cache/`). The
    /// host may clear it.
    fn cache_dir(&self) -> Result<PathBuf, StorageError>;

    /// Creates a new, empty folder in the module's scratch area. `prefix` starts its name and
    /// can't contain path separators or `..`.
    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, StorageError>;
}
