//! The module API: what a Bruk module implements, and the services Bruk offers it.
//!
//! A module adds behaviour to Bruk through contribution points. Version 0.3 has thirteen:
//!
//! - [`agent::AgentProvider`] (`agent.provider`): an agent Bruk can install, sign in to,
//!   configure, and run sessions with;
//! - [`ModuleSettingsHandler`] (`settings.pane`): a settings page under the module in
//!   Settings › Modules, drawn by Bruk from a declarative [`settings::SettingsSchema`];
//! - [`definitions::DefinitionBundle`] (`definitions`): agents, composites, workflows and skills
//!   written as data, which Bruk adds to every project's catalog below the repository's own;
//! - [`issues::IssueSourceProvider`] (`issues.backend`): an issue tracker a project can take its
//!   work from, configured per project under Project Settings › Issues & intake;
//! - [`steps::WorkflowStepHandler`] (`step.type`): a kind of workflow step, offered in the
//!   Workflow Editor's palette under *From modules*, configured with a form drawn from a
//!   [`settings::SettingsSchema`], and run by Bruk's workflow runner;
//! - [`commands::CommandHandler`] (`command`): commands in Bruk's command palette (⌘K), with a
//!   keyboard shortcut if they like, which never takes one of Bruk's own;
//! - `menu.item`, `toolbar.item` and `statusbar.item`: items that run those commands, in the
//!   *From modules* group of the `View`, `Project`, `Workflow` and `Run` menus, at the trailing
//!   end of the window's header toolbar, and in its footer bar, each shown where its
//!   [`commands::When`] holds. Bruk draws them all from the manifest;
//! - [`views::ViewProvider`] (views): declarative [`views::ViewDocument`]s of texts, lists,
//!   metrics, tables, progress, callouts, Markdown, code and controls, which Bruk draws with its
//!   own controls wherever the module puts them, and whose controls call the module back.
//!   [`services::WorkspaceReadService`] lets a view show what Bruk's window shows (the selected
//!   project, the open run, its steps, output and changes), and [`services::UiRefreshService`]
//!   has Bruk draw a view again when the module's state changes;
//! - `sidebar.section`, `run.tab` and `inspector.panel`: the places a view shows besides a
//!   status bar item's popover: a section under *Projects* in the sidebar, for the selected
//!   project ([`views::SidebarSectionContribution`]); a tab beside *Output* and *Diff* in the run
//!   view ([`views::RunTabContribution`]); and a card in the step inspector of the run view and
//!   the Workflow Editor, for the kinds of step it names ([`views::InspectorPanelContribution`],
//!   [`steps::StepKind`]). Each carries the module's badge.
//!
//! Bruk's own agents (Claude, Codex, Antigravity), its GitHub Issues source and OpenRouter's
//! *Model call* step are modules built against this crate exactly as an external module would
//! be, just compiled into the app.
//!
//! # Rules
//!
//! - This is the only Bruk crate a module depends on, and it depends on no other `factory-*`
//!   crate.
//! - A module reaches processes, the network, its storage, settings and own secrets, a session's
//!   secrets, logging, notifications and what Bruk's window shows only through [`HostServices`].
//!   The host checks each call against the [`Capability`]s the module's [`ModuleManifest`] asks
//!   for.
//! - A module never draws anything and never depends on Bruk's UI: settings pages, window chrome
//!   and views are all data Bruk draws with its own controls.
//! - The host redacts secrets from everything a module reports and applies Bruk's sandbox policy
//!   to its permission requests, so no module can skip either.
//! - Traits are synchronous and object-safe (`Send + Sync`), with no async runtime to match. Long
//!   calls take a [`CancelToken`], and a [`ProgressSink`] where progress makes sense.
//! - Every type that crosses the boundary is `Serialize + Deserialize`, so the same contract can
//!   later be offered to modules running in their own process.
//! - Types that may grow are `#[non_exhaustive]`: build structs with their constructors and
//!   `with_*` setters, and give `match`es on enums a wildcard arm.
//!
//! # Versioning
//!
//! The crate follows semver, and every manifest records the [`ApiVersion`] it was built against.
//! A host offering [`API_VERSION`] loads a module when the major versions match and the module's
//! minor version isn't newer than its own ([`ApiVersion::supports`]). During 0.x, rebuilding a
//! module against a newer minor version may require updating Rust trait implementations.
//!
//! # Testing
//!
//! [`testing::TestHost`] provides scripted and in-memory host services, so module crates can be
//! unit-tested without the app. `man/modules/` walks through writing and testing a module.

#[macro_use]
mod macros;

pub mod agent;
mod cancel;
pub mod commands;
mod context;
pub mod definitions;
mod error;
mod id;
pub mod issues;
mod manifest;
mod module;
mod progress;
pub mod secret;
pub mod services;
pub mod settings;
pub mod steps;
pub mod telemetry;
pub mod testing;
pub mod verification;
mod version;
pub mod views;

pub use cancel::{CancelRegistration, CancelToken};
pub use context::{HostInfo, HostServices, ModuleContext, ProviderLogins};
pub use error::ModuleError;
pub use id::{
    AgentProviderId, CommandId, IdError, IssueSourceId, MAX_ID_LEN, ModuleId, StatusBarItemId,
    StepTypeId, ToolbarItemId, ViewId,
};
pub use manifest::{
    Capability, CapabilityRequest, ContributionManifest, ManifestError, ModuleManifest,
};
pub use module::{Module, ModuleSettingsHandler};
pub use progress::{NoProgress, ProgressReport, ProgressSink, ProgressUnit};
pub use version::{API_VERSION, ApiVersion, ApiVersionMismatch};
