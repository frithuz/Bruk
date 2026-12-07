//! Intake filters on It's a Plan issues: the qualifiers the source offers, which clauses the list
//! route applies itself, and checking every clause on what it lists, so the source applies them
//! all.

use factory_module_api::issues::{
    Issue, IssueFilterClause, IssueFilterQualifier, QualifierValue, normalize_handle, standard,
};

use crate::{
    project::{Column, OPEN_STATES, ProjectSetup},
    time,
};

/// The state type of an issue's column (`unstarted`), for open issues.
pub(crate) const STATE: &str = "state";
/// The name of an issue's column, ignoring case, for open issues.
pub(crate) const COLUMN: &str = "column";
/// The name of an issue's type, ignoring case.
pub(crate) const TYPE: &str = "type";
/// `urgent`, `high`, `medium`, `low`, or `none` for an issue without one.
pub(crate) const PRIORITY: &str = "priority";
/// The AI agent an issue is delegated to, by username.
pub(crate) const DELEGATE: &str = "delegate";

/// The priorities the list route filters on. It reads `priority=none` as a priority named
/// "none", so issues without one are picked out after reading.
const PRIORITIES: [&str; 4] = ["urgent", "high", "medium", "low"];

/// The qualifiers the intake editors offer, in their order: the standard ones Bruk checks too, then
/// It's a Plan's own. It's a Plan has no milestones or search syntax, and its lists give no
/// comment counts, so `milestone`, `mentions`, `comments` and `raw_query` aren't among them.
pub(crate) fn filter_qualifiers() -> Vec<IssueFilterQualifier> {
    let q = |id: &str, label: &str, field: &str, placeholder: &str| {
        IssueFilterQualifier::new(id, label, field).with_placeholder(placeholder)
    };
    vec![
        q(standard::LABEL, "Has label", "Issue label", "e.g. bug"),
        q(
            standard::ASSIGNEE,
            "Assigned to",
            "Assignee username",
            "e.g. @ada or @me",
        ),
        q(
            standard::AUTHOR,
            "Created by",
            "Creator username",
            "e.g. @ada or @me",
        ),
        q(
            standard::MISSING,
            "Missing (no:)",
            "Missing field",
            "label or assignee",
        )
        .with_supports_negation(false),
        q(
            standard::IN_TITLE,
            "Title contains",
            "Title text",
            "e.g. timeout",
        ),
        q(
            standard::IN_BODY,
            "Description contains",
            "Description text",
            "e.g. stack trace",
        ),
        q(
            standard::TEXT,
            "Text contains",
            "Search text",
            "e.g. rate limit",
        ),
        q(
            standard::CREATED,
            "Created date",
            "Created filter",
            "e.g. >=2026-01-01",
        ),
        q(
            standard::UPDATED,
            "Updated date",
            "Updated filter",
            "e.g. >2026-11-01",
        ),
        q(
            STATE,
            "In state",
            "State type",
            "backlog, unstarted or started",
        )
        .with_summary("in state {value}")
        .with_negated_summary("not in state {value}"),
        q(COLUMN, "In column", "Column name", "e.g. Todo")
            .with_summary("in column {value}")
            .with_negated_summary("not in column {value}"),
        q(TYPE, "Issue type", "Issue type", "e.g. Bug")
            .with_summary("type {value}")
            .with_negated_summary("not type {value}"),
        q(
            PRIORITY,
            "Priority",
            "Priority",
            "urgent, high, medium, low or none",
        )
        .with_summary("priority {value}")
        .with_negated_summary("not priority {value}"),
        q(DELEGATE, "Delegated to", "Agent username", "e.g. @triage")
            .with_value(QualifierValue::Person)
            .with_summary("delegated to {value}")
            .with_negated_summary("not delegated to {value}"),
    ]
}

/// Whether a clause asks about the key's own account (`@me`), which only `GET /me` says.
pub(crate) fn uses_me(clauses: &[IssueFilterClause]) -> bool {
    clauses.iter().any(|clause| {
        matches!(
            clause.qualifier.as_str(),
            standard::ASSIGNEE | standard::AUTHOR | DELEGATE
        ) && is_me(&clause.value)
    })
}

/// Whether checking `clause` takes an issue's details (its description, or who created it), which
/// the list route leaves out.
pub(crate) fn needs_details(clause: &IssueFilterClause) -> bool {
    matches!(
        clause.qualifier.as_str(),
        standard::AUTHOR | standard::IN_BODY | standard::TEXT
    )
}

/// What the list route is asked, from the clauses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The open columns to read, in the board's order: those `state` and `column` clauses leave.
    pub(crate) open_columns: Vec<u64>,
    /// Whether a completed issue can pass: not when a clause asks for something the project hasn't
    /// got (a label, a type, a person) or two ask for different values of one field. `state` and
    /// `column` clauses don't apply to completed issues.
    pub(crate) completed_can_match: bool,
    /// The filters every request for the project's issues takes, in a fixed order.
    pub(crate) params: Vec<(&'static str, String)>,
    /// The day from `created:>=` (or `>`) clauses.
    pub(crate) created_from: Option<String>,
    /// The day from `updated:>=` (or `>`) clauses.
    pub(crate) updated_from: Option<String>,
}

/// What to ask the list route for issues that pass `clauses`, in `setup`'s project, `me` being
/// the key's own user id when a clause asks about it. What the route can't filter on is checked
/// after reading ([`passes`]); a clause that nothing in the project can pass leaves nothing to
/// read rather than being dropped.
pub(crate) fn plan(clauses: &[IssueFilterClause], setup: &ProjectSetup, me: Option<&str>) -> Plan {
    let positive = |qualifier: &'static str| {
        clauses
            .iter()
            .filter(move |clause| clause.qualifier == qualifier && !clause.negated)
            .map(|clause| clause.value.trim())
            .filter(|value| !value.is_empty())
    };
    let negated = |qualifier: &'static str| {
        clauses
            .iter()
            .filter(move |clause| clause.qualifier == qualifier && clause.negated)
            .map(|clause| clause.value.trim())
            .filter(|value| !value.is_empty())
    };

    let mut open: Vec<&Column> = setup.columns_in(&OPEN_STATES).collect();
    match single(positive(STATE).map(str::to_ascii_lowercase)) {
        Ok(Some(state)) => open.retain(|column| column.state == state),
        Ok(None) => {}
        Err(Contradiction) => open.clear(),
    }
    for state in negated(STATE) {
        open.retain(|column| !column.state.eq_ignore_ascii_case(state));
    }
    match single(positive(COLUMN).map(str::to_lowercase)) {
        Ok(Some(name)) => open.retain(|column| column.name.to_lowercase() == name),
        Ok(None) => {}
        Err(Contradiction) => open.clear(),
    }
    for name in negated(COLUMN) {
        open.retain(|column| column.name.to_lowercase() != name.to_lowercase());
    }

    let mut matchable = true;
    let mut params = Vec::new();

    let mut label_ids = Vec::new();
    for name in positive(standard::LABEL) {
        match setup.label_ids(name).as_slice() {
            [] => matchable = false,
            [id] => label_ids.push(*id),
            // Labels of different groups can share a name: any of them passes, which the route's
            // "all of these" can't say, so it's checked after reading.
            _ => {}
        }
    }
    label_ids.sort_unstable();
    label_ids.dedup();
    if !label_ids.is_empty() {
        let ids: Vec<String> = label_ids.iter().map(u64::to_string).collect();
        params.push(("labelIds", ids.join(",")));
    }

    let person = |value: &str, agent: bool| -> Option<String> {
        if is_me(value) {
            me.map(str::to_owned)
        } else {
            setup
                .user_id(&normalize_handle(value), agent)
                .map(str::to_owned)
        }
    };
    for (qualifier, param, agent) in [
        (standard::ASSIGNEE, "assigneeUserId", false),
        (DELEGATE, "delegateUserId", true),
    ] {
        let wanted: Option<Vec<String>> = positive(qualifier)
            .filter(|value| *value != "*")
            .map(|value| person(value, agent))
            .collect();
        match wanted.map(|ids| single(ids.into_iter())) {
            Some(Ok(Some(id))) => params.push((param, id)),
            Some(Ok(None)) => {}
            // Someone the project hasn't got, or two people: an issue has one of each.
            None | Some(Err(Contradiction)) => matchable = false,
        }
    }

    match single(positive(TYPE).map(str::to_lowercase)) {
        Ok(Some(name)) => match setup.type_id(&name) {
            Some(id) => params.push(("typeId", id.to_string())),
            None => matchable = false,
        },
        Ok(None) => {}
        Err(Contradiction) => matchable = false,
    }

    match single(positive(PRIORITY).map(str::to_ascii_lowercase)) {
        Ok(Some(priority)) if PRIORITIES.contains(&priority.as_str()) => {
            params.push(("priority", priority));
        }
        Ok(Some(priority)) if priority == "none" => {}
        Ok(Some(_)) | Err(Contradiction) => matchable = false,
        Ok(None) => {}
    }

    Plan {
        open_columns: if matchable {
            open.iter().map(|column| column.id).collect()
        } else {
            Vec::new()
        },
        completed_can_match: matchable,
        params,
        created_from: latest_lower_bound(positive(standard::CREATED)),
        updated_from: latest_lower_bound(positive(standard::UPDATED)),
    }
}

/// Two positive clauses on a field an issue has one value of ask for different values.
#[derive(Debug)]
struct Contradiction;

/// The one value `values` agree on, `None` when there's none.
fn single(values: impl Iterator<Item = String>) -> Result<Option<String>, Contradiction> {
    let mut found: Option<String> = None;
    for value in values {
        match &found {
            Some(first) if *first != value => return Err(Contradiction),
            Some(_) => {}
            None => found = Some(value),
        }
    }
    Ok(found)
}

/// The latest day `>=` and `>` date expressions start from (`>=2026-11-01` gives
/// `2026-11-01`). `>` is a day later, which the check after reading leaves out.
fn latest_lower_bound<'a>(expressions: impl Iterator<Item = &'a str>) -> Option<String> {
    expressions
        .filter_map(|expression| {
            let day = expression
                .strip_prefix(">=")
                .or_else(|| expression.strip_prefix('>'))?
                .trim();
            Some((time::parse(day)?, day.to_owned()))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, day)| day)
}

/// What [`passes`] needs to know of an issue besides the [`Issue`] Bruk gets.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts<'a> {
    /// Its column's state type.
    pub(crate) state: &'a str,
    /// Its column's name.
    pub(crate) column: &'a str,
    pub(crate) issue_type: Option<&'a str>,
    pub(crate) priority: Option<&'a str>,
    /// User ids.
    pub(crate) assignee: Option<&'a str>,
    pub(crate) delegate: Option<&'a str>,
    /// Who created it, once its details are read.
    pub(crate) author: Option<&'a str>,
    pub(crate) completed: bool,
}

/// Whether an issue passes `clause`: `issue` as Bruk gets it, `facts` the rest of what It's a Plan
/// says of it, `me` the key's own user id. `state` and `column` clauses don't apply to completed
/// issues. `@me` is checked by user id, since It's a Plan's usernames are optional. A clause the
/// module can't check doesn't pass, as nothing in the project would.
pub(crate) fn passes(
    clause: &IssueFilterClause,
    issue: &Issue,
    facts: &Facts,
    setup: &ProjectSetup,
    me: Option<&str>,
) -> bool {
    let value = clause.value.trim();
    if value.is_empty() {
        return true;
    }
    let positive = match clause.qualifier.as_str() {
        STATE | COLUMN if facts.completed => return true,
        STATE => facts.state.eq_ignore_ascii_case(value),
        COLUMN => facts.column.to_lowercase() == value.to_lowercase(),
        TYPE => facts
            .issue_type
            .is_some_and(|kind| kind.to_lowercase() == value.to_lowercase()),
        PRIORITY => facts.priority.unwrap_or("none").eq_ignore_ascii_case(value),
        DELEGATE => match facts.delegate {
            None => false,
            Some(_) if value == "*" => true,
            Some(delegate) if is_me(value) => Some(delegate) == me,
            Some(delegate) => {
                let wanted = normalize_handle(value);
                delegate == wanted || setup.handle(delegate, None).eq_ignore_ascii_case(&wanted)
            }
        },
        standard::ASSIGNEE if is_me(value) => me.is_some() && facts.assignee == me,
        standard::AUTHOR if is_me(value) => me.is_some() && facts.author == me,
        _ => return clause.matches(issue).unwrap_or(false),
    };
    positive != clause.negated
}

fn is_me(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("@me")
}
