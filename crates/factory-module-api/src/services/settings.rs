//! The module's own settings, stored by the host.

use serde::{Deserialize, Serialize};

use super::StorageError;
use crate::settings::SettingsMap;

/// Whose settings: the whole app's, or one project's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", content = "project_id", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SettingsScope {
    Global,
    /// A project, by Bruk's project id.
    Project(u64),
}

/// Stores a module's settings in Bruk's database, separately for each module and
/// [`SettingsScope`]. Requires [`Capability::Settings`](crate::Capability::Settings).
///
/// The host also saves what people enter on the module's settings pages (see
/// [`SettingsSchema`](crate::settings::SettingsSchema)) here, so modules read those values with
/// [`SettingsStore::load`].
pub trait SettingsStore: Send + Sync {
    /// Everything stored for `scope`; empty if nothing is.
    fn load(&self, scope: SettingsScope) -> Result<SettingsMap, StorageError>;

    /// Replaces everything stored for `scope`.
    fn save(&self, scope: SettingsScope, values: &SettingsMap) -> Result<(), StorageError>;
}
