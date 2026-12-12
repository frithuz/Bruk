//! Bruk's GitHub module (`bruk.github`, issue source `github`).
//!
//! A project that takes its work from GitHub names a repository on its settings page
//! (Project Settings › Issues & intake), filled in from the project's `origin` remote, and signs
//! in one of two ways:
//!
//! - **GitHub CLI**: the module runs the user's own `gh`, found on the login shell's `PATH`, with
//!   its prompts and verbose output off (`GH_PROMPT_DISABLED`, no `GH_DEBUG`). It reads issues
//!   with `gh api` and changes them with `gh issue edit`, `gh issue comment`, `gh issue close`
//!   and `gh issue reopen`. Pull requests share issue comments and labels, with `gh pr close`
//!   and `gh pr reopen` for status. Bruk never sees the token `gh` uses.
//! - **Personal access token**: a token picked from Bruk's secrets (a secret picker field), sent
//!   to `api.github.com` over the host's HTTPS. `gh` isn't needed.
//!
//! Syncing lists the repository's open issues, oldest first, or searches them when the project
//! has intake filters (GitHub's issue search applies every filter, its own qualifiers included),
//! reading up to [`MAX_SYNCED_ISSUES`]; pull requests and other repositories' issues are left
//! out. Open pull requests are listed or searched separately with the same ordering and limit.
//! Recent closures are read separately, so their limit never displaces open work.
//! Individual lookups ignore the completion window and intake filters.
//! Search hits missing branch details are resolved through the pulls API. In either
//! list the author is trusted when GitHub says they're the repository's owner, a member
//! of the organization that owns it, or a collaborator ([`TRUSTED_AUTHOR_ASSOCIATIONS`]).
//!
//! Everything goes through `factory-module-api`, as a module from outside Bruk would: `gh` runs
//! through the host's process service and the REST API through its HTTP service, limited to
//! [`API_HOST`].

mod connection;
mod parse;
mod qualifiers;
mod repo;
mod source;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use factory_module_api::{
    Capability, IssueSourceId, Module, ModuleId, ModuleManifest, issues::IssueSourceProvider,
};

pub use qualifiers::{filter_qualifiers, search_query};
pub use repo::{normalize_repo_slug, parse_repo_slug};
pub use source::GitHubSource;

/// The module's id, which names its settings and log category.
pub const MODULE_ID: &str = "bruk.github";

/// The issue source's id, which a project's settings refer to it by.
pub const SOURCE_ID: &str = "github";

/// The only host the module reaches: GitHub's REST API, for token sign-in.
pub const API_HOST: &str = "api.github.com";

/// The most items read per kind and state in one sync.
pub const MAX_SYNCED_ISSUES: usize = 1000;

/// How far back to discover closed issues and pull requests by default.
pub const DEFAULT_COMPLETED_DAYS: u32 = 7;
/// Upper bound for the completion window.
pub const MAX_COMPLETED_DAYS: u32 = 90;

/// The `author_association` values of the people with a say over a repository: its owner, the
/// members of the organization that owns it, and its collaborators.
pub const TRUSTED_AUTHOR_ASSOCIATIONS: [&str; 3] = ["OWNER", "MEMBER", "COLLABORATOR"];

/// The ids of the source's settings, as its settings page stores them per project.
pub mod settings {
    /// Days of recent closures to discover, zero for none.
    pub const COMPLETED_DAYS: &str = "completed_days";
    /// The repository, as `owner/repo` (a `github.com` URL is accepted too).
    pub const REPOSITORY: &str = "repository";
    /// How the module signs in: [`SIGN_IN_GH_CLI`] or [`SIGN_IN_TOKEN`].
    pub const SIGN_IN: &str = "sign_in";
    /// The user's own GitHub CLI login.
    pub const SIGN_IN_GH_CLI: &str = "gh_cli";
    /// A personal access token picked from Bruk's secrets ([`TOKEN`]).
    pub const SIGN_IN_TOKEN: &str = "personal_token";
    /// The picked token's reference (a secret picker field).
    pub const TOKEN: &str = "token";
}

/// The GitHub module.
pub struct GitHubModule {
    source: Arc<GitHubSource>,
}

impl GitHubModule {
    pub fn new() -> Self {
        Self {
            source: Arc::new(GitHubSource::new()),
        }
    }
}

impl Default for GitHubModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for GitHubModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "GitHub",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description(
            "Issues and pull requests from a GitHub repository as a project's work, with comments, labels and status, through your GitHub CLI sign-in or a personal access token.",
        )
        .with_capability(Capability::process_with_login_shell_path())
        .with_capability(Capability::network([API_HOST]))
        .with_capability(Capability::Secrets)
        .with_issue_source(IssueSourceId::from_static(SOURCE_ID))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![self.source.clone()]
    }
}
