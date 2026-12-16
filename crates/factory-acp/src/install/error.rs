//! Why an install failed.

use factory_module_api::{
    ModuleError,
    services::{HttpError, ProcessError, StorageError},
};

use crate::{archive::UnpackError, registry::RegistryError};

/// Why installing, pinning or rolling back an agent failed. [`InstallError::is_retryable`] says
/// whether trying again might work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InstallError {
    #[error(transparent)]
    Registry(RegistryError),
    #[error("the ACP Registry doesn't list `{id}`")]
    NotInRegistry { id: String },
    #[error("Bruk can't install agents on {os} ({arch})")]
    UnsupportedHost { os: String, arch: String },
    #[error("{name} isn't available for {platform}")]
    NoBuildForPlatform { name: String, platform: String },
    #[error(
        "the ACP Registry gives no SHA-256 for {name}'s {platform} download, so Bruk won't install it"
    )]
    MissingChecksum { name: String, platform: String },
    #[error("the ACP Registry's entry for {name} can't be used: {reason}")]
    InvalidEntry { name: String, reason: String },
    #[error("{source_name} offers {name} {latest}, not {requested}")]
    VersionUnavailable {
        source_name: String,
        name: String,
        requested: String,
        latest: String,
    },
    /// What was asked for isn't one whole version: a range, a tag or part of a version, which npm
    /// would turn into some version of its own choosing.
    #[error(
        "`{requested}` isn't an exact version of {name}. Give the whole version, such as 1.2.3."
    )]
    InexactVersion { name: String, requested: String },
    #[error("{name} {version} isn't installed")]
    VersionNotInstalled { name: String, version: String },
    #[error("there's no earlier version of {name} to roll back to")]
    NoRollbackVersion { name: String },
    #[error("couldn't download {name}: {error}")]
    Download { name: String, error: HttpError },
    #[error(
        "the download of {name} doesn't match the ACP Registry's SHA-256 (expected {expected}, got {actual})"
    )]
    ChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    #[error("couldn't unpack {name}: {error}")]
    Unpack { name: String, error: UnpackError },
    #[error("{name}'s download has no `{command}` to run")]
    MissingCommand { name: String, command: String },
    /// A download that doesn't match the checksum published beside it (nodejs.org's
    /// `SHASUMS256.txt`, the npm registry's integrity hash).
    #[error("the download of {name} doesn't match {reference} (expected {expected}, got {actual})")]
    VerificationFailed {
        name: String,
        reference: String,
        expected: String,
        actual: String,
    },
    /// A package's `engines` don't accept the Node.js it would run on.
    #[error("{name} {version} doesn't accept Node.js {node_version}: {detail}")]
    UnsupportedNode {
        name: String,
        version: String,
        node_version: String,
        detail: String,
    },
    #[error("pnpm couldn't install {name}: {message}")]
    PackageManager {
        name: String,
        message: String,
        retryable: bool,
    },
    /// Node.js or pnpm can't be found, downloaded or run.
    #[error("{message}")]
    Runtime { message: String, retryable: bool },
    #[error(transparent)]
    Module(ModuleError),
    #[error("cancelled")]
    Cancelled,
}

impl InstallError {
    /// A failed download, or [`InstallError::Cancelled`] when it was cancelled.
    pub fn download(name: impl Into<String>, error: HttpError) -> Self {
        match error {
            HttpError::Cancelled => Self::Cancelled,
            error => Self::Download {
                name: name.into(),
                error,
            },
        }
    }

    /// A failed unpack, or [`InstallError::Cancelled`] when it was cancelled.
    pub fn unpack(name: impl Into<String>, error: UnpackError) -> Self {
        match error {
            UnpackError::Cancelled => Self::Cancelled,
            error => Self::Unpack {
                name: name.into(),
                error,
            },
        }
    }

    /// Whether installing again might work: the network, the disk, or a download that went
    /// wrong, rather than something about the registry's entry or this Mac.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Registry(_)
            | Self::ChecksumMismatch { .. }
            | Self::VerificationFailed { .. }
            | Self::Cancelled => true,
            Self::PackageManager { retryable, .. } | Self::Runtime { retryable, .. } => *retryable,
            Self::Download { error, .. } => match error {
                HttpError::Denied { .. }
                | HttpError::InvalidUrl { .. }
                | HttpError::TooLarge { .. } => false,
                HttpError::Status { status, .. } => *status >= 500 || matches!(status, 408 | 429),
                _ => true,
            },
            Self::Unpack { error, .. } => matches!(error, UnpackError::Io { .. }),
            Self::Module(error) => !matches!(
                error,
                ModuleError::Denied { .. }
                    | ModuleError::InvalidInput { .. }
                    | ModuleError::Unsupported { .. }
                    | ModuleError::Storage {
                        error: StorageError::Denied { .. }
                    }
            ),
            _ => false,
        }
    }
}

impl From<RegistryError> for InstallError {
    fn from(err: RegistryError) -> Self {
        match err {
            RegistryError::Cancelled => Self::Cancelled,
            other => Self::Registry(other),
        }
    }
}

impl From<ModuleError> for InstallError {
    fn from(err: ModuleError) -> Self {
        if err.is_cancelled() {
            Self::Cancelled
        } else {
            Self::Module(err)
        }
    }
}

impl From<ProcessError> for InstallError {
    fn from(err: ProcessError) -> Self {
        ModuleError::from(err).into()
    }
}

impl From<StorageError> for InstallError {
    fn from(err: StorageError) -> Self {
        Self::Module(err.into())
    }
}

impl From<InstallError> for ModuleError {
    fn from(err: InstallError) -> Self {
        match err {
            InstallError::Cancelled => ModuleError::Cancelled,
            InstallError::Module(err) => err,
            other => ModuleError::other(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_trouble_is_retryable_and_bad_entries_are_not() {
        let offline = InstallError::download(
            "Claude",
            HttpError::Network {
                url: "https://github.com/x".into(),
                message: "offline".into(),
            },
        );
        assert!(offline.is_retryable());
        assert_eq!(
            offline.to_string(),
            "couldn't download Claude: couldn't reach https://github.com/x: offline"
        );
        let missing = InstallError::download(
            "Claude",
            HttpError::Status {
                url: "https://github.com/x".into(),
                status: 404,
            },
        );
        assert!(!missing.is_retryable());
        let busy = InstallError::download(
            "Claude",
            HttpError::Status {
                url: "https://github.com/x".into(),
                status: 503,
            },
        );
        assert!(busy.is_retryable());
        assert!(
            !InstallError::NoBuildForPlatform {
                name: "Claude".into(),
                platform: "darwin-aarch64".into()
            }
            .is_retryable()
        );
        assert!(
            !InstallError::from(ModuleError::from(StorageError::Denied {
                reason: "no storage".into()
            }))
            .is_retryable()
        );
        assert!(
            !InstallError::UnsupportedNode {
                name: "Codex".into(),
                version: "2.13.0".into(),
                node_version: "22.1.0".into(),
                detail: "it asks for >=24".into(),
            }
            .is_retryable()
        );
    }

    #[test]
    fn cancellation_is_recognised_wherever_it_happened() {
        assert_eq!(
            InstallError::download("Claude", HttpError::Cancelled),
            InstallError::Cancelled
        );
        assert_eq!(
            InstallError::unpack("Claude", UnpackError::Cancelled),
            InstallError::Cancelled
        );
        assert_eq!(
            InstallError::from(RegistryError::Cancelled),
            InstallError::Cancelled
        );
        assert_eq!(
            InstallError::from(ModuleError::from(HttpError::Cancelled)),
            InstallError::Cancelled
        );
        assert!(ModuleError::from(InstallError::Cancelled).is_cancelled());
    }
}
