//! Bruk's It's a Plan module (`bruk.itsaplan`, issue source `itsaplan`).
//!
//! It's a Plan is a project tracker that each team runs on a server of its own, so the module has
//! no server to fall back on: whoever uses it names theirs. A project that takes its work from It's
//! a Plan picks one of its projects under Project Settings › Issues & intake, and keeps its `ref`
//! (`acme.MKT`). Three settings are made on the module's pane in Settings › Modules › It's a Plan,
//! for every project, and each project can set its own beside its `ref`, the one closest to the
//! project winning ([`config::resolve`]):
//!
//! - the **server**, an `https://` address whose API is at `<server>/api`;
//! - the **API key**, a personal key from It's a Plan's Account settings › API keys, picked from
//!   Bruk's secrets (a secret picker field). It acts with its owner's permissions;
//! - how many days **completed issues** stay in view, 7 unless changed.
//!
//! The key goes in the `x-api-key` header to the server that's set, and only there: the manifest
//! asks for network access to any host, since the server is a setting, so the module builds every
//! request on that server itself, and the host drops the header on a redirect to another host.
//!
//! A project's page asks for the server, the key, the project and the completed window, in that
//! order. Its Project pop-up lists the projects whose work items the key the project uses can read
//! and edit, from one `GET /projects?permissions=true` made when the page is drawn
//! ([`IssueSourceProvider::settings_page`]),
//! and again after a change on it is saved unless the same server and key gave them less than 30
//! seconds before. What was read is kept in memory per server and key, and the page read offline,
//! as Bruk checks values with it, offers that ([`projects`]). Until there's a server and key, the
//! pop-up says which to set first; when the list fails, a notice under it says why. A `ref` saved
//! before, or a key alone, stays one of its choices, listed or not.
//!
//! *Test Connection* on the pane asks the server who the key belongs to. *Test & Sync* on a
//! project's page does too, then checks that the project exists and what the key may do in it,
//! saying where the server and key it used came from, and syncs from the project it read.
//!
//! A sync reads the project (its columns, labels, issue types and people, and what the key may do;
//! a key that can't read and change its work items lists nothing), then each column whose state
//! type is `backlog`, `unstarted` or `started`, oldest first, a page at a time, then each
//! `completed` column for issues completed in the window. Canceled columns and the board aren't
//! read. Up to [`MAX_SYNCED_ISSUES`] open issues are listed; completed ones don't count toward it.
//! The list route gives no description or creator, so the module reads an issue's details only
//! when it's new or its `updatedAt` changed, keeping them in memory per server and project. A
//! rate limit longer than the module waits gives what was read so far as an incomplete list, and
//! the next sync goes on from there. The intake filters the list route takes go to it; the module
//! checks the rest itself.
//!
//! Workflow steps change an issue through `changes`, each call finding it first by its number
//! (`GET /projects/{projectKey}/issues/{sequenceNumber}`):
//!
//! - *Comment on issue* posts a comment, with every `@handle` in it broken by a zero-width space so
//!   it notifies no member and starts no AI agent, since an agent wrote it; one past It's a Plan's
//!   50,000 characters is cut, ending with a line saying so. An issue moved to another project
//!   still gets it.
//! - Labels, `agent-working` among them, are matched to the project's by name, ignoring case, and
//!   those it hasn't got are created; one `PATCH` sets the issue's whole set.
//! - *Set issue status* moves the issue to the first column of a state type (`started`), to a
//!   column by name, or by GitHub's `open`, `closed` and `not_planned`, so one workflow works
//!   with either source. One that has the status already stays where it is.
//!
//! Labels and status refuse an issue moved to another project, whose labels and columns are that
//! project's.
//!
//! Whose issues are trusted, for Bruk's *Only queue issues from trusted authors*, is each
//! project's choice, under Trusted authors on its page ([`trust`]): the project's members (all of
//! them, or those of some roles), its AI agents, and issues synced from a repository, in any mix.
//! Filtering members by role reads the project's members, which takes a key whose owner has
//! `members_manage.read` there; Test & Sync checks that it has, and a sync that's refused them
//! fails saying so.
//!
//! Everything goes through `factory-module-api`, as a module from outside Bruk would: requests go
//! through the host's HTTP service, and the key comes from its secrets service, which removes it
//! from everything the module logs or reports.

mod api;
mod changes;
mod check;
mod config;
mod filters;
mod pane;
mod project;
mod projects;
mod source;
mod sync;
#[cfg(test)]
mod tests;
mod time;
mod trust;

use std::sync::Arc;

use factory_module_api::{
    Capability, IssueSourceId, Module, ModuleId, ModuleManifest, ModuleSettingsHandler,
    issues::IssueSourceProvider,
};

pub use config::{check_project_ref, normalize_server};
pub use pane::ItsAPlanSettings;
pub use source::ItsAPlanIssues;

use crate::{api::Pause, time::Clock};

/// The module's id, which names its settings and log category.
pub const MODULE_ID: &str = "bruk.itsaplan";

/// The issue source's id, which a project's settings refer to it by.
pub const SOURCE_ID: &str = "itsaplan";

/// Where the API is, after the server's address.
pub const API_PATH: &str = "/api";

/// How many days completed issues stay in view when neither the project nor the pane says.
pub const DEFAULT_COMPLETED_DAYS: u32 = 7;

/// The most days completed issues can stay in view.
pub const MAX_COMPLETED_DAYS: u32 = 90;

/// The most open issues a sync lists, the oldest first; with more, the list says it's incomplete.
/// Completed issues don't count toward it.
pub const MAX_SYNCED_ISSUES: usize = 1000;

/// The longest `Retry-After` the module waits out, once, before trying a request again. Past it, the
/// call fails, saying when to try again.
pub const MAX_RATE_LIMIT_WAIT_SECS: u64 = 30;

/// The label Bruk puts on an issue while an agent works on it.
pub const AGENT_WORKING_LABEL: &str = "agent-working";

/// The log target of everything the module logs, as `itsaplan.*` events.
const LOG_TARGET: &str = "issues";

/// The ids of the settings, as Bruk stores them: the pane's under
/// [`SettingsScope::Global`](factory_module_api::services::SettingsScope::Global), a project's
/// under [`SettingsScope::Project`](factory_module_api::services::SettingsScope::Project).
pub mod settings {
    /// The server's address (both levels).
    pub const SERVER: &str = "server";
    /// The picked API key's reference, a secret picker field (both levels).
    pub const API_KEY: &str = "api_key";
    /// How many days completed issues stay in view, 0 for none (both levels).
    pub const COMPLETED_DAYS: &str = "completed_days";
    /// The It's a Plan project's `ref` (`acme.MKT`) or key (`MKT`) (a project's only).
    pub const PROJECT: &str = "project";
    /// The pane's *Test Connection* button.
    pub const TEST_CONNECTION: &str = "test_connection";
    /// Whether the project's members are trusted authors, `true` unless turned off (a project's
    /// only).
    pub const TRUST_MEMBERS: &str = "trust_members";
    /// The roles that limit which members are trusted, a list of role names, empty for every
    /// member (a project's only).
    pub const TRUST_ROLES: &str = "trust_roles";
    /// Whether issues the project's AI agents created are trusted, `false` unless turned on (a
    /// project's only).
    pub const TRUST_AGENTS: &str = "trust_agents";
    /// Whether issues synced from a repository are trusted, `false` unless turned on (a project's
    /// only).
    pub const TRUST_SYNCED: &str = "trust_synced";
}

/// The It's a Plan module.
pub struct ItsAPlanModule {
    settings: Arc<ItsAPlanSettings>,
    source: Arc<ItsAPlanIssues>,
}

impl ItsAPlanModule {
    pub fn new() -> Self {
        Self::with_parts(Arc::new(api::wait_out), Arc::new(time::now))
    }

    /// The module, waiting out rate limits with `pause` and telling the time with `clock` (tests
    /// record the waits instead, and fix the time).
    pub(crate) fn with_parts(pause: Arc<Pause>, clock: Arc<Clock>) -> Self {
        Self {
            settings: Arc::new(ItsAPlanSettings::with_pause(pause.clone())),
            source: Arc::new(ItsAPlanIssues::with_parts(pause, clock)),
        }
    }
}

impl Default for ItsAPlanModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for ItsAPlanModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "It's a Plan",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description(
            "Issues from an It's a Plan project as a project's work, with comments, labels and status.",
        )
        // No hosts, so any host: the server is a setting. Bruk allows that only for modules it
        // trusts, which its own are.
        .with_capability(Capability::network(Vec::<String>::new()))
        .with_capability(Capability::Settings)
        .with_capability(Capability::Secrets)
        .with_settings_pane()
        .with_issue_source(IssueSourceId::from_static(SOURCE_ID))
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(self.settings.clone())
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![self.source.clone()]
    }
}
