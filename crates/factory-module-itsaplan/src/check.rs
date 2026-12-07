//! What *Test Connection* and *Test & Sync* ask It's a Plan: whether the server is It's a Plan and
//! accepts the key, and what the key may do in the project.

use factory_module_api::CancelToken;
use serde_json::Value;

use crate::{
    AGENT_WORKING_LABEL,
    api::{ApiError, Client, Route},
    project::{ProjectSetup, text},
};

/// The account a key acts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The user's id, which `@me` in an intake filter is checked by, since usernames are optional.
    pub(crate) id: Option<String>,
    name: Option<String>,
    username: Option<String>,
}

impl Account {
    /// The account for people (`"Ada Lovelace (@ada)"`).
    pub(crate) fn describe(&self) -> String {
        match (&self.name, &self.username) {
            (Some(name), Some(username)) => format!("{name} (@{username})"),
            (Some(name), None) => name.clone(),
            (None, Some(username)) => format!("@{username}"),
            (None, None) => "An account without a name".to_owned(),
        }
    }
}

/// `GET /me`: who the key acts as. It's a Plan answers `{ "authenticated": false }` (HTTP 200) for
/// a key that's wrong or revoked, or whose account is deactivated; an answer that says neither
/// isn't It's a Plan's.
pub(crate) fn account(client: &Client, cancel: &CancelToken) -> Result<Account, ApiError> {
    let me = client.call(&Route::me(), cancel)?;
    match me.get("authenticated").and_then(Value::as_bool) {
        Some(true) => {
            let user = &me["user"];
            Ok(Account {
                id: match &user["id"] {
                    Value::Number(id) => Some(id.to_string()),
                    id => text(id),
                },
                name: text(&user["name"]),
                username: text(&user["username"]).or_else(|| text(&user["displayUsername"])),
            })
        }
        Some(false) => Err(ApiError::NotSignedIn {
            host: client.server().host().to_owned(),
        }),
        None => Err(client.not_its_a_plan()),
    }
}

/// What a key may do in a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectAccess {
    /// The project's `ref`, as It's a Plan names it (`acme.MKT`, even when it was named `MKT`).
    pub(crate) project: String,
    /// Read its work items, which syncing needs.
    pub(crate) can_read: bool,
    /// Change its work items: comment on, label and move them.
    pub(crate) can_edit: bool,
    /// Create labels, as Bruk does for [`AGENT_WORKING_LABEL`] when the project hasn't got it.
    pub(crate) can_create_labels: bool,
    /// Whether the project has [`AGENT_WORKING_LABEL`] already.
    pub(crate) has_working_label: bool,
    /// Read the project's members and their roles (`members_manage.read`), which trusting only
    /// members of some roles takes.
    pub(crate) can_read_members: bool,
    /// Its columns, labels, issue types and people, which listing its issues reads them by.
    pub(crate) setup: ProjectSetup,
}

/// `GET /projects/{projectKey}`: whether `project` is one the key's owner can see, and what the key
/// may do in it. The route itself only needs the owner to see the project, so what the key may do
/// comes from the `permissions` it answers with.
pub(crate) fn project_access(
    client: &Client,
    project: &str,
    cancel: &CancelToken,
) -> Result<ProjectAccess, ApiError> {
    let answer = client.call(&Route::project(project), cancel)?;
    let Some(details) = answer.get("project").filter(|details| details.is_object()) else {
        return Err(client.not_its_a_plan());
    };
    let allowed = |area: &str, action: &str| {
        answer["permissions"][area][action]
            .as_bool()
            .unwrap_or(false)
    };
    let has_working_label = answer["labels"].as_array().is_some_and(|labels| {
        labels.iter().any(|label| {
            label["name"]
                .as_str()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(AGENT_WORKING_LABEL))
        })
    });
    let reference = text(&details["ref"]).unwrap_or_else(|| project.to_owned());
    Ok(ProjectAccess {
        setup: ProjectSetup::parse(&answer, &reference),
        project: reference,
        can_read: allowed("work_items", "read"),
        can_edit: allowed("work_items", "edit"),
        can_create_labels: allowed("labels", "create"),
        has_working_label,
        can_read_members: allowed("members_manage", "read"),
    })
}
