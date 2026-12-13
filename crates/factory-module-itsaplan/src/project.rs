//! A project's setup, as `GET /projects/{projectKey}` gives it: its columns, labels, issue types and
//! the people its issues can be assigned or delegated to, which listing its issues reads them by.

use factory_module_api::issues::TrackerState;
use serde_json::Value;

use crate::{api::percent_encode, config::Server};

/// The state types of columns whose issues are open, in It's a Plan's words.
pub(crate) const OPEN_STATES: [&str; 3] = ["backlog", "unstarted", "started"];

/// The state type of columns whose issues are completed.
pub(crate) const COMPLETED_STATE: &str = "completed";

/// A column of the project's board. It's a Plan names columns per project, so Bruk goes by their
/// state type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Column {
    pub(crate) id: u64,
    pub(crate) name: String,
    /// `backlog`, `unstarted`, `started`, `completed` or `canceled`.
    pub(crate) state: String,
    pub(crate) position: i64,
}

impl Column {
    pub(crate) fn tracker_state(&self) -> TrackerState {
        TrackerState::new(
            self.id.to_string(),
            self.name.clone(),
            matches!(self.state.as_str(), COMPLETED_STATE | "canceled"),
        )
    }
}

/// A label or issue type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) id: u64,
    pub(crate) name: String,
}

/// Someone issues can be assigned to (a member) or delegated to (an AI agent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Person {
    pub(crate) user_id: String,
    /// It's a Plan's usernames are optional.
    pub(crate) username: Option<String>,
    pub(crate) agent: bool,
}

/// What listing a project's issues reads them by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectSetup {
    /// The project's internal id, which its issues name it by (`projectId`).
    pub(crate) id: Option<u64>,
    /// The team's slug, or its id while it has none (`acme`).
    pub(crate) team: String,
    /// The project's key (`MKT`).
    pub(crate) key: String,
    /// In the board's order.
    pub(crate) columns: Vec<Column>,
    pub(crate) labels: Vec<Named>,
    pub(crate) types: Vec<Named>,
    pub(crate) people: Vec<Person>,
}

impl ProjectSetup {
    /// The setup in `answer`, `GET /projects/{projectKey}`'s, for the project It's a Plan calls
    /// `reference` (`acme.MKT`). Entries it can't read are left out.
    pub(crate) fn parse(answer: &Value, reference: &str) -> Self {
        let details = &answer["project"];
        let (ref_team, ref_key) = reference.split_once('.').unwrap_or(("", reference));
        let mut columns: Vec<Column> = list(&answer["columns"])
            .filter_map(|column| {
                Some(Column {
                    id: column["id"].as_u64()?,
                    name: text(&column["name"]).unwrap_or_default(),
                    state: text(&column["stateType"])?.to_ascii_lowercase(),
                    position: column["position"].as_i64().unwrap_or_default(),
                })
            })
            .collect();
        columns.sort_by_key(|column| (column.position, column.id));
        let named = |value: &Value| -> Vec<Named> {
            list(value)
                .filter_map(|entry| {
                    Some(Named {
                        id: entry["id"].as_u64()?,
                        name: text(&entry["name"])?,
                    })
                })
                .collect()
        };
        Self {
            id: details["id"].as_u64(),
            team: text(&details["teamRef"]).unwrap_or_else(|| ref_team.to_owned()),
            key: text(&details["key"]).unwrap_or_else(|| ref_key.to_owned()),
            columns,
            labels: named(&answer["labels"]),
            types: named(&answer["issueTypes"]),
            people: list(&answer["assignees"])
                .filter_map(|person| {
                    Some(Person {
                        user_id: text(&person["userId"])?,
                        username: text(&person["username"]),
                        agent: person["kind"].as_str() == Some("agent"),
                    })
                })
                .collect(),
        }
    }

    /// The columns whose state type is one of `states`, in the board's order.
    pub(crate) fn columns_in<'a>(&'a self, states: &'a [&str]) -> impl Iterator<Item = &'a Column> {
        self.columns
            .iter()
            .filter(|column| states.contains(&column.state.as_str()))
    }

    pub(crate) fn column(&self, id: u64) -> Option<&Column> {
        self.columns.iter().find(|column| column.id == id)
    }

    pub(crate) fn label_name(&self, id: u64) -> Option<&str> {
        self.labels
            .iter()
            .find(|label| label.id == id)
            .map(|label| label.name.as_str())
    }

    /// The ids of the labels named `name`, ignoring case.
    pub(crate) fn label_ids(&self, name: &str) -> Vec<u64> {
        self.labels
            .iter()
            .filter(|label| label.name.eq_ignore_ascii_case(name))
            .map(|label| label.id)
            .collect()
    }

    pub(crate) fn type_name(&self, id: u64) -> Option<&str> {
        self.types
            .iter()
            .find(|kind| kind.id == id)
            .map(|kind| kind.name.as_str())
    }

    /// The id of the issue type named `name`, ignoring case.
    pub(crate) fn type_id(&self, name: &str) -> Option<u64> {
        self.types
            .iter()
            .find(|kind| kind.name.eq_ignore_ascii_case(name))
            .map(|kind| kind.id)
    }

    /// The person whose user id is `user_id`, among the project's members and AI agents.
    pub(crate) fn person(&self, user_id: &str) -> Option<&Person> {
        self.people.iter().find(|person| person.user_id == user_id)
    }

    /// How Bruk names user `user_id`: their username, else `fallback` (the username an issue
    /// gives with them, for someone no longer among the project's people), else their id. Never
    /// their email.
    pub(crate) fn handle(&self, user_id: &str, fallback: Option<&str>) -> String {
        self.people
            .iter()
            .find(|person| person.user_id == user_id)
            .and_then(|person| person.username.as_deref())
            .or(fallback)
            .unwrap_or(user_id)
            .to_owned()
    }

    /// The id of the person `handle` names, by username (ignoring case) or by id, among the AI
    /// agents when `agent`, else among everyone.
    pub(crate) fn user_id(&self, handle: &str, agent: bool) -> Option<&str> {
        self.people
            .iter()
            .filter(|person| !agent || person.agent)
            .find(|person| {
                person.user_id == handle
                    || person
                        .username
                        .as_deref()
                        .is_some_and(|username| username.eq_ignore_ascii_case(handle))
            })
            .map(|person| person.user_id.as_str())
    }

    /// Where people read issue `number` on `server`: `<server>/<team>/issue/<KEY>-<number>`, as
    /// It's a Plan links its issues in what it sends webhooks. Its API document doesn't give the
    /// route, so it's only here.
    pub(crate) fn issue_url(&self, server: &Server, number: u64) -> String {
        format!(
            "{}/{}/issue/{}-{number}",
            server.base(),
            percent_encode(&self.team),
            percent_encode(&self.key)
        )
    }
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// A user id, which It's a Plan writes as a string (or a number on older servers).
pub(crate) fn user_id(value: &Value) -> Option<String> {
    match value {
        Value::Number(id) => Some(id.to_string()),
        _ => text(value),
    }
}

/// A JSON string, trimmed, when it isn't blank.
pub(crate) fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
