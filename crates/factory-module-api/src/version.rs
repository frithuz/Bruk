//! The module API version a module is built against.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The module API version this crate defines. Every [`ModuleManifest`](crate::ModuleManifest)
/// built with [`ModuleManifest::new`](crate::ModuleManifest::new) records it.
pub const API_VERSION: ApiVersion = ApiVersion::new(0, 4);

/// A module API version, `major.minor`.
///
/// Minor versions only add to the API (new contribution points, services, defaulted fields and
/// `#[non_exhaustive]` variants). A major version may change or remove things.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ApiVersion {
    pub major: u16,
    pub minor: u16,
}

impl ApiVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    /// Whether a host offering `self` can load a module built against `module`: the major
    /// versions match and the module's minor version isn't newer than the host's.
    pub const fn supports(self, module: ApiVersion) -> bool {
        module.major == self.major && module.minor <= self.minor
    }

    /// [`ApiVersion::supports`], as a `Result` that says what didn't match.
    pub fn check_supports(self, module: ApiVersion) -> Result<(), ApiVersionMismatch> {
        if self.supports(module) {
            Ok(())
        } else {
            Err(ApiVersionMismatch { host: self, module })
        }
    }
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A module built against an API version the host doesn't offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("the module needs module API {module}, but this Bruk offers {host}")]
pub struct ApiVersionMismatch {
    pub host: ApiVersion,
    pub module: ApiVersion,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_load_modules_of_the_same_major_and_an_older_or_equal_minor() {
        let host = ApiVersion::new(0, 3);
        assert!(host.supports(ApiVersion::new(0, 1)));
        assert!(host.supports(ApiVersion::new(0, 3)));
        assert!(!host.supports(ApiVersion::new(0, 4)));
        assert!(!host.supports(ApiVersion::new(1, 0)));
        assert!(!ApiVersion::new(1, 2).supports(ApiVersion::new(0, 1)));
    }

    #[test]
    fn a_mismatch_names_both_versions() {
        let err = ApiVersion::new(0, 1)
            .check_supports(ApiVersion::new(0, 2))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the module needs module API 0.2, but this Bruk offers 0.1"
        );
    }

    #[test]
    fn serializes_as_major_and_minor() {
        let json = serde_json::to_value(API_VERSION).unwrap();
        assert_eq!(json, serde_json::json!({ "major": 0, "minor": 4 }));
    }
}
