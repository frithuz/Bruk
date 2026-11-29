//! Installing agents from the ACP Registry, and the versions kept for rolling back.
//!
//! [`BinaryAgentInstaller`] does everything an agent module needs for an agent the registry
//! distributes as a binary archive (Claude's `claude-acp`, Antigravity's `antigravity-acp`): the
//! [`InstallStatus`](factory_module_api::agent::InstallStatus) with the first-launch download
//! preview, installing and updating with progress, pinning and rolling back, and the command to
//! start the current version. [`NpmAgentInstaller`] does the same for an agent the registry
//! distributes only as an npm package (Codex's `codex-acp`), installing it with pnpm and running
//! it with Node.js from a [`Toolchain`](crate::toolchain::Toolchain). [`VersionStore`] keeps the
//! versions side by side.
//!
//! The module's data folder holds:
//!
//! ```text
//! <data>/
//! ├── install-state.json   current, previous and pinned versions, and how to start each
//! └── versions/<version>/  each version: an unpacked archive, or an npm install with its
//!                          package.json, pnpm-workspace.yaml, pnpm-lock.yaml and node_modules/
//! ```
//!
//! Archives are downloaded to `<cache>/downloads/` and removed once unpacked.

mod activity;
mod binary;
mod error;
mod npm;
mod store;

pub use binary::{
    AgentLaunch, BinaryAgentInstaller, BinaryAgentSpec, DEFAULT_MAX_DOWNLOAD_BYTES, DOWNLOADS_DIR,
};
pub use error::InstallError;
pub use npm::{
    DEFAULT_NPM_INSTALL_TIMEOUT_SECS, NODE_DOWNLOAD_ESTIMATE_BYTES, NodeCheck, NpmAgentInstaller,
    NpmAgentSpec, NpmComponent, PNPM_DOWNLOAD_ESTIMATE_BYTES, RUNTIME_SECTION, VERSIONS_SECTION,
};
pub use store::{
    InstallState, InstalledVersion, STATE_FILE, StagingDir, VERSIONS_DIR, VersionLease,
    VersionStore,
};
