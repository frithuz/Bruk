//! Installing agents from the ACP Registry, and the versions kept for rolling back.
//!
//! [`BinaryAgentInstaller`] does everything an agent module needs for an agent the registry
//! distributes as a binary archive (Claude's `claude-acp`, Antigravity's `antigravity-acp`): the
//! [`InstallStatus`](factory_module_api::agent::InstallStatus) with the first-launch download
//! preview, installing and updating with progress, pinning and rolling back, and the command to
//! start the current version. [`VersionStore`] keeps the versions side by side, and works for
//! agents installed some other way (from npm, say) too.
//!
//! The module's data folder holds:
//!
//! ```text
//! <data>/
//! ├── install-state.json   current, previous and pinned versions, and how to start each
//! └── versions/<version>/  each version, unpacked whole so sibling files stay together
//! ```
//!
//! Archives are downloaded to `<cache>/downloads/` and removed once unpacked.

mod binary;
mod error;
mod store;

pub use binary::{
    AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec, DEFAULT_MAX_DOWNLOAD_BYTES, DOWNLOADS_DIR,
};
pub use error::InstallError;
pub use store::{
    InstallState, InstalledVersion, STATE_FILE, StagingDir, VERSIONS_DIR, VersionLease,
    VersionStore,
};
