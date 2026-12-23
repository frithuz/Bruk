//! Whose issues count as trusted (`Issue::author_trusted`), as each project chooses under Trusted
//! authors on its page, Project Settings › Issues & intake. Bruk's *Only queue issues from trusted
//! authors* then holds everyone else's issues in Unmatched.
//!
//! - **Project members** (`trust_members`, on unless turned off): the people It's a Plan lists among
//!   the project's assignees as members.
//! - **Only these roles** (`trust_roles`, empty unless set): limits those members to the ones whose
//!   role (`owner`, `member`) or custom role's name is one of them, ignoring case. The roles come
//!   from `GET /projects/{projectKey}/members?kind=human`, read only while the list has a role in
//!   it, which takes a key whose owner has `members_manage.read` in the project.
//! - **AI agents** (`trust_agents`, off unless turned on): issues one of the project's AI agents
//!   created.
//! - **Issues synced from a repository** (`trust_synced`, off unless turned on): issues It's a Plan
//!   synced from GitHub, GitLab, Gitea, Forgejo or Bitbucket, whoever opened them there.
//!
//! An issue is trusted when any choice that's on covers it, so the defaults trust the project's
//! people and nobody else, as GitHub's source does.

use std::collections::HashSet;

use factory_module_api::{CancelToken, services::LogLevel, settings::SettingsMap};
use serde_json::Value;

use crate::{
    api::{ApiError, Client, Route},
    project::{ProjectSetup, text, user_id},
    settings,
};

/// How many members a page of the members route holds when asked for its most (it gives 25
/// unless asked).
pub(crate) const MEMBERS_PAGE_SIZE: usize = 100;

/// Why a sync stops when the key can't read the project's members, which trusting only some
/// roles takes: never trusting everyone, or no one, without saying so.
pub(crate) fn members_forbidden(project: &str) -> String {
    format!(
        "This API key can't read the members of {project}, which Bruk needs to filter trusted authors by role. Use a key whose owner has members_manage.read there, or clear Only these roles under Trusted authors."
    )
}

/// What a project chose under Trusted authors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Trust {
    pub(crate) members: bool,
    /// In lower case, each once; empty trusts every member.
    pub(crate) roles: Vec<String>,
    pub(crate) agents: bool,
    pub(crate) synced: bool,
}

impl Trust {
    /// The choices in a project's `values`, each as its default where it isn't set.
    pub(crate) fn from_settings(values: &SettingsMap) -> Self {
        let flag =
            |id: &str, default: bool| values.get(id).and_then(Value::as_bool).unwrap_or(default);
        let listed: Vec<&str> = match values.get(settings::TRUST_ROLES) {
            Some(Value::Array(roles)) => roles.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(roles)) => roles.split(['\n', ',']).collect(),
            _ => Vec::new(),
        };
        let mut roles: Vec<String> = listed
            .into_iter()
            .map(|role| role.trim().to_lowercase())
            .filter(|role| !role.is_empty())
            .collect();
        roles.sort();
        roles.dedup();
        Self {
            members: flag(settings::TRUST_MEMBERS, true),
            roles,
            agents: flag(settings::TRUST_AGENTS, false),
            synced: flag(settings::TRUST_SYNCED, false),
        }
    }

    /// Whether telling who's trusted takes the members' roles: while members are trusted, and
    /// only those of some roles.
    pub(crate) fn needs_roles(&self) -> bool {
        self.members && !self.roles.is_empty()
    }

    /// The choices in log lines (`members roles=2 agents`), `none` when every one is off.
    pub(crate) fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.members {
            parts.push("members".to_owned());
            if !self.roles.is_empty() {
                parts.push(format!("roles={}", self.roles.len()));
            }
        }
        if self.agents {
            parts.push("agents".to_owned());
        }
        if self.synced {
            parts.push("synced".to_owned());
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(",")
        }
    }
}

/// Who's trusted in one sync of a project.
#[derive(Debug, Clone)]
pub(crate) struct Trusted {
    trust: Trust,
    /// The user ids of the members whose role is one of the trust's roles, when it has any.
    by_role: Option<HashSet<String>>,
}

impl Trusted {
    /// Who `trust` trusts in `project` (its `ref`), reading the members' roles when it needs
    /// them. A key that can't read them fails the sync, saying what it needs.
    pub(crate) fn read(
        trust: Trust,
        client: &Client,
        project: &str,
        cancel: &CancelToken,
    ) -> Result<Self, ApiError> {
        let by_role = if trust.needs_roles() {
            Some(members_with_roles(client, project, &trust.roles, cancel)?)
        } else {
            None
        };
        Ok(Self { trust, by_role })
    }

    /// Whether an issue that user `created_by` created (`None` when It's a Plan doesn't say),
    /// and that It's a Plan synced from a repository when `synced`, is trusted in `setup`'s
    /// project.
    pub(crate) fn covers(
        &self,
        setup: &ProjectSetup,
        created_by: Option<&str>,
        synced: bool,
    ) -> bool {
        if self.trust.synced && synced {
            return true;
        }
        let Some(user) = created_by else {
            return false;
        };
        match setup.person(user) {
            Some(person) if person.agent => self.trust.agents,
            Some(_) => {
                self.trust.members
                    && self
                        .by_role
                        .as_ref()
                        .is_none_or(|members| members.contains(user))
            }
            None => false,
        }
    }
}

/// The user ids of `project`'s people whose role, or custom role's name, is one of `roles` (in
/// lower case), reading every page of the members route.
fn members_with_roles(
    client: &Client,
    project: &str,
    roles: &[String],
    cancel: &CancelToken,
) -> Result<HashSet<String>, ApiError> {
    let mut found = HashSet::new();
    let mut read = 0;
    let mut page = 1;
    loop {
        let answer = client.call(&Route::members(project, page), cancel)?;
        let Some(members) = answer["items"].as_array() else {
            return Err(client.not_its_a_plan());
        };
        read += members.len();
        for member in members {
            let has_role = ["role", "roleName"]
                .into_iter()
                .filter_map(|field| text(&member[field]))
                .any(|role| roles.contains(&role.to_lowercase()));
            if has_role && let Some(id) = user_id(&member["userId"]) {
                found.insert(id);
            }
        }
        let done = members.is_empty()
            || match answer["total"].as_u64() {
                Some(total) => read as u64 >= total,
                None => members.len() < MEMBERS_PAGE_SIZE,
            };
        if done {
            break;
        }
        page += 1;
    }
    client.log(
        LogLevel::Info,
        &format!(
            "itsaplan.members.read {} pages={page} members={read} with_roles={}",
            client.context(),
            found.len()
        ),
    );
    Ok(found)
}
