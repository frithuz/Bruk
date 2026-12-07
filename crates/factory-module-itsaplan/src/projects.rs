//! The projects an API key can take work from, which the Project pop-up on a project's page lists:
//! `GET /projects?permissions=true` gives, as an array, the projects the key's owner is a member
//! of, each with what the key may do in it (`permissions`, area by area, action by action), in one
//! request. Those whose work items it can read and edit are kept, as Test & Sync checks them.

use factory_module_api::{CancelToken, settings::SelectChoice};
use serde_json::Value;

use crate::{
    api::{ApiError, Client, Route},
    project::text,
};

/// A project the pop-up offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// Its `ref` (`acme.MKT`), which picking it saves.
    pub(crate) reference: String,
    pub(crate) name: String,
    /// Its key (`MKT`), which names it alone while only one listed project has it.
    pub(crate) key: String,
    /// Its team's id, which names the team in a `ref` saved while the team had no slug.
    pub(crate) team_id: Option<String>,
}

impl Listed {
    /// Whether `saved`, a project's `ref` or key as a project's page keeps it, names this
    /// project: its `ref`, its team's id and its key, or its key alone. A key alone that more
    /// than one of `listed` has names none of them, as It's a Plan won't take it either.
    fn named_by(&self, saved: &str, listed: &[Listed]) -> bool {
        if saved == self.reference {
            return true;
        }
        match saved.split_once('.') {
            Some((team, key)) => key == self.key && self.team_id.as_deref() == Some(team),
            None => {
                saved == self.key && listed.iter().filter(|other| other.key == saved).count() == 1
            }
        }
    }
}

/// The projects whose work items the key can read and edit, by name, then `ref`. Archived ones
/// are left out, as is one whose permissions don't say it can: Test & Sync reads a permission
/// that isn't there as one the key hasn't got.
pub(crate) fn writable(client: &Client, cancel: &CancelToken) -> Result<Vec<Listed>, ApiError> {
    let answer = client.call(&Route::projects(), cancel)?;
    let Some(projects) = answer.as_array() else {
        return Err(client.not_its_a_plan());
    };
    let mut listed: Vec<Listed> = projects
        .iter()
        .filter(|project| project["archivedAt"].is_null())
        .filter(|project| may_work_in(project))
        .filter_map(parse)
        .collect();
    listed.sort_by(|a, b| {
        (a.name.to_lowercase(), &a.reference).cmp(&(b.name.to_lowercase(), &b.reference))
    });
    Ok(listed)
}

/// Whether the key can read and edit `project`'s work items, as its `permissions` say.
fn may_work_in(project: &Value) -> bool {
    let allowed = |action: &str| {
        project["permissions"]["work_items"][action]
            .as_bool()
            .unwrap_or(false)
    };
    allowed("read") && allowed("edit")
}

/// A listed project, from its `ref` (`<teamRef>.<key>`, how routes name it), `key`, `name` and
/// `teamId`; one without a `ref` or key is left out.
fn parse(project: &Value) -> Option<Listed> {
    let reference = text(&project["ref"])?;
    Some(Listed {
        name: text(&project["name"]).unwrap_or_else(|| reference.clone()),
        key: text(&project["key"])?,
        team_id: project["teamId"].as_u64().map(|id| id.to_string()),
        reference,
    })
}

/// Whether `saved`, a project page's value, names one of `listed`.
pub(crate) fn lists(listed: &[Listed], saved: &str) -> bool {
    listed.iter().any(|project| project.named_by(saved, listed))
}

/// The pop-up's choices: each of `listed`, by name and `ref` (`Marketing · acme.MKT`), picking
/// its `ref`. A project page's `saved` value stays one of them: a project it names by its key
/// alone or its team's id keeps that value, and one it names that isn't listed comes first, so
/// the pop-up still shows it and saving the page keeps it.
pub(crate) fn choices(listed: &[Listed], saved: Option<&str>) -> Vec<SelectChoice> {
    let mut kept = false;
    let mut choices: Vec<SelectChoice> = listed
        .iter()
        .map(|project| {
            let label = format!("{} \u{b7} {}", project.name, project.reference);
            match saved {
                Some(saved) if !kept && project.named_by(saved, listed) => {
                    kept = true;
                    let choice = SelectChoice::new(saved, label);
                    if saved == project.reference {
                        choice
                    } else {
                        choice.with_description(format!("Saved as {saved}"))
                    }
                }
                _ => SelectChoice::new(&project.reference, label),
            }
        })
        .collect();
    if let Some(saved) = saved.filter(|_| !kept) {
        choices.insert(
            0,
            SelectChoice::new(saved, saved).with_description(
                "Saved before, but not one this key can read and edit work items in",
            ),
        );
    }
    choices
}
