//! The It's a Plan module against the test host: It's a Plan's API answered by the fake HTTP
//! service, the pane's saved settings and the picked keys kept in memory.

use std::{
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleSettingsHandler,
    issues::{
        Issue, IssueFilterClause, IssueList, IssueProject, IssueSourceProvider, TrackerState,
        WorkKind, WorkTarget,
    },
    secret::SecretString,
    services::{HttpError, HttpMethod, SettingsScope},
    settings::{
        Field, FieldKind, NoticeTone, SelectChoice, SettingActionOutcome, SettingsItem,
        SettingsMap, SettingsSchema,
    },
    testing::{HttpFixture, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    ItsAPlanModule,
    api::{ApiError, Client, Route, parse_retry_after, percent_encode},
    changes::{CUT_NOTE, Comment, MAX_COMMENT_CHARS},
    check_project_ref,
    config::{self, Origin, Server},
    filters, normalize_server, settings, time,
};

const SERVER: &str = "https://plan.example.com";
const ME: &str = "https://plan.example.com/api/me";
const PROJECT: &str = "https://plan.example.com/api/projects/acme.MKT";
/// The projects the key's owner is a member of, with what the key may do in each.
const PROJECTS: &str = "https://plan.example.com/api/projects?permissions=true";
const PANE: &str = "Settings › Modules › It's a Plan";
const PROJECT_PAGE: &str = "Project Settings › Issues & intake";
const PANE_KEY: &str = "iap-pane-0123456789";
/// What the clock says in every test.
const NOW: &str = "2026-12-06T12:00:00Z";
const PROJECT_KEY: &str = "iap-project-9876543210";

struct Fixture {
    _temp: TempDir,
    host: TestHost,
    module: ItsAPlanModule,
    /// How long each rate limit was waited out, in order.
    pauses: Arc<Mutex<Vec<Duration>>>,
    /// Whether a wait ends as if the call were cancelled during it.
    cancel_while_waiting: Arc<AtomicBool>,
    /// What the clock says, [`NOW`] unless a test moves it on.
    now: Arc<AtomicI64>,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let pauses: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let cancel_while_waiting = Arc::new(AtomicBool::new(false));
        let now = Arc::new(AtomicI64::new(time::parse(NOW).unwrap()));
        let module = {
            let (pauses, cancelled, clock) =
                (pauses.clone(), cancel_while_waiting.clone(), now.clone());
            ItsAPlanModule::with_parts(
                Arc::new(move |_: &CancelToken, wait: Duration| {
                    pauses.lock().unwrap().push(wait);
                    cancelled.load(Ordering::SeqCst)
                }),
                Arc::new(move || clock.load(Ordering::SeqCst)),
            )
        };
        let host = TestHost::for_module(&module, temp.path().join("home"));
        host.secrets().insert_picked("pane-key", PANE_KEY);
        host.secrets().insert_picked("project-key", PROJECT_KEY);
        Self {
            _temp: temp,
            host,
            module,
            pauses,
            cancel_while_waiting,
            now,
        }
    }

    /// Moves the clock on by `secs`.
    fn advance(&self, secs: i64) {
        self.now.fetch_add(secs, Ordering::SeqCst);
    }

    /// The project's page as people see it, the Project pop-up listing what the server and key
    /// it uses give.
    fn page(&self, values: Value) -> SettingsSchema {
        let page = self
            .source()
            .settings_page(&self.ctx(), &project(values), &CancelToken::new())
            .unwrap();
        page.validate().unwrap();
        page
    }

    /// The URL and `x-api-key` of each request for the projects, from the `since`th on.
    fn projects_read(&self, since: usize) -> Vec<(String, String)> {
        self.host.http().requests()[since..]
            .iter()
            .filter(|request| request.url == PROJECTS)
            .map(|request| {
                let key = request.headers.get("x-api-key").cloned();
                (request.url.clone(), key.unwrap_or_default())
            })
            .collect()
    }

    fn ctx(&self) -> ModuleContext {
        self.host.context()
    }

    fn pane(&self) -> Arc<dyn ModuleSettingsHandler> {
        self.module.settings_handler().unwrap()
    }

    fn source(&self) -> Arc<dyn IssueSourceProvider> {
        self.host
            .issue_sources(&self.module)
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    }

    /// Saves `values` on the pane, as Bruk does when people change it.
    fn save_pane(&self, values: Value) {
        self.host.settings().set(SettingsScope::Global, map(values));
    }

    fn test_connection(&self, values: Value) -> Result<SettingActionOutcome, ModuleError> {
        self.pane()
            .invoke_setting_action(&self.ctx(), settings::TEST_CONNECTION, &map(values))
    }

    fn test_and_sync(&self, project: &IssueProject) -> Result<IssueList, ModuleError> {
        self.source()
            .test_and_sync(&self.ctx(), project, &[], &CancelToken::new())
    }

    fn project_schema(&self) -> SettingsSchema {
        self.source()
            .settings_schema(&self.ctx(), &project(json!({})))
            .unwrap()
    }

    fn respond(&self, url: &str, fixture: HttpFixture) {
        self.host.http().respond(url, fixture);
    }

    fn urls(&self) -> Vec<String> {
        self.host
            .http()
            .requests()
            .into_iter()
            .map(|request| request.url)
            .collect()
    }

    fn pauses(&self) -> Vec<Duration> {
        self.pauses.lock().unwrap().clone()
    }

    /// The pane with a server, key and 7 days, the checks passing and an empty board: a project
    /// to sync, as most sync tests start.
    fn board(&self) -> IssueProject {
        self.save_pane(pane_values());
        self.respond(ME, signed_in());
        self.respond(PROJECT, board_answer(all_permissions()));
        for column in 1..=3 {
            self.serve(&open_url(column), vec![]);
        }
        self.serve(&done_url(WEEK_AGO), vec![]);
        project(json!({ "project": "acme.MKT" }))
    }

    /// Answers `url` with `issues`, as the list route does.
    fn serve(&self, url: &str, issues: Vec<Value>) {
        self.respond(url, HttpFixture::json(&Value::Array(issues)));
    }

    /// Answers the details of issues `numbers`, each created by Ada.
    fn serve_details(&self, numbers: impl IntoIterator<Item = u64>) {
        for number in numbers {
            self.respond(
                &details_url(number),
                details_answer(number, &format!("Body of {number}"), json!("u-1")),
            );
        }
    }

    fn list(
        &self,
        project: &IssueProject,
        filters: &[IssueFilterClause],
    ) -> Result<IssueList, ModuleError> {
        self.source()
            .list_issues(&self.ctx(), project, filters, &CancelToken::new())
    }

    /// The issues whose details were read, from the `since`th request on.
    fn details_read(&self, since: usize) -> Vec<String> {
        self.urls()[since..]
            .iter()
            .filter(|url| url.starts_with(&format!("{PROJECT}/issues/")))
            .cloned()
            .collect()
    }

    /// The columns whose lists were read, from the `since`th request on.
    fn lists_read(&self, since: usize) -> Vec<String> {
        self.urls()[since..]
            .iter()
            .filter(|url| url.starts_with(&format!("{PROJECT}/issues?")))
            .cloned()
            .collect()
    }
}

fn map(values: Value) -> SettingsMap {
    serde_json::from_value(values).unwrap()
}

fn project(values: Value) -> IssueProject {
    IssueProject::new(4, "web", "/src/web").with_settings(map(values))
}

/// The pane with a server and key, as Test Connection gets it.
fn pane_values() -> Value {
    json!({ "server": SERVER, "api_key": "pane-key", "completed_days": 7 })
}

fn signed_in() -> HttpFixture {
    HttpFixture::json(&json!({
        "authenticated": true,
        "user": {
            "id": "u-1",
            "name": "Ada Lovelace",
            "email": "ada@example.com",
            "username": "ada",
            "displayUsername": "Ada",
            "isAgent": false,
        },
    }))
}

fn signed_out() -> HttpFixture {
    HttpFixture::json(&json!({ "authenticated": false }))
}

fn all_permissions() -> Value {
    json!({
        "work_items": { "read": true, "edit": true },
        "labels": { "create": true },
    })
}

fn project_answer(permissions: Value, labels: Value) -> HttpFixture {
    HttpFixture::json(&json!({
        "project": {
            "id": 3,
            "teamId": 12,
            "teamRef": "acme",
            "key": "MKT",
            "ref": "acme.MKT",
            "name": "Marketing",
        },
        "columns": [],
        "labels": labels,
        "permissions": permissions,
        "viewer": { "role": "member", "teamRole": "member", "via": "team" },
    }))
}

fn error(status: u16, body: Value) -> HttpFixture {
    HttpFixture::status(status)
        .with_header("content-type", "application/json")
        .with_body(body.to_string())
}

fn message(err: &ModuleError) -> String {
    err.to_string()
}

/// Where the completed window starts when it's 7 days.
const WEEK_AGO: &str = "2026-11-29T12:00:00Z";

/// The project, on a board of every kind of column (given out of order, as the board's position
/// orders them), with labels, issue types, members (one without a username) and an AI agent.
fn board_answer(permissions: Value) -> HttpFixture {
    board_answer_with(
        permissions,
        json!([
            { "id": 10, "name": "bug", "color": "#d73a4a" },
            { "id": 11, "name": "agent-ready", "color": "#0e8a16" },
            { "id": 12, "name": "agent-working", "color": "#1d76db" },
        ]),
    )
}

fn board_answer_with(permissions: Value, labels: Value) -> HttpFixture {
    HttpFixture::json(&json!({
        "project": {
            "id": 3,
            "teamId": 12,
            "teamName": "Acme",
            "teamRef": "acme",
            "key": "MKT",
            "ref": "acme.MKT",
            "name": "Marketing",
        },
        "columns": [
            { "id": 4, "projectId": 3, "name": "Done", "stateType": "completed", "position": 4000 },
            { "id": 1, "projectId": 3, "name": "Backlog", "stateType": "backlog", "position": 1000 },
            { "id": 2, "projectId": 3, "name": "Todo", "stateType": "unstarted", "position": 2000 },
            { "id": 3, "projectId": 3, "name": "In Progress", "stateType": "started", "position": 3000 },
            { "id": 5, "projectId": 3, "name": "Canceled", "stateType": "canceled", "position": 5000 },
        ],
        "issueTypes": [{ "id": 20, "name": "Bug" }, { "id": 21, "name": "Feature" }],
        "labels": labels,
        "assignees": [
            { "userId": "u-1", "name": "Ada Lovelace", "email": "ada@example.com", "username": "ada", "kind": "member" },
            { "userId": "u-2", "name": "Grace Hopper", "email": "grace@example.com", "username": null, "kind": "member" },
            { "userId": "a-1", "name": "Triage", "email": "triage@agents.example.com", "username": "triage", "kind": "agent", "agentKind": "claude" },
        ],
        "permissions": permissions,
        "viewer": { "role": "member", "teamRole": "member", "via": "team" },
    }))
}

/// The list route's URL for a column, with `filters` before the sort.
fn list_url(column: u64, filters: &str) -> String {
    format!("{PROJECT}/issues?columnId={column}{filters}&sort=created&dir=asc&limit=500")
}

fn open_url(column: u64) -> String {
    list_url(column, "")
}

/// The completed column's URL, for issues changed since `updated_from`.
fn done_url(updated_from: &str) -> String {
    list_url(4, &format!("&updatedFrom={updated_from}"))
}

fn details_url(number: u64) -> String {
    format!("{PROJECT}/issues/{number}")
}

/// An issue as the list route gives it, created and last changed at `created`.
fn listed(number: u64, column: u64, created: &str) -> Value {
    let (name, state) = match column {
        1 => ("Backlog", "backlog"),
        2 => ("Todo", "unstarted"),
        3 => ("In Progress", "started"),
        4 => ("Done", "completed"),
        _ => ("Canceled", "canceled"),
    };
    json!({
        "id": 9000 + number,
        "sequenceNumber": number,
        "identifier": format!("MKT-{number}"),
        "title": format!("Issue {number}"),
        "columnId": column,
        "column": { "name": name, "stateType": state },
        "position": number * 1000,
        "typeId": 20,
        "assigneeUserId": null,
        "assignee": null,
        "delegateUserId": null,
        "priority": null,
        "labelIds": [],
        "archived": false,
        "createdAt": created,
        "updatedAt": created,
        "completedAt": null,
        "snippet": "",
    })
}

/// `issue` with `changes` in it.
fn with(mut issue: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        issue[key] = value.clone();
    }
    issue
}

/// An issue's details, with its description and who created it, but not when it was completed.
fn details_answer(number: u64, description: &str, created_by: Value) -> HttpFixture {
    HttpFixture::json(&json!({
        "id": 9000 + number,
        "sequenceNumber": number,
        "identifier": format!("MKT-{number}"),
        "title": format!("Issue {number}"),
        "description": description,
        "createdByUserId": created_by,
        "repositoryIssue": null,
    }))
}

/// `seconds` after 2026-11-01, as It's a Plan writes times.
fn at(seconds: i64) -> String {
    time::format(time::parse("2026-11-01").unwrap() + seconds)
}

/// `days` before [`NOW`].
fn days_ago(days: i64) -> String {
    time::format(time::parse(NOW).unwrap() - days * 86_400)
}

fn numbers(list: &IssueList) -> Vec<u32> {
    list.issues.iter().map(|issue| issue.number).collect()
}

fn clause(id: &str, value: &str) -> IssueFilterClause {
    filter(id, value, false)
}

fn not(id: &str, value: &str) -> IssueFilterClause {
    filter(id, value, true)
}

fn filter(id: &str, value: &str, negated: bool) -> IssueFilterClause {
    let qualifier = filters::filter_qualifiers()
        .into_iter()
        .find(|qualifier| qualifier.id == id)
        .unwrap_or_else(|| panic!("no qualifier {id}"));
    IssueFilterClause::new(&qualifier, value, negated)
}

fn field<'a>(schema: &'a SettingsSchema, id: &str) -> &'a Field {
    schema.field(id).unwrap_or_else(|| panic!("no field {id}"))
}

/// Where issue 12, whose internal id is 9012, is changed.
const ISSUE_12: &str = "https://plan.example.com/api/issues/9012";

/// Where the project's labels are created.
const LABELS: &str = "https://plan.example.com/api/projects/acme.MKT/labels";

/// The pane with a server and key, and the board's project: a project whose issues to change.
fn changing(f: &Fixture) -> IssueProject {
    f.save_pane(pane_values());
    f.respond(PROJECT, board_answer(all_permissions()));
    project(json!({ "project": "acme.MKT" }))
}

/// Issue `number` of project 3, as It's a Plan gives it by number: in `column` with `labels`.
fn found(number: u64, column: u64, labels: Value) -> HttpFixture {
    found_in(3, &format!("MKT-{number}"), number, column, labels)
}

/// Issue `number`, now in project `project_id` as `identifier`.
fn found_in(
    project_id: u64,
    identifier: &str,
    number: u64,
    column: u64,
    labels: Value,
) -> HttpFixture {
    HttpFixture::json(&json!({
        "id": 9000 + number,
        "projectId": project_id,
        "sequenceNumber": number,
        "identifier": identifier,
        "title": format!("Issue {number}"),
        "description": "",
        "columnId": column,
        "labelIds": labels,
        "createdByUserId": "u-1",
    }))
}

/// The board, with a second started column, In Review, and a second completed one, Released,
/// each after the first of its state.
fn status_board() -> HttpFixture {
    HttpFixture::json(&json!({
        "project": { "id": 3, "teamRef": "acme", "key": "MKT", "ref": "acme.MKT" },
        "columns": [
            { "id": 7, "name": "Released", "stateType": "completed", "position": 4500 },
            { "id": 6, "name": "In Review", "stateType": "started", "position": 3500 },
            { "id": 4, "name": "Done", "stateType": "completed", "position": 4000 },
            { "id": 1, "name": "Backlog", "stateType": "backlog", "position": 1000 },
            { "id": 2, "name": "Todo", "stateType": "unstarted", "position": 2000 },
            { "id": 3, "name": "In Progress", "stateType": "started", "position": 3000 },
            { "id": 5, "name": "Canceled", "stateType": "canceled", "position": 5000 },
        ],
        "labels": [],
        "permissions": all_permissions(),
    }))
}

/// The URL and JSON body of each request sent with `method`, in order.
fn sent(f: &Fixture, method: HttpMethod) -> Vec<(String, Value)> {
    f.host
        .http()
        .requests()
        .into_iter()
        .filter(|request| request.method == method)
        .map(|request| {
            let body = request
                .body
                .map_or(Value::Null, |body| serde_json::from_slice(&body).unwrap());
            (request.url, body)
        })
        .collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The handles in `text` that would mention someone: an `@` right before a letter, digit, `.`, `_` or `-`.
fn handles(text: &str) -> Vec<String> {
    text.match_indices('@')
        .filter_map(|(at, _)| {
            let rest = &text[at + 1..];
            let handle: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .collect();
            (!handle.is_empty()).then_some(handle)
        })
        .collect()
}

fn placeholder(field: &Field) -> Option<&str> {
    match &field.kind {
        FieldKind::Text { placeholder, .. } | FieldKind::SecretPicker { placeholder } => {
            placeholder.as_deref()
        }
        _ => None,
    }
}

#[test]
fn the_module_loads_with_its_pane_and_issue_source() {
    let f = Fixture::new();
    f.host.load(&f.module).unwrap();
    let manifest = f.module.manifest();
    assert_eq!(manifest.id, "bruk.itsaplan");
    assert_eq!(manifest.name, "It's a Plan");
    assert_eq!(
        manifest.description,
        "Issues from an It's a Plan project as a project's work, with comments, labels and status."
    );
    assert!(
        manifest
            .capabilities
            .contains(&Capability::network(Vec::<String>::new())),
        "any host, since the server is a setting"
    );
    assert!(manifest.capabilities.contains(&Capability::Settings));
    assert!(manifest.capabilities.contains(&Capability::Secrets));
    assert!(manifest.contributions.settings_pane);
    assert_eq!(manifest.contributions.issue_sources, ["itsaplan"]);

    let descriptor = f.source().descriptor();
    assert_eq!(descriptor.id, "itsaplan");
    assert_eq!(descriptor.name, "It's a Plan");
    assert_eq!(descriptor.badge, "IP");
    assert_eq!(
        descriptor.description,
        "Issues from one It's a Plan project"
    );
    assert_eq!(descriptor.trusted_authors_phrase(), "trusted authors");
    assert_eq!(
        descriptor.trusted_authors_note(),
        Some(
            "Who counts is chosen under Trusted authors above. Issues from anyone else wait in Unmatched, where you can still queue them yourself."
        )
    );

    let pane = f.pane().settings_schema(&f.ctx()).unwrap();
    pane.validate().unwrap();
    assert_eq!(pane.defaults(), map(json!({ "completed_days": 7 })));
    assert!(matches!(
        field(&pane, settings::API_KEY).kind,
        FieldKind::SecretPicker { .. }
    ));
    assert!(
        pane.items()
            .any(|item| item.id() == settings::TEST_CONNECTION)
    );

    let page = f.project_schema();
    page.validate().unwrap();
    // Only whose issues are trusted has defaults, which no pane would give: a default for the
    // server, key or completed window would hide the pane's value.
    assert_eq!(
        page.defaults(),
        map(json!({ "trust_members": true, "trust_agents": false, "trust_synced": false }))
    );
    // In the order they're filled in: the project is picked from what the server and key list.
    let ids: Vec<&str> = page.sections[0]
        .items
        .iter()
        .map(SettingsItem::id)
        .collect();
    assert_eq!(
        ids,
        [
            settings::SERVER,
            settings::API_KEY,
            settings::PROJECT,
            settings::COMPLETED_DAYS
        ]
    );
    // The server, key and completed window can be left to the pane, and a project left blank
    // mustn't keep the server and key above it from being saved.
    for id in [
        settings::SERVER,
        settings::API_KEY,
        settings::PROJECT,
        settings::COMPLETED_DAYS,
    ] {
        assert!(!field(&page, id).required, "{id}");
    }
    assert!(matches!(
        field(&page, settings::PROJECT).kind,
        FieldKind::Choice {
            allow_custom: false,
            ..
        }
    ));
}

#[test]
fn the_project_page_says_what_leaving_a_field_blank_gives() {
    let f = Fixture::new();
    let page = f.project_schema();
    let description = |id| field(&page, id).description.clone().unwrap();
    assert!(
        description(settings::SERVER).contains(&format!("One is needed, here or under {PANE}")),
        "{}",
        description(settings::SERVER)
    );
    assert_eq!(
        placeholder(field(&page, settings::SERVER)),
        Some("https://plan.example.com")
    );
    assert!(
        description(settings::API_KEY).contains(&format!("One is needed, here or under {PANE}"))
    );
    assert!(
        description(settings::COMPLETED_DAYS)
            .ends_with(&format!("Blank uses 7 days, from {PANE}."))
    );

    f.save_pane(
        json!({ "server": "https://plan.acme.dev", "api_key": "pane-key", "completed_days": 14 }),
    );
    let page = f.project_schema();
    let description = |id| field(&page, id).description.clone().unwrap();
    assert_eq!(
        description(settings::SERVER),
        format!("Blank uses https://plan.acme.dev, from {PANE}.")
    );
    assert_eq!(
        placeholder(field(&page, settings::SERVER)),
        Some("https://plan.acme.dev")
    );
    assert!(
        description(settings::API_KEY)
            .starts_with(&format!("Blank uses the key picked under {PANE}."))
    );
    assert_eq!(
        placeholder(field(&page, settings::API_KEY)),
        Some("Blank uses the key from Settings › Modules")
    );
    assert!(
        description(settings::COMPLETED_DAYS)
            .ends_with(&format!("Blank uses 14 days, from {PANE}."))
    );

    f.save_pane(json!({ "completed_days": 0 }));
    let page = f.project_schema();
    assert!(
        field(&page, settings::COMPLETED_DAYS)
            .description
            .as_deref()
            .unwrap()
            .ends_with(&format!("Blank uses 0 days, so none, from {PANE}."))
    );
}

#[test]
fn the_projects_own_values_win_over_the_panes() {
    let f = Fixture::new();
    f.save_pane(json!({ "server": "https://pane.example.com/", "api_key": "pane-key", "completed_days": 14 }));
    let resolve = |values: Value| config::resolve(&f.ctx(), &project(values)).unwrap();

    let from_pane = resolve(json!({ "project": "acme.MKT" }));
    assert_eq!(from_pane.project, "acme.MKT");
    assert_eq!(from_pane.server.base(), "https://pane.example.com");
    assert_eq!(from_pane.server_from, Origin::Module);
    assert_eq!(from_pane.key.expose(), PANE_KEY);
    assert_eq!(from_pane.key_from, Origin::Module);
    assert_eq!(from_pane.completed_days, 14);
    assert_eq!(from_pane.completed_days_from, Some(Origin::Module));

    let own = resolve(json!({
        "project": " acme.MKT ",
        "server": "https://plan.example.com/api/",
        "api_key": "project-key",
        "completed_days": 0,
    }));
    assert_eq!(own.project, "acme.MKT");
    assert_eq!(own.server.base(), SERVER);
    assert_eq!(own.server_from, Origin::Project);
    assert_eq!(own.key.expose(), PROJECT_KEY);
    assert_eq!(own.key_from, Origin::Project);
    assert_eq!(own.completed_days, 0, "0 is a value, not a blank");
    assert_eq!(own.completed_days_from, Some(Origin::Project));

    // Each setting on its own, and blanks leave it to the pane.
    let mixed = resolve(json!({
        "project": "acme.MKT",
        "server": "  ",
        "api_key": "project-key",
        "completed_days": null,
    }));
    assert_eq!(mixed.server_from, Origin::Module);
    assert_eq!(mixed.key_from, Origin::Project);
    assert_eq!(mixed.completed_days_from, Some(Origin::Module));
    assert_eq!(
        mixed.sources(),
        "Bruk used the server from Settings › Modules (https://pane.example.com) and the key picked for this project."
    );

    f.save_pane(json!({ "server": SERVER, "api_key": "pane-key" }));
    let fallback = resolve(json!({ "project": "MKT" }));
    assert_eq!(fallback.completed_days, 7, "the only built-in default");
    assert_eq!(fallback.completed_days_from, None);
}

#[test]
fn a_server_or_key_set_nowhere_names_both_places_and_sends_nothing() {
    let f = Fixture::new();
    let both_places =
        format!("for this project under {PROJECT_PAGE}, or for every project under {PANE}");

    let err = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        message(&err),
        format!("Set the It's a Plan server and pick an API key, {both_places}.")
    );

    let err = f
        .test_and_sync(&project(
            json!({ "project": "acme.MKT", "api_key": "project-key" }),
        ))
        .unwrap_err();
    assert_eq!(
        message(&err),
        format!("Set the It's a Plan server, {both_places}.")
    );

    f.save_pane(json!({ "server": SERVER }));
    let err = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap_err();
    assert_eq!(
        message(&err),
        format!("Pick an It's a Plan API key, {both_places}.")
    );

    f.save_pane(pane_values());
    let err = f.test_and_sync(&project(json!({}))).unwrap_err();
    assert_eq!(
        message(&err),
        format!("Pick the It's a Plan project under {PROJECT_PAGE} first.")
    );

    // A value saved before it was checked is caught before anything is sent too.
    let err = f
        .test_and_sync(&project(
            json!({ "project": "acme.MKT", "server": "http://plan.example.com" }),
        ))
        .unwrap_err();
    assert_eq!(
        message(&err),
        format!(
            "The It's a Plan server set under {PROJECT_PAGE} has to be an https:// address (https://plan.example.com)."
        )
    );
    assert!(f.urls().is_empty(), "requests were sent: {:?}", f.urls());
}

#[test]
fn a_picked_key_that_is_gone_says_where_it_was_picked() {
    let f = Fixture::new();
    f.save_pane(json!({ "server": SERVER, "api_key": "deleted-pane-key" }));
    let err = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap_err();
    assert_eq!(
        message(&err),
        format!(
            "The It's a Plan API key picked under {PANE} is no longer in Settings › Secrets. Pick another there."
        )
    );

    f.host.secrets().remove_picked("project-key");
    let err = f
        .test_and_sync(&project(
            json!({ "project": "acme.MKT", "api_key": "project-key" }),
        ))
        .unwrap_err();
    assert_eq!(
        message(&err),
        format!(
            "The It's a Plan API key picked for this project is no longer in Settings › Secrets. Pick another under {PROJECT_PAGE}."
        )
    );

    f.host.secrets().insert_picked("blank-key", "  ");
    let err = f
        .test_and_sync(&project(
            json!({ "project": "acme.MKT", "api_key": "blank-key" }),
        ))
        .unwrap_err();
    assert!(message(&err).ends_with("is empty. Replace it in Settings › Secrets."));
    assert!(f.urls().is_empty());
}

#[test]
fn validation_takes_https_addresses_project_refs_and_up_to_ninety_days() {
    let f = Fixture::new();
    let source = f.source();
    let pane = f.pane();
    let problems_on_page = |values: Value| -> Vec<String> {
        source
            .validate_settings(&f.ctx(), &project(values))
            .unwrap()
            .into_iter()
            .map(|problem| problem.field)
            .collect()
    };
    let problems_on_pane = |values: Value| -> Vec<String> {
        pane.validate_settings(&f.ctx(), &map(values))
            .unwrap()
            .into_iter()
            .map(|problem| problem.field)
            .collect()
    };

    for server in [
        "https://plan.example.org",
        "https://plan.example.org/api/",
        "HTTPS://Plan.Example.org:8443/tracker/",
        "https://[::1]:8443",
        " https://plan.example.org ",
    ] {
        assert!(
            problems_on_page(json!({ "server": server })).is_empty(),
            "{server}"
        );
        assert!(
            problems_on_pane(json!({ "server": server })).is_empty(),
            "{server}"
        );
    }
    assert_eq!(
        normalize_server("https://plan.example.org/api/").unwrap(),
        "https://plan.example.org"
    );
    assert_eq!(
        normalize_server("HTTPS://Plan.Example.org:8443/tracker/api").unwrap(),
        "https://plan.example.org:8443/tracker"
    );
    for server in [
        "http://plan.example.org",
        "https://plan.example.org/?team=acme",
        "https://plan.example.org/api#keys",
        "plan.example.org",
        "https://",
        "https://user@plan.example.org",
        "https://plan example.org",
        "https://plan.example.org:http",
    ] {
        assert_eq!(
            problems_on_page(json!({ "server": server })),
            ["server"],
            "{server}"
        );
        assert_eq!(
            problems_on_pane(json!({ "server": server })),
            ["server"],
            "{server}"
        );
    }
    assert_eq!(
        normalize_server("https://plan.example.org?x").unwrap_err(),
        "can't have a query (?…) or a fragment (#…)"
    );

    for reference in ["acme.MKT", "12.MKT", "MKT", "web-team.WEB2", "A"] {
        assert_eq!(check_project_ref(reference), Ok(reference), "{reference}");
        assert!(
            problems_on_page(json!({ "project": reference })).is_empty(),
            "{reference}"
        );
    }
    for reference in [
        "acme/MKT",
        "acme.mkt",
        ".MKT",
        "acme.",
        "a.MKT",
        "Acme.MKT",
        "acme-.MKT",
        "acme.MARKETING123",
        "acme.team.MKT",
        "1MKT",
    ] {
        assert_eq!(
            problems_on_page(json!({ "project": reference })),
            ["project"],
            "{reference}"
        );
    }

    for days in [0, 7, 90] {
        assert!(problems_on_page(json!({ "completed_days": days })).is_empty());
        assert!(problems_on_pane(json!({ "completed_days": days })).is_empty());
    }
    for days in [json!(91), json!(-1), json!("7"), json!(1.5)] {
        assert_eq!(
            problems_on_page(json!({ "completed_days": days })),
            ["completed_days"],
            "{days}"
        );
        assert_eq!(
            problems_on_pane(json!({ "completed_days": days })),
            ["completed_days"],
            "{days}"
        );
    }
    assert!(
        problems_on_page(json!({ "project": "", "server": "", "completed_days": null })).is_empty(),
        "blanks are left to the schema's required check and the pane"
    );
}

#[test]
fn the_key_goes_in_x_api_key_to_the_projects_own_server_only() {
    let f = Fixture::new();
    f.save_pane(json!({ "server": "https://pane.example.com", "api_key": "pane-key" }));
    f.respond(ME, signed_in());
    f.respond(PROJECT, board_answer(all_permissions()));
    for column in [1, 3] {
        f.serve(&open_url(column), vec![]);
    }
    f.serve(&open_url(2), vec![listed(1, 2, &at(1))]);
    f.serve(&done_url(WEEK_AGO), vec![]);
    f.serve_details([1]);
    let list = f
        .test_and_sync(&project(json!({
            "project": "acme.MKT",
            "server": "https://plan.example.com/api",
            "api_key": "project-key",
        })))
        .unwrap();
    assert_eq!(numbers(&list), [1]);

    assert_eq!(
        f.urls(),
        [
            ME.to_owned(),
            PROJECT.to_owned(),
            open_url(1),
            open_url(2),
            open_url(3),
            done_url(WEEK_AGO),
            details_url(1),
        ]
    );
    for request in f.host.http().requests() {
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(
            request.headers.get("x-api-key").map(String::as_str),
            Some(PROJECT_KEY)
        );
        assert_eq!(
            request.headers.get("Accept").map(String::as_str),
            Some("application/json")
        );
        assert!(!request.url.contains(PROJECT_KEY));
        for (name, value) in &request.headers {
            assert!(!value.contains(PANE_KEY), "the pane's key went in {name}");
            if name != "x-api-key" {
                assert!(!value.contains(PROJECT_KEY), "the key went in {name}");
            }
        }
    }
}

#[test]
fn the_key_is_in_no_error_or_log_line() {
    let f = Fixture::new();
    let project =
        project(json!({ "project": "acme.MKT", "server": SERVER, "api_key": "project-key" }));
    let mut errors = Vec::new();
    let mut fail_with = |me: HttpFixture, project_answer: Option<HttpFixture>| {
        f.respond(ME, me);
        if let Some(answer) = project_answer {
            f.respond(PROJECT, answer);
        }
        errors.push(message(&f.test_and_sync(&project).unwrap_err()));
        errors.push(message(
            &f.test_connection(json!({ "server": SERVER, "api_key": "project-key" }))
                .err()
                .unwrap_or(ModuleError::other("")),
        ));
    };
    fail_with(error(401, json!({ "error": "Invalid API key" })), None);
    fail_with(signed_out(), None);
    fail_with(HttpFixture::ok("<html>Welcome to nginx</html>"), None);
    fail_with(error(500, json!({ "error": "Database unavailable" })), None);
    fail_with(
        HttpFixture::status(429).with_header("Retry-After", "600"),
        None,
    );
    fail_with(
        signed_in(),
        Some(error(403, json!({ "error": "Forbidden" }))),
    );
    fail_with(
        signed_in(),
        Some(error(404, json!({ "error": "Not found" }))),
    );
    fail_with(
        signed_in(),
        Some(project_answer(
            json!({ "work_items": { "read": true } }),
            json!([]),
        )),
    );
    f.host.http().fail(
        ME,
        HttpError::Network {
            url: ME.to_owned(),
            message: "connection refused".to_owned(),
        },
    );
    errors.push(message(&f.test_and_sync(&project).unwrap_err()));

    for error in &errors {
        assert!(!error.contains(PROJECT_KEY), "{error}");
    }
    let records = f.host.log().records();
    assert!(!records.is_empty());
    for record in records {
        assert!(!record.message.contains(PROJECT_KEY), "{}", record.message);
        assert_eq!(record.target, "issues");
        assert!(
            record.message.starts_with("itsaplan."),
            "{}",
            record.message
        );
        assert!(
            record.message.contains("host=plan.example.com"),
            "{}",
            record.message
        );
    }
}

#[test]
fn errors_say_what_its_a_plan_answered() {
    let f = Fixture::new();
    let ctx = f.ctx();
    let server = Server::parse(SERVER).unwrap();
    let key = SecretString::new(PROJECT_KEY);
    let pause = |_: &CancelToken, _: Duration| false;
    let client = Client::new(&ctx, &server, &key, &pause).for_project("acme.MKT");
    let answer = |fixture: HttpFixture| {
        f.respond(PROJECT, fixture);
        client
            .call(&Route::project("acme.MKT"), &CancelToken::new())
            .unwrap_err()
    };
    let check = |fixture: HttpFixture, expected: &str, input: bool| {
        let err = answer(fixture);
        assert_eq!(err.describe(), expected);
        let err = err.into_module_error();
        assert_eq!(
            matches!(err, ModuleError::InvalidInput { .. }),
            input,
            "{err:?}"
        );
    };

    check(
        error(401, json!({ "error": "Invalid API key" })),
        "It's a Plan rejected the API key.",
        true,
    );
    check(
        error(403, json!({ "error": "Forbidden" })),
        "This API key can't read the project in acme.MKT.",
        true,
    );
    check(
        error(404, json!({ "error": "Not found" })),
        "No project acme.MKT that this key can read.",
        true,
    );
    check(
        error(
            409,
            json!({ "error": "Column is at its WIP limit", "code": "wip_limit_exceeded" }),
        ),
        "That column in acme.MKT is at its WIP limit, so It's a Plan didn't move the issue there.",
        false,
    );
    check(
        error(
            409,
            json!({ "error": "Checklist has open items", "code": "checklist_open" }),
        ),
        "It's a Plan won't complete an issue in acme.MKT while its checklists have open items.",
        false,
    );
    check(
        error(
            409,
            json!({ "error": "Conflict", "code": "something_else" }),
        ),
        "It's a Plan answered GET /api/projects/acme.MKT with HTTP 409: Conflict.",
        false,
    );
    check(
        error(500, json!({ "error": "Database unavailable" })),
        "It's a Plan answered GET /api/projects/acme.MKT with HTTP 500: Database unavailable.",
        false,
    );
    check(
        HttpFixture::status(502).with_body("<html><body>Bad gateway</body></html>"),
        "It's a Plan answered GET /api/projects/acme.MKT with HTTP 502.",
        false,
    );
    check(
        HttpFixture::status(503).with_body("upstream unavailable"),
        "It's a Plan answered GET /api/projects/acme.MKT with HTTP 503: upstream unavailable.",
        false,
    );

    // A 404 where every It's a Plan answers means the address is another server's.
    f.respond(
        ME,
        HttpFixture::status(404).with_body("<html>Not Found</html>"),
    );
    assert_eq!(
        client.call(&Route::me(), &CancelToken::new()).unwrap_err(),
        ApiError::NotItsAPlan {
            host: "plan.example.com".to_owned(),
            base: SERVER.to_owned(),
        }
    );
}

#[test]
fn a_short_rate_limit_is_waited_out_once_and_a_long_one_says_when_to_try_again() {
    let limited = |retry_after: Option<&str>| {
        let fixture = error(429, json!({ "error": "Too many requests" }));
        match retry_after {
            Some(value) => fixture.with_header("Retry-After", value),
            None => fixture,
        }
    };

    // Waited out once, then the call goes on.
    let f = Fixture::new();
    f.host
        .http()
        .respond_once(HttpMethod::Get, ME, limited(Some("5")));
    f.respond(ME, signed_in());
    assert_eq!(
        f.test_connection(pane_values()).unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    assert_eq!(f.pauses(), [Duration::from_secs(5)]);
    assert_eq!(f.urls(), [ME, ME]);

    // 30 s is waited; more isn't, nor is a delay It's a Plan didn't give in seconds.
    for (retry_after, waits, expected) in [
        (Some("30"), true, None),
        (Some("31"), false, Some("try again in 31 seconds.")),
        (Some("120"), false, Some("try again in 2 minutes.")),
        (None, false, Some("try again in a minute.")),
        (
            Some("Wed, 21 Oct 2026 07:28:00 GMT"),
            false,
            Some("try again in a minute."),
        ),
        (Some("soon"), false, Some("try again in a minute.")),
    ] {
        let f = Fixture::new();
        f.host
            .http()
            .respond_once(HttpMethod::Get, ME, limited(retry_after));
        f.respond(ME, signed_in());
        let outcome = f.test_connection(pane_values());
        match expected {
            None => assert!(outcome.is_ok(), "{retry_after:?}: {outcome:?}"),
            Some(expected) => {
                let err = outcome.unwrap_err();
                assert!(matches!(err, ModuleError::Other { .. }));
                assert_eq!(
                    message(&err),
                    format!("It's a Plan is limiting this API key's requests: {expected}"),
                    "{retry_after:?}"
                );
            }
        }
        assert_eq!(!f.pauses().is_empty(), waits, "{retry_after:?}");
        assert_eq!(f.urls().len(), if waits { 2 } else { 1 }, "{retry_after:?}");
    }

    // Limited again after the wait: it doesn't wait twice.
    let f = Fixture::new();
    f.host
        .http()
        .respond_once(HttpMethod::Get, ME, limited(Some("3")));
    f.respond(ME, limited(Some("3")));
    let err = f.test_connection(pane_values()).unwrap_err();
    assert!(message(&err).ends_with("try again in 3 seconds."));
    assert_eq!(f.pauses(), [Duration::from_secs(3)]);
    assert_eq!(f.urls().len(), 2);

    // Stopped while it waits: nothing more is sent.
    let f = Fixture::new();
    f.cancel_while_waiting.store(true, Ordering::SeqCst);
    f.host
        .http()
        .respond_once(HttpMethod::Get, ME, limited(Some("10")));
    f.respond(ME, signed_in());
    assert_eq!(
        f.test_connection(pane_values()),
        Err(ModuleError::Cancelled)
    );
    assert_eq!(f.urls(), [ME]);

    // Test & Sync waits the same way, for any of its calls.
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(ME, signed_in());
    f.host
        .http()
        .respond_once(HttpMethod::Get, PROJECT, limited(Some("2")));
    f.respond(PROJECT, project_answer(all_permissions(), json!([])));
    let list = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap();
    assert!(
        list.issues.is_empty(),
        "a project without columns has no issues"
    );
    assert_eq!(f.pauses(), [Duration::from_secs(2)]);
    assert_eq!(f.urls(), [ME, PROJECT, PROJECT]);
    assert!(
        f.host
            .log()
            .contains("itsaplan.rate_limited host=plan.example.com project=acme.MKT method=GET path=/api/projects/acme.MKT retry_after=2 then=wait")
    );
}

#[test]
fn test_connection_asks_the_panes_server_who_its_key_acts_as() {
    let f = Fixture::new();
    for (values, expected) in [
        (json!({}), "Set the server and pick an API key first."),
        (json!({ "api_key": "pane-key" }), "Set the server first."),
        (
            json!({ "server": SERVER, "api_key": "" }),
            "Pick an API key first.",
        ),
        (
            json!({ "server": "plan.example.com", "api_key": "pane-key" }),
            "The server has to be an https:// address (https://plan.example.com).",
        ),
        (
            json!({ "server": SERVER, "api_key": "deleted-key" }),
            "The It's a Plan API key picked here is no longer in Settings › Secrets. Pick another.",
        ),
    ] {
        let err = f.test_connection(values).unwrap_err();
        assert!(matches!(err, ModuleError::InvalidInput { .. }));
        assert_eq!(message(&err), expected);
    }
    assert!(f.urls().is_empty());

    f.respond(ME, signed_out());
    let err = f.test_connection(pane_values()).unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        message(&err),
        "It's a Plan at plan.example.com doesn't accept this API key: it's wrong or revoked, or its owner's account is deactivated."
    );

    let not_its_a_plan = "plan.example.com doesn't answer like an It's a Plan server. Check its address: the API should be at https://plan.example.com/api.";
    for answer in [
        HttpFixture::ok("<!doctype html><title>Welcome</title>"),
        HttpFixture::json(&json!({ "status": "ok" })),
        HttpFixture::json(&json!([1, 2, 3])),
        HttpFixture::status(404).with_body("Not Found"),
    ] {
        f.respond(ME, answer);
        assert_eq!(
            message(&f.test_connection(pane_values()).unwrap_err()),
            not_its_a_plan
        );
    }

    // The values on the pane are the ones checked, before they're saved.
    f.save_pane(json!({ "server": "https://old.example.com", "api_key": "project-key" }));
    f.respond(ME, signed_in());
    let before = f.urls().len();
    assert_eq!(
        f.test_connection(pane_values()).unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    let sent = &f.host.http().requests()[before..];
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, ME);
    assert_eq!(
        sent[0].headers.get("x-api-key").map(String::as_str),
        Some(PANE_KEY)
    );

    // Once saved, the pane shows who the key acts as, until a check fails.
    let acts_as = |f: &Fixture| {
        f.pane()
            .settings_schema(&f.ctx())
            .unwrap()
            .items()
            .find_map(|item| match item {
                SettingsItem::InfoRow(row) if row.id == "account" => Some(row.value.clone()),
                _ => None,
            })
    };
    assert_eq!(
        acts_as(&f),
        None,
        "the saved values weren't the ones checked"
    );
    f.save_pane(pane_values());
    assert_eq!(acts_as(&f).as_deref(), Some("Ada Lovelace (@ada)"));
    f.respond(ME, signed_out());
    assert!(f.test_connection(pane_values()).is_err());
    assert_eq!(acts_as(&f), None);
    assert!(
        f.host
            .log()
            .contains("itsaplan.connection.tested host=plan.example.com ok=false")
    );
}

#[test]
fn test_and_sync_says_whats_wrong_and_where_the_server_and_key_came_from() {
    let from_pane_with_own_key = json!({ "project": "acme.MKT", "api_key": "project-key" });
    let own_server_with_panes_key =
        json!({ "project": "acme.MKT", "server": "https://plan.example.com/" });
    let pane_server_own_key = "Bruk used the server from Settings › Modules (https://plan.example.com) and the key picked for this project.";
    let own_server_pane_key = "Bruk used the server set for this project (https://plan.example.com) and the key from Settings › Modules.";
    let run = |values: &Value, me: HttpFixture, answer: Option<HttpFixture>| {
        let f = Fixture::new();
        f.save_pane(json!({ "server": "https://plan.example.com", "api_key": "pane-key" }));
        f.respond(ME, me);
        if let Some(answer) = answer {
            f.respond(PROJECT, answer);
        }
        let err = f.test_and_sync(&project(values.clone())).unwrap_err();
        (f, err)
    };

    let (_, err) = run(&from_pane_with_own_key, signed_out(), None);
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        message(&err),
        format!(
            "It's a Plan at plan.example.com doesn't accept this API key: it's wrong or revoked, or its owner's account is deactivated. {pane_server_own_key}"
        )
    );

    let (_, err) = run(
        &own_server_with_panes_key,
        HttpFixture::ok("<html></html>"),
        None,
    );
    assert!(
        message(&err).starts_with("plan.example.com doesn't answer like an It's a Plan server.")
    );
    assert!(message(&err).ends_with(own_server_pane_key));

    let (_, err) = run(
        &own_server_with_panes_key,
        signed_in(),
        Some(error(404, json!({ "error": "Project not found" }))),
    );
    assert_eq!(
        message(&err),
        format!("No project acme.MKT that this key can read. {own_server_pane_key}")
    );

    let (_, err) = run(
        &from_pane_with_own_key,
        signed_in(),
        Some(project_answer(
            json!({ "work_items": { "read": false, "edit": false }, "labels": { "create": false } }),
            json!([]),
        )),
    );
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        message(&err),
        format!("This API key can't read work items in acme.MKT. {pane_server_own_key}")
    );

    // Bruk works only on issues it can change: reading them isn't enough.
    let (_, err) = run(
        &from_pane_with_own_key,
        signed_in(),
        Some(project_answer(
            json!({ "work_items": { "read": true, "edit": false }, "labels": { "create": true } }),
            json!([]),
        )),
    );
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        message(&err),
        format!(
            "This API key can read issues in acme.MKT but can't change them. Bruk works only on issues it can comment on, label and move, so use a key whose owner can edit the project's work items. {pane_server_own_key}"
        )
    );

    // A key that can't create labels doesn't stop the check. When listing then fails, its error
    // carries what the check found too.
    let no_labels =
        json!({ "work_items": { "read": true, "edit": true }, "labels": { "create": false } });
    let f = Fixture::new();
    f.save_pane(json!({ "server": "https://plan.example.com", "api_key": "pane-key" }));
    f.respond(ME, signed_in());
    f.respond(
        PROJECT,
        board_answer_with(no_labels.clone(), json!([{ "id": 10, "name": "bug" }])),
    );
    f.respond(
        &open_url(1),
        error(500, json!({ "error": "Database unavailable" })),
    );
    let err = f
        .test_and_sync(&project(own_server_with_panes_key.clone()))
        .unwrap_err();
    assert!(matches!(err, ModuleError::Other { .. }));
    assert_eq!(
        message(&err),
        format!(
            "This API key can't create labels in acme.MKT, so the agent-working label works only once the project has it. It's a Plan answered GET /api/projects/acme.MKT/issues?columnId=1&sort=created&dir=asc&limit=500 with HTTP 500: Database unavailable. {own_server_pane_key}"
        )
    );
    for column in 1..=3 {
        f.serve(&open_url(column), vec![]);
    }
    f.serve(&done_url(WEEK_AGO), vec![]);
    assert!(
        f.test_and_sync(&project(own_server_with_panes_key.clone()))
            .is_ok()
    );
    assert!(f.host.log().contains(
        "itsaplan.check.passed host=plan.example.com project=acme.MKT server_from=project key_from=module completed_days=7 completed_days_from=default trust=members notes=1"
    ));

    for (permissions, labels) in [
        (no_labels, json!([{ "id": 2, "name": "Agent-Working" }])),
        (all_permissions(), json!([])),
    ] {
        let f = Fixture::new();
        f.save_pane(json!({ "server": "https://plan.example.com", "api_key": "pane-key" }));
        f.respond(ME, signed_in());
        f.respond(PROJECT, project_answer(permissions, labels));
        let list = f
            .test_and_sync(&project(from_pane_with_own_key.clone()))
            .unwrap();
        assert_eq!(list.source_label, "acme.MKT");
        assert!(list.issues.is_empty());
        assert!(f.host.log().contains(
            "itsaplan.check.passed host=plan.example.com project=acme.MKT server_from=module key_from=project completed_days=7 completed_days_from=default trust=members notes=0"
        ));
    }
}

#[test]
fn a_bare_key_names_the_project_by_the_ref_it_answers_with() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(ME, signed_in());
    f.respond(
        "https://plan.example.com/api/projects/MKT",
        project_answer(json!({ "work_items": { "read": false } }), json!([])),
    );
    let err = f
        .test_and_sync(&project(json!({ "project": "MKT" })))
        .unwrap_err();
    assert!(message(&err).starts_with("This API key can't read work items in acme.MKT."));
    assert_eq!(f.urls()[1], "https://plan.example.com/api/projects/MKT");
}

#[test]
fn a_comment_goes_to_the_issues_id_with_every_handle_broken() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(&details_url(12), found(12, 2, json!([])));
    f.host.http().respond_to(
        HttpMethod::Post,
        format!("{ISSUE_12}/comments"),
        HttpFixture::status(201).with_body(json!({ "id": 1 }).to_string()),
    );
    f.source()
        .comment_on_issue(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            "Done, @ada. cc @triage and @Grace-H; mail ada@example.com. `@Override` too. @ and @@ aren't handles.",
            &CancelToken::new(),
        )
        .unwrap();

    // The issue is found by its number, then commented on by its id; the project isn't read.
    assert_eq!(f.urls(), [details_url(12), format!("{ISSUE_12}/comments")]);
    let posted = sent(&f, HttpMethod::Post);
    let body = posted[0].1["body"].as_str().unwrap();
    assert_eq!(
        body,
        "Done, @\u{200B}ada. cc @\u{200B}triage and @\u{200B}Grace-H; mail ada@\u{200B}example.com. `@\u{200B}Override` too. @ and @@ aren't handles."
    );
    assert_eq!(handles(body), Vec::<String>::new());
    let request = &f.host.http().requests()[1];
    assert_eq!(
        request.headers.get("Content-Type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        request.headers.get("x-api-key").map(String::as_str),
        Some(PANE_KEY)
    );

    // A refusal people can act on says where the server and key came from.
    f.host.http().respond_to(
        HttpMethod::Post,
        format!("{ISSUE_12}/comments"),
        error(403, json!({ "error": "Forbidden" })),
    );
    let err = f
        .source()
        .comment_on_issue(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            "Done",
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    assert_eq!(
        message(&err),
        format!(
            "This API key can't comment on issues in acme.MKT. Bruk used the server from Settings › Modules ({SERVER}) and the key from Settings › Modules."
        )
    );
}

#[test]
fn an_empty_comment_is_refused_and_a_long_one_is_cut_to_what_its_a_plan_takes() {
    let f = Fixture::new();
    let project = changing(&f);
    for body in ["", "  \n\t "] {
        let err = f
            .source()
            .comment_on_issue(
                &f.ctx(),
                &project,
                WorkTarget::issue(12),
                body,
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
        assert_eq!(
            message(&err),
            "The comment is empty, and It's a Plan takes only comments with text in them."
        );
    }
    assert!(f.urls().is_empty());

    f.respond(&details_url(12), found(12, 2, json!([])));
    f.host.http().respond_to(
        HttpMethod::Post,
        format!("{ISSUE_12}/comments"),
        HttpFixture::status(201),
    );
    f.source()
        .comment_on_issue(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &"word ".repeat(12_000),
            &CancelToken::new(),
        )
        .unwrap();
    let posted = sent(&f, HttpMethod::Post);
    let body = posted[0].1["body"].as_str().unwrap();
    assert!(body.starts_with("word word "));
    assert!(body.ends_with(CUT_NOTE), "{}", &body[body.len() - 100..]);
    assert!(body.encode_utf16().count() <= MAX_COMMENT_CHARS);
    assert!(body.encode_utf16().count() > MAX_COMMENT_CHARS - 100);
}

#[test]
fn comments_are_cut_by_utf16_code_units_closing_a_code_block_the_cut_leaves_open() {
    let units = |text: &str| text.encode_utf16().count();

    let short = Comment::new("Fixed in abc123.").unwrap();
    assert_eq!(short.text, "Fixed in abc123.");
    assert!(!short.cut);

    let exact = "a".repeat(MAX_COMMENT_CHARS);
    assert_eq!(Comment::new(&exact).unwrap().text, exact);

    // Emoji take two code units each, as It's a Plan counts: 30,000 of them are too many.
    let emoji = Comment::new(&"😀".repeat(30_000)).unwrap();
    assert!(emoji.cut);
    assert!(units(&emoji.text) <= MAX_COMMENT_CHARS);
    assert!(
        emoji
            .text
            .trim_end_matches(CUT_NOTE)
            .chars()
            .all(|c| c == '😀')
    );

    // A cut inside a code block closes it with its own fence, so the note reads as text.
    let code = format!("Log:\n\n~~~~text\n{}", "line\n".repeat(20_000));
    let cut = Comment::new(&code).unwrap();
    assert!(cut.cut);
    let before_note = cut.text.strip_suffix(CUT_NOTE).unwrap();
    let (kept, fence) = before_note.rsplit_once('\n').unwrap();
    assert_eq!(fence, "~~~~");
    assert!(
        "line".starts_with(kept.rsplit('\n').next().unwrap()),
        "{kept}"
    );
    assert!(units(&cut.text) <= MAX_COMMENT_CHARS);

    // One the cut leaves closed gets no fence.
    let closed = format!("```\nfn main() {{}}\n```\n{}", "text ".repeat(20_000));
    let cut = Comment::new(&closed).unwrap();
    let kept = cut.text.strip_suffix(CUT_NOTE).unwrap();
    let last_line = kept.rsplit('\n').next().unwrap();
    assert!(last_line.starts_with("text text") && !last_line.contains('`'));

    // Handles are broken before the cut, so the text still fits with every break in it.
    let handles_only = Comment::new(&"@ada ".repeat(12_000)).unwrap();
    assert!(handles_only.cut);
    assert_eq!(handles_only.broken, 12_000);
    assert!(units(&handles_only.text) <= MAX_COMMENT_CHARS);
    assert_eq!(handles(&handles_only.text), Vec::<String>::new());
}

#[test]
fn labels_are_set_by_id_in_one_patch_creating_those_the_project_hasnt_got() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(&details_url(12), found(12, 2, json!([10, 11])));
    f.host.http().respond_to(
        HttpMethod::Post,
        LABELS,
        HttpFixture::status(201).with_body(
            json!({ "id": 13, "projectId": 3, "groupId": null, "name": "needs-review", "color": "#cccccc" })
                .to_string(),
        ),
    );
    f.host
        .http()
        .respond_to(HttpMethod::Patch, ISSUE_12, HttpFixture::json(&json!({})));
    f.source()
        .update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&["Agent-Working", "needs-review", " "]),
            &strings(&["AGENT-READY", "wontfix"]),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        sent(&f, HttpMethod::Post),
        [(LABELS.to_owned(), json!({ "name": "needs-review" }))]
    );
    // agent-working by its id, the new label by the id It's a Plan gave it, agent-ready gone and
    // wontfix, which the project hasn't got, nothing to remove.
    assert_eq!(
        sent(&f, HttpMethod::Patch),
        [(ISSUE_12.to_owned(), json!({ "labelIds": [10, 12, 13] }))]
    );

    // Adding a label the issue has and removing one it hasn't changes nothing, so nothing is sent.
    let before = f.urls().len();
    f.source()
        .update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&["BUG"]),
            &strings(&["agent-working", "nonexistent"]),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(f.urls()[before..], [PROJECT.to_owned(), details_url(12)]);
    assert_eq!(sent(&f, HttpMethod::Patch).len(), 1);

    // Nor does a call with no labels in it, which reads nothing.
    f.source()
        .update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&[" "]),
            &[],
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(f.urls().len(), before + 2);
}

#[test]
fn a_label_someone_has_just_made_is_read_again_and_set() {
    let f = Fixture::new();
    let project = changing(&f);
    let http = f.host.http();
    let labels = |extra: Option<Value>| {
        let mut labels = vec![
            json!({ "id": 10, "name": "bug", "color": "#d73a4a" }),
            json!({ "id": 11, "name": "agent-ready", "color": "#0e8a16" }),
        ];
        labels.extend(extra);
        board_answer_with(all_permissions(), Value::Array(labels))
    };
    // The project hasn't got agent-working when it's read, and has it by the time it's created.
    http.respond_once(HttpMethod::Get, PROJECT, labels(None));
    http.respond_once(
        HttpMethod::Get,
        PROJECT,
        labels(Some(
            json!({ "id": 14, "name": "agent-working", "color": "#1d76db" }),
        )),
    );
    f.respond(&details_url(12), found(12, 3, json!([11])));
    http.respond_to(
        HttpMethod::Post,
        LABELS,
        error(409, json!({ "error": "A label with that name exists" })),
    );
    http.respond_to(HttpMethod::Patch, ISSUE_12, HttpFixture::json(&json!({})));
    f.source()
        .update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&["agent-working"]),
            &[],
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        f.urls(),
        [
            PROJECT.to_owned(),
            details_url(12),
            LABELS.to_owned(),
            PROJECT.to_owned(),
            ISSUE_12.to_owned(),
        ]
    );
    assert_eq!(
        sent(&f, HttpMethod::Patch),
        [(ISSUE_12.to_owned(), json!({ "labelIds": [11, 14] }))]
    );
}

#[test]
fn a_label_that_cant_be_created_is_reported_while_the_other_changes_apply() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(&details_url(12), found(12, 2, json!([10, 11])));
    f.host.http().respond_to(
        HttpMethod::Post,
        LABELS,
        error(403, json!({ "error": "Forbidden" })),
    );
    f.host
        .http()
        .respond_to(HttpMethod::Patch, ISSUE_12, HttpFixture::json(&json!({})));
    let update = || {
        f.source().update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&["needs-review", "agent-working"]),
            &strings(&["agent-ready"]),
            &CancelToken::new(),
        )
    };
    let err = update().unwrap_err();
    assert_eq!(
        message(&err),
        "couldn't add 'needs-review': This API key can't create labels in acme.MKT."
    );
    assert_eq!(
        sent(&f, HttpMethod::Patch),
        [(ISSUE_12.to_owned(), json!({ "labelIds": [10, 12] }))]
    );

    // When setting them fails, the error names every change it carried.
    f.host.http().respond_to(
        HttpMethod::Patch,
        ISSUE_12,
        error(403, json!({ "error": "Forbidden" })),
    );
    assert_eq!(
        message(&update().unwrap_err()),
        "couldn't add 'needs-review': This API key can't create labels in acme.MKT.; couldn't add 'agent-working' or remove 'agent-ready': This API key can't change issues in acme.MKT."
    );
}

#[test]
fn a_status_moves_the_issue_to_the_first_column_of_its_state_or_by_name() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(PROJECT, status_board());
    f.host
        .http()
        .respond_to(HttpMethod::Patch, ISSUE_12, HttpFixture::json(&json!({})));
    let cases: [(&str, u64); 15] = [
        ("backlog", 1),
        ("unstarted", 2),
        ("started", 3),
        ("completed", 4),
        ("canceled", 5),
        (" Started ", 3),
        ("in progress", 3),
        ("In Review", 6),
        ("DONE", 4),
        ("released", 7),
        ("closed", 4),
        ("not_planned", 5),
        ("not planned", 5),
        ("open", 2),
        ("reopen", 2),
    ];
    for (status, column) in cases {
        // From a column of no state the status names.
        let from = if column == 5 { 1 } else { 5 };
        f.respond(&details_url(12), found(12, from, json!([])));
        let before = f.urls().len();
        f.source()
            .set_status(
                &f.ctx(),
                &project,
                WorkTarget::issue(12),
                status,
                &CancelToken::new(),
            )
            .unwrap_or_else(|err| panic!("{status}: {err}"));
        assert_eq!(
            f.urls()[before..],
            [PROJECT.to_owned(), details_url(12), ISSUE_12.to_owned()],
            "{status}"
        );
        assert_eq!(
            sent(&f, HttpMethod::Patch).last().unwrap().1,
            json!({ "columnId": column }),
            "{status}"
        );
    }

    // An issue that has the status already stays where it is: In Review is started, Released is
    // completed. A column named moves it even from another of the same state.
    for (status, from, moved) in [
        ("started", 6, false),
        ("closed", 7, false),
        ("In Review", 6, false),
        ("In Progress", 6, true),
    ] {
        f.respond(&details_url(12), found(12, from, json!([])));
        let patches = sent(&f, HttpMethod::Patch).len();
        f.source()
            .set_status(
                &f.ctx(),
                &project,
                WorkTarget::issue(12),
                status,
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(
            sent(&f, HttpMethod::Patch).len(),
            patches + usize::from(moved),
            "{status}"
        );
    }
}

#[test]
fn an_unknown_status_names_the_states_and_the_projects_columns() {
    let f = Fixture::new();
    let project = changing(&f);
    let err = f
        .source()
        .set_status(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            "doing",
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    assert_eq!(
        message(&err),
        "It's a Plan issues can't be moved to `doing`. Use a state (`backlog`, `unstarted`, `started`, `completed` or `canceled`), one of acme.MKT's columns by name (Backlog, Todo, In Progress, Done or Canceled), or GitHub's `open`, `closed` or `not_planned`."
    );
    // Nothing is asked of the issue.
    assert_eq!(f.urls(), [PROJECT]);

    // A state the board has no column of moves nowhere.
    let without_canceled = HttpFixture::json(&json!({
        "project": { "id": 3, "teamRef": "acme", "key": "MKT", "ref": "acme.MKT" },
        "columns": [
            { "id": 1, "name": "Backlog", "stateType": "backlog", "position": 1000 },
            { "id": 4, "name": "Done", "stateType": "completed", "position": 4000 },
        ],
        "labels": [],
        "permissions": all_permissions(),
    }));
    f.respond(PROJECT, without_canceled);
    let err = f
        .source()
        .set_status(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            "not_planned",
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        message(&err),
        "acme.MKT has no canceled column to move the issue to (`not_planned`)."
    );
}

#[test]
fn a_move_its_a_plan_refuses_says_why_in_plain_words() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(&details_url(12), found(12, 2, json!([])));
    let refused = |status: &str, body: Value| {
        f.host
            .http()
            .respond_to(HttpMethod::Patch, ISSUE_12, error(409, body));
        let err = f
            .source()
            .set_status(
                &f.ctx(),
                &project,
                WorkTarget::issue(12),
                status,
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(matches!(err, ModuleError::Other { .. }), "{err:?}");
        message(&err)
    };
    assert_eq!(
        refused(
            "started",
            json!({ "error": "Column is at its WIP limit", "code": "wip_limit_exceeded" })
        ),
        "In Progress is at its WIP limit, so MKT-12 stays where it is."
    );
    assert_eq!(
        refused(
            "closed",
            json!({ "error": "Checklist has open items", "code": "checklist_open" })
        ),
        "MKT-12 has open checklist items, so it can't move to Done."
    );
}

#[test]
fn an_issue_moved_to_another_project_gets_comments_but_keeps_its_labels_and_column() {
    let f = Fixture::new();
    let project = changing(&f);
    // It still answers to MKT-12, from project 8, as OPS-4.
    f.respond(&details_url(12), found_in(8, "OPS-4", 12, 40, json!([70])));
    f.host.http().respond_to(
        HttpMethod::Post,
        format!("{ISSUE_12}/comments"),
        HttpFixture::status(201),
    );
    let cancel = CancelToken::new();
    f.source()
        .comment_on_issue(&f.ctx(), &project, WorkTarget::issue(12), "Done", &cancel)
        .unwrap();
    assert_eq!(
        sent(&f, HttpMethod::Post),
        [(format!("{ISSUE_12}/comments"), json!({ "body": "Done" }))]
    );

    let err = f
        .source()
        .update_labels(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            &strings(&["agent-working"]),
            &[],
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    assert_eq!(
        message(&err),
        "MKT-12 was moved out of acme.MKT and is now OPS-4, so Bruk left its labels alone."
    );
    let err = f
        .source()
        .set_status(
            &f.ctx(),
            &project,
            WorkTarget::issue(12),
            "started",
            &cancel,
        )
        .unwrap_err();
    assert_eq!(
        message(&err),
        "MKT-12 was moved out of acme.MKT and is now OPS-4, so Bruk didn't move it."
    );
    assert!(sent(&f, HttpMethod::Patch).is_empty());
    assert_eq!(sent(&f, HttpMethod::Post).len(), 1);
}

#[test]
fn an_unknown_issue_number_is_not_found_by_its_identifier() {
    let f = Fixture::new();
    let project = changing(&f);
    f.respond(
        &details_url(99),
        error(404, json!({ "error": "Not found" })),
    );
    let cancel = CancelToken::new();
    let source = f.source();
    let ctx = f.ctx();
    let errors = [
        source
            .comment_on_issue(&ctx, &project, WorkTarget::issue(99), "Done", &cancel)
            .unwrap_err(),
        source
            .update_labels(
                &ctx,
                &project,
                WorkTarget::issue(99),
                &strings(&["agent-working"]),
                &[],
                &cancel,
            )
            .unwrap_err(),
        source
            .set_status(&ctx, &project, WorkTarget::issue(99), "closed", &cancel)
            .unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err, ModuleError::not_found("MKT-99 in acme.MKT"));
        assert_eq!(message(&err), "MKT-99 in acme.MKT wasn't found");
    }
    assert!(
        f.host
            .http()
            .requests()
            .iter()
            .all(|request| request.method == HttpMethod::Get)
    );
}
#[test]
fn path_segments_are_percent_encoded_and_retry_after_is_read_in_seconds() {
    assert_eq!(percent_encode("acme.MKT"), "acme.MKT");
    assert_eq!(percent_encode("a b/c?d#é"), "a%20b%2Fc%3Fd%23%C3%A9");
    let f = Fixture::new();
    let ctx = f.ctx();
    let server = Server::parse(SERVER).unwrap();
    let key = SecretString::new(PROJECT_KEY);
    let pause = |_: &CancelToken, _: Duration| false;
    let client = Client::new(&ctx, &server, &key, &pause);
    assert!(
        client
            .call(&Route::project("a b/../c"), &CancelToken::new())
            .is_err()
    );
    assert_eq!(
        f.urls(),
        ["https://plan.example.com/api/projects/a%20b%2F..%2Fc"]
    );

    assert_eq!(parse_retry_after("5"), Some(5));
    assert_eq!(parse_retry_after(" 12 "), Some(12));
    for value in ["", "1.5", "-3", "Wed, 21 Oct 2026 07:28:00 GMT"] {
        assert_eq!(parse_retry_after(value), None, "{value}");
    }
}

#[test]
fn a_sync_reads_the_open_columns_and_issues_completed_in_the_window_but_never_the_board() {
    let f = Fixture::new();
    let p = f.board();
    f.serve(&open_url(1), vec![listed(1, 1, &at(1))]);
    // Without its identifier, an issue is named by the project's key and its number, as It's a
    // Plan names it.
    f.serve(
        &open_url(2),
        vec![with(listed(2, 2, &at(2)), json!({ "identifier": null }))],
    );
    f.serve(&open_url(3), vec![listed(3, 3, &at(3))]);
    f.serve(
        &done_url(WEEK_AGO),
        vec![
            with(
                listed(4, 4, &at(4)),
                json!({ "updatedAt": "2026-12-05T14:49:59Z", "completedAt": "2026-12-05T14:49:59Z" }),
            ),
            // Changed this week, but completed before it.
            with(
                listed(5, 4, &at(5)),
                json!({ "updatedAt": "2026-12-01T09:00:00Z", "completedAt": "2026-11-20T09:00:00Z" }),
            ),
            // In a completed column without saying when it was completed.
            with(
                listed(6, 4, &at(6)),
                json!({ "updatedAt": "2026-12-02T09:00:00Z" }),
            ),
        ],
    );
    f.serve_details(1..=6);

    let list = f.list(&p, &[]).unwrap();
    assert_eq!(list.source_label, "acme.MKT");
    assert!(list.server_filtered);
    assert!(list.complete);
    assert_eq!(numbers(&list), [1, 2, 3, 4]);
    let states: Vec<&str> = list
        .issues
        .iter()
        .map(|issue| issue.state.as_str())
        .collect();
    assert_eq!(states, ["backlog", "unstarted", "started", "completed"]);
    let keys: Vec<String> = list.issues.iter().map(Issue::reference).collect();
    assert_eq!(keys, ["MKT-1", "MKT-2", "MKT-3", "MKT-4"]);
    assert!(list.issues[..3].iter().all(|issue| !issue.is_completed()));
    assert_eq!(
        list.issues[3].completed_at.as_deref(),
        Some("2026-12-05T14:49:59Z")
    );
    assert_eq!(
        f.urls(),
        [
            PROJECT.to_owned(),
            open_url(1),
            open_url(2),
            open_url(3),
            done_url(WEEK_AGO),
            details_url(1),
            details_url(2),
            details_url(3),
            details_url(4),
        ],
        "the canceled column, the board and what's left out aren't read"
    );
}

#[test]
fn pages_go_on_from_the_last_created_at_and_drop_issues_read_already() {
    let f = Fixture::new();
    let p = f.board();
    let todo: Vec<Value> = (1..=600).map(|n| listed(n, 2, &at(n as i64))).collect();
    f.serve(&open_url(2), todo[..500].to_vec());
    // `createdFrom` takes in the issue the page ended on.
    f.serve(
        &list_url(2, &format!("&createdFrom={}", at(500))),
        todo[499..].to_vec(),
    );
    f.serve_details(1..=600);
    let list = f.list(&p, &[]).unwrap();
    assert!(list.complete);
    assert_eq!(numbers(&list), (1..=600).collect::<Vec<u32>>());
    assert_eq!(f.details_read(0).len(), 600, "each issue's details once");

    // A full page created in the same instant can't be paged past: the column stops there.
    let f = Fixture::new();
    let p = f.board();
    let same: Vec<Value> = (1..=500).map(|n| listed(n, 2, &at(0))).collect();
    f.serve(&open_url(2), same.clone());
    f.serve(&list_url(2, &format!("&createdFrom={}", at(0))), same);
    f.serve_details(1..=500);
    let list = f.list(&p, &[]).unwrap();
    assert!(!list.complete);
    assert_eq!(list.issues.len(), 500);
    assert_eq!(
        f.lists_read(0),
        [
            open_url(1),
            open_url(2),
            list_url(2, &format!("&createdFrom={}", at(0))),
            open_url(3),
            done_url(WEEK_AGO),
        ]
    );
    assert!(f.host.log().contains(&format!(
        "itsaplan.issues.stuck host=plan.example.com project=acme.MKT column=2 created_from={}",
        at(0)
    )));
}

#[test]
fn filters_the_list_route_takes_are_sent_to_it() {
    let f = Fixture::new();
    let p = f.board();
    let filters = [
        clause("label", "Bug"),
        clause("assignee", "@Ada"),
        clause("delegate", "triage"),
        clause("type", "bug"),
        clause("priority", "High"),
        clause("created", ">=2026-11-01"),
        clause("updated", ">2026-11-15"),
    ];
    let sent = "&labelIds=10&assigneeUserId=u-1&delegateUserId=a-1&typeId=20&priority=high&createdFrom=2026-11-01";
    let matching = with(
        listed(1, 2, "2026-11-20T10:00:00Z"),
        json!({
            "labelIds": [10],
            "assigneeUserId": "u-1",
            "delegateUserId": "a-1",
            "priority": "high",
            "updatedAt": "2026-11-21T10:00:00Z",
        }),
    );
    for column in [1, 3] {
        f.serve(
            &list_url(column, &format!("{sent}&updatedFrom=2026-11-15")),
            vec![],
        );
    }
    f.serve(
        &list_url(2, &format!("{sent}&updatedFrom=2026-11-15")),
        vec![matching],
    );
    // The window starts after the filter's day, so completed issues are read from the window.
    f.serve(
        &list_url(4, &format!("{sent}&updatedFrom={WEEK_AGO}")),
        vec![],
    );
    f.serve_details([1]);
    assert_eq!(numbers(&f.list(&p, &filters).unwrap()), [1]);

    // The filter's day starts after the window, so it's the one sent.
    let f = Fixture::new();
    let p = f.board();
    for column in 1..=4 {
        f.serve(&list_url(column, "&updatedFrom=2026-12-01"), vec![]);
    }
    f.list(&p, &[clause("updated", ">=2026-12-01")]).unwrap();
    assert_eq!(
        f.lists_read(0),
        (1..=4)
            .map(|column| list_url(column, "&updatedFrom=2026-12-01"))
            .collect::<Vec<_>>()
    );

    // State and column clauses choose the open columns read; completed issues are read anyway.
    for (filters, columns) in [
        (vec![clause("state", "unstarted")], vec![2]),
        (vec![clause("column", "in progress")], vec![3]),
        (vec![not("state", "backlog")], vec![2, 3]),
        (
            vec![not("column", "todo"), not("column", "Backlog")],
            vec![3],
        ),
        (
            vec![clause("state", "backlog"), clause("state", "started")],
            vec![],
        ),
        (vec![clause("state", "completed")], vec![]),
    ] {
        let f = Fixture::new();
        let p = f.board();
        f.list(&p, &filters).unwrap();
        let mut expected: Vec<String> = columns.into_iter().map(open_url).collect();
        expected.push(done_url(WEEK_AGO));
        assert_eq!(f.lists_read(0), expected, "{filters:?}");
    }

    // What nothing in the project can pass reads nothing: a label, type, priority or person it
    // hasn't got, a member as the agent, or two values of what an issue has one of.
    for filters in [
        vec![clause("label", "wontfix")],
        vec![clause("type", "Chore")],
        vec![clause("priority", "someday")],
        vec![clause("assignee", "nobody")],
        vec![clause("delegate", "ada")],
        vec![clause("type", "Bug"), clause("type", "Feature")],
        vec![clause("assignee", "ada"), clause("assignee", "triage")],
        vec![clause("priority", "high"), clause("priority", "none")],
    ] {
        let f = Fixture::new();
        let p = f.board();
        let list = f.list(&p, &filters).unwrap();
        assert!(list.issues.is_empty() && list.complete, "{filters:?}");
        assert_eq!(f.urls(), [PROJECT], "{filters:?}");
    }
}

#[test]
fn what_the_list_route_cant_filter_is_checked_on_what_it_lists() {
    let f = Fixture::new();
    let p = f.board();
    f.serve(
        &open_url(2),
        vec![
            with(listed(1, 2, &at(1)), json!({ "priority": "high" })),
            listed(2, 2, &at(2)),
            with(
                listed(3, 2, &at(3)),
                json!({ "labelIds": [10], "typeId": 21 }),
            ),
            with(
                listed(4, 2, &at(4)),
                json!({ "title": "Login times out", "assigneeUserId": "u-1" }),
            ),
        ],
    );
    f.serve_details([1, 2, 4]);
    f.respond(
        &details_url(3),
        details_answer(3, "Stack trace attached.", json!("u-2")),
    );

    // `priority=none` would ask for a priority named "none", so it's checked here.
    assert_eq!(
        numbers(&f.list(&p, &[clause("priority", "none")]).unwrap()),
        [2, 3, 4]
    );
    assert!(f.urls().iter().all(|url| !url.contains("priority=")));
    for (filters, expected) in [
        (vec![not("label", "bug")], vec![1, 2, 4]),
        (vec![not("priority", "high")], vec![2, 3, 4]),
        (vec![not("assignee", "ada")], vec![1, 2, 3]),
        (vec![not("type", "feature")], vec![1, 2, 4]),
        (vec![clause("no", "assignee")], vec![1, 2, 3]),
        (vec![clause("no", "label")], vec![1, 2, 4]),
        (vec![clause("in_title", "login")], vec![4]),
        (vec![clause("in_body", "stack trace")], vec![3]),
        (vec![clause("text", "STACK")], vec![3]),
        (vec![clause("author", "ada")], vec![1, 2, 4]),
        (vec![not("author", "@ada")], vec![3]),
        (
            vec![not("in_title", "login"), clause("in_title", "issue")],
            vec![1, 2, 3],
        ),
    ] {
        assert_eq!(
            numbers(&f.list(&p, &filters).unwrap()),
            expected,
            "{filters:?}"
        );
    }

    // `@me` is the key's own user, by id, so one without a username works.
    f.respond(
        ME,
        HttpFixture::json(&json!({
            "authenticated": true,
            "user": { "id": "u-2", "name": "Grace Hopper", "username": null },
        })),
    );
    for column in 1..=3 {
        f.serve(&list_url(column, "&assigneeUserId=u-2"), vec![]);
    }
    f.serve(
        &list_url(2, "&assigneeUserId=u-2"),
        vec![with(
            listed(5, 2, &at(5)),
            json!({ "assigneeUserId": "u-2" }),
        )],
    );
    f.serve(
        &list_url(4, &format!("&assigneeUserId=u-2&updatedFrom={WEEK_AGO}")),
        vec![],
    );
    f.serve_details([5]);
    let before = f.urls().len();
    let list = f.list(&p, &[clause("assignee", "@me")]).unwrap();
    assert_eq!(numbers(&list), [5]);
    assert_eq!(list.issues[0].assignees, ["u-2"], "no username, so the id");
    assert_eq!(f.urls()[before + 1], ME);
    assert_eq!(
        numbers(&f.list(&p, &[clause("author", "@me")]).unwrap()),
        [3]
    );
    assert_eq!(
        numbers(&f.list(&p, &[not("assignee", "@me")]).unwrap()),
        [1, 2, 3, 4]
    );
}

#[test]
fn a_sync_reads_details_only_of_issues_new_or_changed_since_the_last() {
    let f = Fixture::new();
    let p = f.board();
    f.serve(
        &open_url(2),
        vec![listed(1, 2, &at(1)), listed(2, 2, &at(2))],
    );
    f.serve(
        &done_url(WEEK_AGO),
        vec![with(
            listed(3, 4, &at(3)),
            json!({ "updatedAt": "2026-12-05T14:49:59Z", "completedAt": "2026-12-05T14:49:59Z" }),
        )],
    );
    f.serve_details(1..=3);
    let first = f.list(&p, &[]).unwrap();
    assert_eq!(
        f.details_read(0),
        [details_url(1), details_url(2), details_url(3)]
    );

    let before = f.urls().len();
    assert_eq!(f.list(&p, &[]).unwrap(), first);
    assert!(f.details_read(before).is_empty());

    // Only the changed issue's details are read again. The completed one keeps when it was
    // completed, which its details don't say.
    f.serve(
        &open_url(2),
        vec![
            listed(1, 2, &at(1)),
            with(
                listed(2, 2, &at(2)),
                json!({ "updatedAt": "2026-12-06T10:00:00Z" }),
            ),
        ],
    );
    f.respond(
        &details_url(2),
        details_answer(2, "Now with steps to reproduce.", json!("u-1")),
    );
    let before = f.urls().len();
    let third = f.list(&p, &[]).unwrap();
    assert_eq!(f.details_read(before), [details_url(2)]);
    assert_eq!(third.issues[1].body, "Now with steps to reproduce.");
    assert_eq!(
        third.issues[2].completed_at.as_deref(),
        Some("2026-12-05T14:49:59Z")
    );
}

#[test]
fn a_long_rate_limit_part_way_through_lists_what_was_read_and_the_next_sync_goes_on() {
    let limited = || HttpFixture::status(429).with_header("Retry-After", "600");
    let f = Fixture::new();
    let p = f.board();
    f.serve(
        &open_url(2),
        vec![
            listed(1, 2, &at(1)),
            listed(2, 2, &at(2)),
            listed(3, 2, &at(3)),
        ],
    );
    f.serve_details(1..=3);
    f.host
        .http()
        .respond_once(HttpMethod::Get, details_url(3), limited());
    let list = f.list(&p, &[]).unwrap();
    assert!(!list.complete);
    assert_eq!(numbers(&list), [1, 2]);
    assert!(f.pauses().is_empty(), "too long to wait out");
    assert!(f.host.log().contains(
        "itsaplan.issues.partial host=plan.example.com project=acme.MKT reason=rate_limited issues=2 details_read=2"
    ));

    let before = f.urls().len();
    let list = f.list(&p, &[]).unwrap();
    assert!(list.complete);
    assert_eq!(numbers(&list), [1, 2, 3]);
    assert_eq!(f.details_read(before), [details_url(3)]);

    // Limited before anything was read: the limit is the error.
    let f = Fixture::new();
    let p = f.board();
    f.host
        .http()
        .respond_once(HttpMethod::Get, open_url(1), limited());
    let err = f.list(&p, &[]).unwrap_err();
    assert_eq!(
        message(&err),
        "It's a Plan is limiting this API key's requests: try again in 10 minutes. Bruk used the server from Settings › Modules (https://plan.example.com) and the key from Settings › Modules."
    );
    assert_eq!(f.urls(), [PROJECT.to_owned(), open_url(1)]);
}

#[test]
fn a_key_that_cant_read_or_change_work_items_lists_nothing() {
    for (permissions, expected) in [
        (
            json!({ "work_items": { "read": false, "edit": false } }),
            "This API key can't read work items in acme.MKT.",
        ),
        (
            json!({ "work_items": { "read": true, "edit": false } }),
            "This API key can read issues in acme.MKT but can't change them. Bruk works only on issues it can comment on, label and move, so use a key whose owner can edit the project's work items.",
        ),
    ] {
        let f = Fixture::new();
        let p = f.board();
        f.respond(PROJECT, board_answer(permissions));
        let err = f.list(&p, &[]).unwrap_err();
        assert!(matches!(err, ModuleError::InvalidInput { .. }));
        assert_eq!(
            message(&err),
            format!(
                "{expected} Bruk used the server from Settings › Modules (https://plan.example.com) and the key from Settings › Modules."
            )
        );
        assert_eq!(f.urls(), [PROJECT]);
    }
}

#[test]
fn the_completed_window_comes_from_the_project_or_the_module_and_0_shows_none() {
    let completed = |number: u64, days: i64| {
        with(
            listed(number, 4, &at(number as i64)),
            json!({ "updatedAt": days_ago(days), "completedAt": days_ago(days) }),
        )
    };
    let f = Fixture::new();
    let from_pane = f.board();
    f.save_pane(json!({ "server": SERVER, "api_key": "pane-key", "completed_days": 14 }));
    f.serve(
        &done_url("2026-11-22T12:00:00Z"),
        vec![completed(1, 2), completed(2, 10), completed(3, 15)],
    );
    f.serve_details(1..=3);
    assert_eq!(numbers(&f.list(&from_pane, &[]).unwrap()), [1, 2]);

    let own = project(json!({ "project": "acme.MKT", "completed_days": 3 }));
    f.serve(
        &done_url("2026-12-03T12:00:00Z"),
        vec![completed(1, 2), completed(2, 10)],
    );
    assert_eq!(numbers(&f.list(&own, &[]).unwrap()), [1]);

    let none = project(json!({ "project": "acme.MKT", "completed_days": 0 }));
    let before = f.urls().len();
    assert!(f.list(&none, &[]).unwrap().issues.is_empty());
    assert_eq!(
        f.lists_read(before),
        [open_url(1), open_url(2), open_url(3)]
    );
}

#[test]
fn tracker_states_distinguish_custom_columns_and_include_every_final_column() {
    let f = Fixture::new();
    let p = changing(&f);
    f.respond(PROJECT, status_board());
    let cancel = CancelToken::new();
    let states = f
        .source()
        .tracker_states(&f.ctx(), &p, WorkKind::Issue, &cancel)
        .unwrap();
    assert_eq!(
        states,
        [
            TrackerState::new("1", "Backlog", false),
            TrackerState::new("2", "Todo", false),
            TrackerState::new("3", "In Progress", false),
            TrackerState::new("6", "In Review", false),
            TrackerState::new("4", "Done", true),
            TrackerState::new("7", "Released", true),
            TrackerState::new("5", "Canceled", true),
        ]
    );
    for (column, index) in [(6, 3), (7, 5), (5, 6)] {
        f.respond(&details_url(12), found(12, column, json!([])));
        let issue = f
            .source()
            .lookup_work(&f.ctx(), &p, WorkTarget::issue(12), &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(issue.tracker_state.as_ref(), Some(&states[index]));
    }
    assert!(f.lists_read(0).is_empty());
}

#[test]
fn lookup_reads_full_issue_outside_the_completion_window() {
    let f = Fixture::new();
    let p = changing(&f);
    let item = with(
        listed(12, 4, &at(1)),
        json!({
            "description": "Shipped", "createdByUserId": "u-1",
            "completedAt": at(2), "labelIds": [10], "assigneeUserId": "u-1"
        }),
    );
    f.respond(&details_url(12), HttpFixture::json(&json!({"issue": item})));
    let issue = f
        .source()
        .lookup_work(&f.ctx(), &p, WorkTarget::issue(12), &CancelToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(issue.body, "Shipped");
    assert_eq!(issue.completed_at, Some(at(2)));
    assert_eq!(issue.state, "completed");
    assert_eq!(issue.labels, ["bug"]);
    assert_eq!(issue.assignees, ["ada"]);
    assert!(issue.author_trusted);
    assert_eq!(f.urls(), [PROJECT.to_owned(), details_url(12)]);
}

#[test]
fn lookup_errors_do_not_turn_uncertain_results_into_missing_issues() {
    let f = Fixture::new();
    let p = changing(&f);
    for response in [
        HttpFixture::status(403),
        HttpFixture::status(404),
        HttpFixture::status(500),
        found(13, 1, json!([])),
        found(12, 99, json!([])),
        found_in(8, "OPS-12", 12, 1, json!([])),
    ] {
        f.respond(&details_url(12), response);
        assert!(
            f.source()
                .lookup_work(&f.ctx(), &p, WorkTarget::issue(12), &CancelToken::new())
                .is_err()
        );
    }
}

#[test]
fn issues_read_as_bruk_shows_them() {
    let f = Fixture::new();
    let p = f.board();
    f.serve(
        &open_url(2),
        vec![
            with(
                listed(7, 2, "2026-10-30T14:49:59.123Z"),
                json!({
                    "title": "Fix the login timeout",
                    "labelIds": [10, 11, 99],
                    "assigneeUserId": "u-1",
                    "updatedAt": "2026-12-01T08:00:00.000Z",
                }),
            ),
            with(listed(8, 2, &at(8)), json!({ "assigneeUserId": "u-2" })),
            with(
                listed(9, 2, &at(9)),
                json!({
                    "assigneeUserId": "u-9",
                    "assignee": { "userId": "u-9", "name": "Former", "username": "former" },
                }),
            ),
            with(listed(10, 2, &at(10)), json!({ "archived": true })),
        ],
    );
    f.respond(
        &details_url(7),
        details_answer(7, "Steps: sign in, wait.", json!("u-1")),
    );
    f.respond(&details_url(8), details_answer(8, "", Value::Null));
    f.respond(&details_url(9), details_answer(9, "", json!("u-9")));
    let list = f.list(&p, &[]).unwrap();
    assert_eq!(numbers(&list), [7, 8, 9], "archived issues aren't work");
    assert_eq!(
        list.issues[0],
        Issue::new(
            7,
            "Fix the login timeout",
            "https://plan.example.com/acme/issue/MKT-7"
        )
        .with_key("MKT-7")
        .with_body("Steps: sign in, wait.")
        .with_state("unstarted")
        .with_tracker_state(TrackerState::new("2", "Todo", false))
        .with_labels(["bug".to_owned(), "agent-ready".to_owned()])
        .with_assignee("ada")
        .with_author("ada")
        .with_created_at("2026-10-30T14:49:59.123Z")
        .with_updated_at("2026-12-01T08:00:00.000Z")
        .with_author_trusted(true)
    );
    assert_eq!(list.issues[0].comments_count, 0);
    // Ada is a member of the project, so trusted; nobody, or someone no longer among the
    // project's people, isn't.
    assert!(list.issues[0].author_trusted);
    assert!(!list.issues[1].author_trusted);
    assert!(!list.issues[2].author_trusted);
    // Nobody recorded as creating it, and an assignee without a username: their id, never their
    // email.
    assert_eq!(list.issues[1].author, None);
    assert_eq!(list.issues[1].assignees, ["u-2"]);
    // Someone no longer among the project's people: the username the issue gives, else the id.
    assert_eq!(list.issues[2].assignees, ["former"]);
    assert_eq!(list.issues[2].author.as_deref(), Some("u-9"));
    assert!(!format!("{list:?}").contains("@example.com"));
}

#[test]
fn a_sync_lists_the_oldest_1000_open_issues_and_every_completed_one() {
    let f = Fixture::new();
    let p = f.board();
    // 1001 open issues in two columns, created in turn.
    let backlog: Vec<Value> = (0..501)
        .map(|i| listed(2 * i + 1, 1, &at(2 * i as i64 + 1)))
        .collect();
    let todo: Vec<Value> = (0..500)
        .map(|i| listed(2 * i + 2, 2, &at(2 * i as i64 + 2)))
        .collect();
    f.serve(&open_url(1), backlog[..500].to_vec());
    f.serve(
        &list_url(1, &format!("&createdFrom={}", at(999))),
        backlog[499..].to_vec(),
    );
    f.serve(&open_url(2), todo.clone());
    f.serve(
        &list_url(2, &format!("&createdFrom={}", at(1000))),
        todo[499..].to_vec(),
    );
    f.serve(
        &done_url(WEEK_AGO),
        vec![with(
            listed(1002, 4, &at(1002)),
            json!({ "updatedAt": days_ago(1), "completedAt": days_ago(1) }),
        )],
    );
    f.serve_details(1..=1002);
    let list = f.list(&p, &[]).unwrap();
    assert!(!list.complete);
    let mut expected: Vec<u32> = (1..=1000).collect();
    expected.push(1002);
    assert_eq!(numbers(&list), expected);
    assert!(
        !f.urls().contains(&details_url(1001)),
        "nothing is read of the issue left out"
    );
}

#[test]
fn an_issue_numbered_past_what_bruk_can_name_is_left_out_with_a_warning() {
    let f = Fixture::new();
    let p = f.board();
    f.serve(
        &open_url(2),
        vec![
            listed(1, 2, &at(1)),
            listed(2_147_483_647, 2, &at(2)),
            listed(2_147_483_648, 2, &at(3)),
        ],
    );
    f.serve_details([1, 2_147_483_647]);
    let list = f.list(&p, &[]).unwrap();
    assert!(list.complete);
    assert_eq!(numbers(&list), [1, 2_147_483_647]);
    assert!(f.host.log().contains(
        "itsaplan.issue.skipped host=plan.example.com project=acme.MKT number=2147483648 reason=number_too_large"
    ));
}

#[test]
fn test_and_sync_lists_from_the_project_and_account_its_checks_read() {
    let f = Fixture::new();
    let p = f.board();
    for column in 1..=3 {
        f.serve(&list_url(column, "&assigneeUserId=u-1"), vec![]);
    }
    f.serve(
        &list_url(4, &format!("&assigneeUserId=u-1&updatedFrom={WEEK_AGO}")),
        vec![],
    );
    f.serve(
        &list_url(2, "&assigneeUserId=u-1"),
        vec![with(
            listed(1, 2, &at(1)),
            json!({ "assigneeUserId": "u-1" }),
        )],
    );
    f.serve_details([1]);
    let list = f
        .source()
        .test_and_sync(
            &f.ctx(),
            &p,
            &[clause("assignee", "@me")],
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(numbers(&list), [1]);
    assert_eq!(list.issues[0].assignees, ["ada"]);
    let urls = f.urls();
    assert_eq!(urls.iter().filter(|url| *url == ME).count(), 1);
    assert_eq!(urls.iter().filter(|url| *url == PROJECT).count(), 1);
}

#[test]
fn the_source_offers_its_own_qualifiers_beside_the_standard_ones_it_can_check() {
    let f = Fixture::new();
    let qualifiers = f
        .source()
        .filter_qualifiers(factory_module_api::issues::WorkKind::Issue);
    let ids: Vec<&str> = qualifiers.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "label", "assignee", "author", "no", "in_title", "in_body", "text", "created",
            "updated", "state", "column", "type", "priority", "delegate",
        ]
    );
    let q = |id: &str| qualifiers.iter().find(|q| q.id == id).unwrap();
    assert_eq!(q("label").label, "Has label");
    assert_eq!(q("author").label, "Created by");
    assert_eq!(q("state").label, "In state");
    assert_eq!(q("column").label, "In column");
    assert_eq!(q("type").label, "Issue type");
    assert_eq!(q("delegate").label, "Delegated to");
    assert!(q("delegate").names_person());
    assert!(!q("no").negatable());
    for id in ["state", "column", "type", "priority", "delegate"] {
        assert!(q(id).summary.is_some(), "{id}");
        assert!(q(id).negated_summary.is_some(), "{id}");
    }
    assert_eq!(
        clause("state", "started").summary(Some(q("state"))),
        "in state started"
    );
    assert_eq!(
        not("delegate", "@triage").summary(Some(q("delegate"))),
        "not delegated to @triage"
    );
}

#[test]
fn timestamps_are_read_in_utc_whatever_zone_they_are_written_in() {
    assert_eq!(time::parse("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        time::parse("2026-12-05"),
        time::parse("2026-12-05T00:00:00Z")
    );
    assert_eq!(
        time::parse("2026-12-05T09:49:59.123-05:00"),
        time::parse("2026-12-05T14:49:59Z")
    );
    assert_eq!(
        time::parse("2026-12-05T16:49:59+0200"),
        time::parse("2026-12-05T14:49:59Z")
    );
    for bad in [
        "",
        "yesterday",
        "2026-13-01",
        "2026-12-05T25:00:00Z",
        "2026-12-05T10:00:00 UTC",
    ] {
        assert_eq!(time::parse(bad), None, "{bad}");
    }
    assert_eq!(time::format(0), "1970-01-01T00:00:00Z");
    for text in [
        "2024-02-29T23:59:59Z",
        "2026-12-06T12:00:00Z",
        "2000-03-01T00:00:00Z",
    ] {
        assert_eq!(time::format(time::parse(text).unwrap()), text);
    }
}

// ---- Trusted authors (BRUK-198) ----------------------------------------------------------------

/// The members route's URL for page `page`, as many to a page as it gives.
fn members_url(page: u32) -> String {
    format!("{PROJECT}/members?kind=human&page={page}&pageSize=100")
}

/// A page of the members route: `members` of `total`.
fn members_page(members: Vec<Value>, page: u32, total: usize) -> HttpFixture {
    HttpFixture::json(&json!({
        "items": members,
        "total": total,
        "page": page,
        "pageSize": 100,
        "ownerCount": 1,
    }))
}

/// A person as the members route gives them, with a system `role` and, for a custom role, its
/// name.
fn member(user_id: &str, role: &str, role_name: Option<&str>) -> Value {
    json!({
        "userId": user_id,
        "name": user_id,
        "email": format!("{user_id}@example.com"),
        "username": null,
        "role": role,
        "roleId": role_name.map(|_| 5),
        "roleName": role_name,
        "isAgent": false,
        "source": "invite",
    })
}

/// Ada, the project's owner, and Grace, a member whose custom role is Developer.
fn ada_and_grace() -> Vec<Value> {
    vec![
        member("u-1", "owner", None),
        member("u-2", "member", Some("Developer")),
    ]
}

/// The numbers of the issues in `list` whose authors are trusted.
fn trusted(list: &IssueList) -> Vec<u32> {
    list.issues
        .iter()
        .filter(|issue| issue.author_trusted)
        .map(|issue| issue.number)
        .collect()
}

/// The board, with `permissions`, holding an issue for each kind of author: #1 by Ada (u-1) and
/// #2 by Grace (u-2), members; #3 by Triage (a-1), an AI agent; #4 synced from GitHub, which
/// nobody in It's a Plan created; #5 by someone who isn't among the project's people; and #6,
/// which It's a Plan says nobody created.
fn authors_board(f: &Fixture, permissions: Value) {
    f.board();
    f.respond(PROJECT, board_answer(permissions));
    f.serve(
        &open_url(2),
        (1..=6)
            .map(|number| listed(number, 2, &at(number as i64)))
            .collect(),
    );
    for (number, created_by) in [
        (1, json!("u-1")),
        (2, json!("u-2")),
        (3, json!("a-1")),
        (5, json!("u-9")),
        (6, Value::Null),
    ] {
        f.respond(&details_url(number), details_answer(number, "", created_by));
    }
    f.respond(
        &details_url(4),
        HttpFixture::json(&json!({
            "id": 9004,
            "sequenceNumber": 4,
            "identifier": "MKT-4",
            "title": "Issue 4",
            "description": "Opened on GitHub.",
            "createdByUserId": null,
            "source": { "provider": "github", "url": "https://github.com/acme/web/issues/42" },
            "repositoryIssue": {
                "provider": "github",
                "repository": "acme/web",
                "number": 42,
                "url": "https://github.com/acme/web/issues/42",
            },
        })),
    );
}

fn members_permission() -> Value {
    json!({
        "work_items": { "read": true, "edit": true },
        "labels": { "create": true },
        "members_manage": { "read": true },
    })
}

/// The members route's requests, from the `since`th on.
fn members_read(f: &Fixture, since: usize) -> Vec<String> {
    f.urls()[since..]
        .iter()
        .filter(|url| url.starts_with(&format!("{PROJECT}/members")))
        .cloned()
        .collect()
}

#[test]
fn the_project_page_chooses_whose_issues_are_trusted_under_trusted_authors() {
    let f = Fixture::new();
    let page = f.project_schema();
    let section = page
        .sections
        .iter()
        .find(|section| section.id == "trusted_authors")
        .expect("a Trusted authors section");
    assert_eq!(section.title, "Trusted authors");
    let ids: Vec<&str> = section.items.iter().map(SettingsItem::id).collect();
    assert_eq!(
        ids,
        [
            settings::TRUST_MEMBERS,
            settings::TRUST_ROLES,
            settings::TRUST_AGENTS,
            settings::TRUST_SYNCED
        ]
    );
    let label = |id| field(&page, id).label.clone();
    assert_eq!(label(settings::TRUST_MEMBERS), "Project members");
    assert_eq!(label(settings::TRUST_ROLES), "Only these roles");
    assert_eq!(label(settings::TRUST_AGENTS), "AI agents");
    assert_eq!(
        label(settings::TRUST_SYNCED),
        "Issues synced from a repository"
    );
    for id in [
        settings::TRUST_MEMBERS,
        settings::TRUST_AGENTS,
        settings::TRUST_SYNCED,
    ] {
        assert_eq!(field(&page, id).kind, FieldKind::Bool, "{id}");
    }
    assert_eq!(
        field(&page, settings::TRUST_ROLES).kind,
        FieldKind::StringList
    );
    assert!(
        field(&page, settings::TRUST_ROLES)
            .description
            .as_deref()
            .unwrap()
            .contains("members_manage.read"),
        "says what reading roles takes"
    );

    // Roles only limit members, so they show only while members are trusted.
    let roles = section
        .items
        .iter()
        .find(|item| item.id() == settings::TRUST_ROLES)
        .unwrap();
    let shown = |values: Value| SettingsSchema::is_visible(roles, &page.resolve(&map(values)));
    assert!(shown(json!({})));
    assert!(!shown(json!({ "trust_members": false })));

    // Nothing the source checks about them before saving.
    let problems = f
        .source()
        .validate_settings(
            &f.ctx(),
            &project(json!({
                "project": "acme.MKT",
                "trust_members": false,
                "trust_roles": ["owner", "Developer"],
                "trust_agents": true,
                "trust_synced": true,
            })),
        )
        .unwrap();
    assert_eq!(problems, []);
}

#[test]
fn each_trusted_authors_choice_trusts_the_issues_it_covers_and_the_defaults_only_members() {
    let f = Fixture::new();
    authors_board(&f, members_permission());
    f.respond(&members_url(1), members_page(ada_and_grace(), 1, 2));
    let trusted_with = |values: Value| {
        let mut settings = json!({ "project": "acme.MKT" });
        for (key, value) in values.as_object().unwrap() {
            settings[key] = value.clone();
        }
        let list = f.list(&project(settings), &[]).unwrap();
        assert_eq!(numbers(&list), [1, 2, 3, 4, 5, 6], "every issue is listed");
        trusted(&list)
    };

    // The defaults, set or not: the project's members, and nobody else.
    assert_eq!(trusted_with(json!({})), [1, 2]);
    assert_eq!(
        trusted_with(json!({
            "trust_members": true, "trust_roles": [], "trust_agents": false, "trust_synced": false,
        })),
        [1, 2]
    );
    // Each choice alone.
    assert_eq!(
        trusted_with(json!({ "trust_members": false, "trust_agents": true })),
        [3]
    );
    assert_eq!(
        trusted_with(json!({ "trust_members": false, "trust_synced": true })),
        [4]
    );
    // Roles limit the members, by system role or a custom role's name, ignoring case.
    assert_eq!(trusted_with(json!({ "trust_roles": ["owner"] })), [1]);
    assert_eq!(trusted_with(json!({ "trust_roles": [" developer "] })), [2]);
    assert_eq!(
        trusted_with(json!({ "trust_roles": ["Admin"] })),
        Vec::<u32>::new()
    );
    // Any choice that's on covers an issue.
    assert_eq!(
        trusted_with(
            json!({ "trust_roles": ["OWNER"], "trust_agents": true, "trust_synced": true })
        ),
        [1, 3, 4]
    );
    // Someone who isn't among the project's people, or nobody, is covered by none.
    assert_eq!(
        trusted_with(json!({ "trust_agents": true, "trust_synced": true })),
        [1, 2, 3, 4]
    );
    assert_eq!(
        trusted_with(json!({ "trust_members": false })),
        Vec::<u32>::new()
    );
}

#[test]
fn members_are_read_only_while_roles_limit_them_and_across_every_page() {
    let f = Fixture::new();
    authors_board(&f, members_permission());
    let list = |values: Value| f.list(&project(values), &[]).unwrap();

    // No roles, or roles while members aren't trusted: the route isn't asked.
    let since = f.urls().len();
    assert_eq!(trusted(&list(json!({ "project": "acme.MKT" }))), [1, 2]);
    assert_eq!(
        trusted(&list(json!({
            "project": "acme.MKT", "trust_members": false, "trust_roles": ["owner"],
            "trust_agents": true,
        }))),
        [3]
    );
    assert_eq!(members_read(&f, since), Vec::<String>::new());

    // 130 people: the first page holds 100 others, the second Grace, a Developer, among 30.
    let others = |from: usize, count: usize| -> Vec<Value> {
        (from..from + count)
            .map(|n| member(&format!("u-{n}"), "member", None))
            .collect()
    };
    f.respond(&members_url(1), members_page(others(100, 100), 1, 130));
    let mut second = others(200, 28);
    second.extend(ada_and_grace());
    f.respond(&members_url(2), members_page(second, 2, 130));
    let since = f.urls().len();
    assert_eq!(
        trusted(&list(
            json!({ "project": "acme.MKT", "trust_roles": ["Developer"] })
        )),
        [2]
    );
    assert_eq!(members_read(&f, since), [members_url(1), members_url(2)]);
    assert!(f.host.log().contains(
        "itsaplan.members.read host=plan.example.com project=acme.MKT pages=2 members=130 with_roles=1"
    ));
}

#[test]
fn a_key_that_cant_read_the_members_fails_clearly_while_roles_limit_trust() {
    let pane_sources = "Bruk used the server from Settings › Modules (https://plan.example.com) and the key from Settings › Modules.";
    let forbidden = format!(
        "This API key can't read the members of acme.MKT, which Bruk needs to filter trusted authors by role. Use a key whose owner has members_manage.read there, or clear Only these roles under Trusted authors. {pane_sources}"
    );
    let by_role = project(json!({ "project": "acme.MKT", "trust_roles": ["owner"] }));

    // A sync the members route refuses fails, rather than trusting everyone or no one.
    let f = Fixture::new();
    authors_board(&f, members_permission());
    f.respond(&members_url(1), error(403, json!({ "error": "Forbidden" })));
    let since = f.urls().len();
    let err = f.list(&by_role, &[]).unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    assert_eq!(message(&err), forbidden);
    assert_eq!(f.lists_read(since), Vec::<String>::new(), "nothing listed");

    // Test & Sync says so from the project's permissions, before asking for anything more.
    let f = Fixture::new();
    authors_board(&f, all_permissions());
    let since = f.urls().len();
    let err = f.test_and_sync(&by_role).unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    assert_eq!(message(&err), forbidden);
    assert_eq!(members_read(&f, since), Vec::<String>::new());
    assert_eq!(f.lists_read(since), Vec::<String>::new());
    assert!(f.host.log().contains("itsaplan.check.failed"));

    // Without roles the permission doesn't matter.
    let list = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap();
    assert_eq!(trusted(&list), [1, 2]);

    // With it, Test & Sync reads the roles and lists.
    let f = Fixture::new();
    authors_board(&f, members_permission());
    f.respond(&members_url(1), members_page(ada_and_grace(), 1, 2));
    let list = f.test_and_sync(&by_role).unwrap();
    assert_eq!(trusted(&list), [1]);
    assert!(f.host.log().contains("trust=members,roles=1"));
}

// --- The Project pop-up -------------------------------------------------------------------

/// A project as `GET /projects?permissions=true` lists it, with what the key may do in it.
fn listed_project(
    id: u64,
    team_id: u64,
    team: &str,
    key: &str,
    name: &str,
    permissions: Value,
) -> Value {
    json!({
        "id": id,
        "teamId": team_id,
        "teamName": team,
        "teamRef": team,
        "key": key,
        "ref": format!("{team}.{key}"),
        "name": name,
        "archivedAt": null,
        "role": "member",
        "via": "member",
        "permissions": permissions,
    })
}

/// The projects Ada is a member of: Marketing and Design, whose work items the key can read and
/// edit, Ops, whose work items it can only read, an archived one, and Legacy, whose permissions
/// are left out.
fn projects_answer() -> HttpFixture {
    let mut archived = listed_project(5, 12, "acme", "OLD", "Old site", all_permissions());
    archived["archivedAt"] = json!("2026-10-01T09:00:00Z");
    let mut legacy = listed_project(8, 12, "acme", "LEG", "Legacy", Value::Null);
    legacy.as_object_mut().unwrap().remove("permissions");
    HttpFixture::json(&json!([
        listed_project(3, 12, "acme", "MKT", "Marketing", all_permissions()),
        listed_project(
            4,
            12,
            "acme",
            "OPS",
            "Ops",
            json!({ "work_items": { "read": true, "edit": false } }),
        ),
        archived,
        listed_project(6, 31, "beta", "DSN", "Design", all_permissions()),
        legacy,
    ]))
}

/// The Project pop-up's choices.
fn project_options(page: &SettingsSchema) -> Vec<SelectChoice> {
    match &field(page, settings::PROJECT).kind {
        FieldKind::Choice { options, .. } => options.clone(),
        other => panic!("Project isn't a pop-up: {other:?}"),
    }
}

/// The value and label of each of the Project pop-up's choices.
fn project_choices(page: &SettingsSchema) -> Vec<(String, String)> {
    project_options(page)
        .into_iter()
        .map(|choice| (choice.value, choice.label))
        .collect()
}

fn choices(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

fn project_description(page: &SettingsSchema) -> String {
    field(page, settings::PROJECT)
        .description
        .clone()
        .unwrap_or_default()
}

/// The tone, title and body of the notice under the Project pop-up, when there's one.
fn project_notice(page: &SettingsSchema) -> Option<(NoticeTone, String, String)> {
    page.items().find_map(|item| match item {
        SettingsItem::Notice(notice) if notice.id == "project_list" => {
            Some((notice.tone, notice.title.clone(), notice.body.clone()))
        }
        _ => None,
    })
}

const PROJECT_HELP: &str = "The It's a Plan project whose issues become work, from those the API key can read and edit work items in.";

#[test]
fn the_project_is_picked_from_the_projects_the_key_can_read_and_edit_work_items_in() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(PROJECTS, projects_answer());

    // One request lists them, by name and ref: not Ops, whose work items the key can only read,
    // nor the archived project, nor Legacy, whose permissions don't say the key can, as Test &
    // Sync reads them.
    let page = f.page(json!({}));
    assert_eq!(
        project_choices(&page),
        choices(&[
            ("beta.DSN", "Design \u{b7} beta.DSN"),
            ("acme.MKT", "Marketing \u{b7} acme.MKT"),
        ])
    );
    assert_eq!(project_description(&page), PROJECT_HELP);
    assert_eq!(project_notice(&page), None);
    assert_eq!(
        f.projects_read(0),
        [(PROJECTS.to_owned(), PANE_KEY.to_owned())]
    );
    assert!(
        f.host
            .log()
            .contains("itsaplan.projects.listed host=plan.example.com server_from=module key_from=module writable=2"),
    );

    // Bruk checks what's picked against the page read offline, which offers the same and asks
    // It's a Plan nothing: a listed project's ref is saved, anything else isn't.
    let before = f.urls().len();
    let checked = f.project_schema();
    assert_eq!(project_choices(&checked), project_choices(&page));
    assert!(
        checked
            .check_values(&map(json!({ "project": "acme.MKT" })))
            .is_empty()
    );
    let problems = checked.check_values(&map(json!({ "project": "acme.OPS" })));
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].field, settings::PROJECT);
    assert_eq!(problems[0].message, "`acme.OPS` isn't one of the choices");
    assert_eq!(f.urls().len(), before);

    // An answer that isn't the array of projects isn't It's a Plan's.
    f.advance(30);
    f.respond(
        PROJECTS,
        HttpFixture::json(&json!({
            "projects": [listed_project(3, 12, "acme", "MKT", "Marketing", all_permissions())],
        })),
    );
    let page = f.page(json!({}));
    assert_eq!(project_choices(&page), []);
    assert!(
        project_notice(&page)
            .unwrap()
            .2
            .starts_with("plan.example.com doesn't answer like an It's a Plan server.")
    );
}

#[test]
fn the_projects_are_listed_with_the_server_and_key_the_project_uses() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(PROJECTS, projects_answer());

    // Blank, the project uses the pane's server and key.
    f.page(json!({}));
    assert_eq!(
        f.projects_read(0),
        [(PROJECTS.to_owned(), PANE_KEY.to_owned())]
    );

    // Its own key, on the pane's server.
    let before = f.urls().len();
    let page = f.page(json!({ "api_key": "project-key" }));
    assert_eq!(
        f.projects_read(before),
        [(PROJECTS.to_owned(), PROJECT_KEY.to_owned())]
    );
    assert_eq!(project_choices(&page).len(), 2);

    // Its own server, with the pane's key.
    let elsewhere = "https://plan.acme.dev/api/projects?permissions=true";
    f.respond(elsewhere, projects_answer());
    let before = f.urls().len();
    f.page(json!({ "server": "https://plan.acme.dev" }));
    let sent: Vec<(String, Option<String>)> = f.host.http().requests()[before..]
        .iter()
        .map(|request| {
            (
                request.url.clone(),
                request.headers.get("x-api-key").cloned(),
            )
        })
        .collect();
    assert_eq!(sent, [(elsewhere.to_owned(), Some(PANE_KEY.to_owned()))]);

    // With nothing on the pane, its own server and key alone.
    f.save_pane(json!({}));
    f.advance(30);
    let before = f.urls().len();
    let page = f.page(json!({ "server": SERVER, "api_key": "project-key" }));
    assert_eq!(
        f.projects_read(before),
        [(PROJECTS.to_owned(), PROJECT_KEY.to_owned())]
    );
    assert_eq!(project_choices(&page).len(), 2);
}

#[test]
fn the_projects_are_read_again_once_the_server_or_key_changes_or_they_age() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(PROJECTS, projects_answer());

    // Saving one change after another reads the page again each time, but asks once.
    f.page(json!({}));
    f.page(json!({ "completed_days": 3 }));
    f.page(json!({ "trust_agents": true }));
    assert_eq!(f.projects_read(0).len(), 1);

    // Another key reads them again, as does the same key replaced in Settings › Secrets.
    f.page(json!({ "api_key": "project-key" }));
    assert_eq!(f.projects_read(0).len(), 2);
    f.host
        .secrets()
        .insert_picked("pane-key", "iap-pane-replaced-000");
    f.page(json!({}));
    let read = f.projects_read(0);
    assert_eq!(read.len(), 3);
    assert_eq!(read[2].1, "iap-pane-replaced-000");

    // After 30 seconds, the page asks again.
    f.advance(29);
    f.page(json!({}));
    assert_eq!(f.projects_read(0).len(), 3);
    f.advance(1);
    f.page(json!({}));
    assert_eq!(f.projects_read(0).len(), 4);
}

#[test]
fn before_a_server_and_key_work_the_project_says_what_to_set_first() {
    let f = Fixture::new();
    let first = |what: &str| {
        format!(
            "{what} first, here or under {PANE}: the projects the key can read and edit work items in are listed here."
        )
    };

    let page = f.page(json!({}));
    assert_eq!(project_choices(&page), []);
    assert_eq!(
        project_description(&page),
        first("Set the server and pick an API key")
    );
    assert_eq!(project_notice(&page), None);
    assert_eq!(
        project_description(&f.page(json!({ "server": SERVER }))),
        first("Pick an API key")
    );
    assert_eq!(
        project_description(&f.page(json!({ "api_key": "project-key" }))),
        first("Set the server")
    );

    // What's set but can't be used says what's wrong, and where.
    let once_fixed =
        "The projects the key can read and edit work items in are listed here once that's fixed.";
    assert_eq!(
        project_description(
            &f.page(json!({ "server": "http://plan.example.com", "api_key": "project-key" }))
        ),
        format!(
            "The It's a Plan server set under {PROJECT_PAGE} has to be an https:// address (https://plan.example.com). {once_fixed}"
        )
    );
    assert_eq!(
        project_description(&f.page(json!({ "server": SERVER, "api_key": "gone-key" }))),
        format!(
            "The It's a Plan API key picked for this project is no longer in Settings › Secrets. Pick another under {PROJECT_PAGE}. {once_fixed}"
        )
    );
    assert!(f.urls().is_empty(), "requests were sent: {:?}", f.urls());
}

#[test]
fn a_failed_list_says_why_under_the_project() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    let sources = format!(
        "Bruk used the server from Settings › Modules ({SERVER}) and the key from Settings › Modules."
    );
    let says = |f: &Fixture, why: &str| {
        f.advance(30);
        let page = f.page(json!({}));
        assert_eq!(project_choices(&page), []);
        assert_eq!(project_description(&page), PROJECT_HELP);
        assert_eq!(
            project_notice(&page),
            Some((
                NoticeTone::Warning,
                "Bruk couldn't list the It's a Plan projects".to_owned(),
                format!("{why} {sources}")
            ))
        );
        page
    };

    f.respond(PROJECTS, error(401, json!({ "error": "Unauthorized" })));
    let page = says(&f, "It's a Plan rejected the API key.");
    // Right under the field.
    let ids: Vec<&str> = page.sections[0]
        .items
        .iter()
        .map(SettingsItem::id)
        .collect();
    assert_eq!(
        ids,
        [
            settings::SERVER,
            settings::API_KEY,
            settings::PROJECT,
            "project_list",
            settings::COMPLETED_DAYS
        ]
    );
    // Bruk's offline reads say the same, asking nothing.
    let before = f.urls().len();
    assert_eq!(project_notice(&f.project_schema()), project_notice(&page));
    assert_eq!(f.urls().len(), before);

    f.host.http().fail(
        PROJECTS,
        HttpError::Network {
            url: PROJECTS.to_owned(),
            message: "connection refused".to_owned(),
        },
    );
    says(
        &f,
        "Couldn't reach It's a Plan at plan.example.com: connection refused.",
    );
    let not_its_a_plan = format!(
        "plan.example.com doesn't answer like an It's a Plan server. Check its address: the API should be at {SERVER}/api."
    );
    f.respond(PROJECTS, error(404, json!({ "error": "Not found" })));
    says(&f, &not_its_a_plan);
    f.respond(PROJECTS, HttpFixture::json(&json!({ "ok": true })));
    says(&f, &not_its_a_plan);

    // A key that can work in no project says so.
    f.advance(30);
    f.respond(PROJECTS, HttpFixture::json(&json!([])));
    let page = f.page(json!({}));
    assert_eq!(project_choices(&page), []);
    assert_eq!(project_notice(&page), None);
    assert_eq!(
        project_description(&page),
        format!(
            "This API key can't read and edit work items in any It's a Plan project. Use a key whose owner can, here or under {PANE}."
        )
    );
}

#[test]
fn a_saved_project_stays_shown_and_saved_whether_listed_or_not() {
    let f = Fixture::new();
    f.save_pane(pane_values());
    f.respond(PROJECTS, projects_answer());

    // One the key can't edit any more comes first, so it still shows, and saving the page keeps it.
    let page = f.page(json!({ "project": "acme.OPS" }));
    let options = project_options(&page);
    assert_eq!(options.len(), 3);
    assert_eq!(options[0].value, "acme.OPS");
    assert_eq!(options[0].label, "acme.OPS");
    assert_eq!(
        options[0].description.as_deref(),
        Some("Saved before, but not one this key can read and edit work items in")
    );
    assert_eq!(
        project_description(&page),
        format!(
            "{PROJECT_HELP} acme.OPS, saved before, isn't one of them: it stays picked until you pick another, and Test & Sync says what's wrong with it."
        )
    );
    assert!(
        page.check_values(&map(json!({ "project": "acme.OPS" })))
            .is_empty()
    );

    // By its key alone, or its team's id and its key, the listed project keeps that value.
    for saved in ["MKT", "12.MKT"] {
        let page = f.page(json!({ "project": saved }));
        let options = project_options(&page);
        assert_eq!(options.len(), 2, "{saved}");
        let marketing = options
            .iter()
            .find(|option| option.label == "Marketing \u{b7} acme.MKT")
            .unwrap();
        assert_eq!(marketing.value, saved);
        assert_eq!(
            marketing.description.as_deref(),
            Some(format!("Saved as {saved}").as_str())
        );
        assert_eq!(project_description(&page), PROJECT_HELP);
        assert!(
            page.check_values(&map(json!({ "project": saved })))
                .is_empty()
        );
    }
    // Saved as its ref, it's the listed project, as it is.
    let page = f.page(json!({ "project": "acme.MKT" }));
    assert_eq!(project_options(&page)[1].value, "acme.MKT");
    assert_eq!(project_options(&page)[1].description, None);

    // A key alone that two listed projects share names neither, as It's a Plan won't take it.
    f.advance(30);
    f.respond(
        PROJECTS,
        HttpFixture::json(&json!([
            listed_project(3, 12, "acme", "MKT", "Marketing", all_permissions()),
            listed_project(7, 31, "beta", "MKT", "Beta marketing", all_permissions()),
        ])),
    );
    let page = f.page(json!({ "project": "MKT" }));
    let values: Vec<String> = project_options(&page)
        .into_iter()
        .map(|option| option.value)
        .collect();
    assert_eq!(values, ["MKT", "beta.MKT", "acme.MKT"]);

    // Before a server and key, or when the list fails, it's the only choice.
    let fresh = Fixture::new();
    let page = fresh.page(json!({ "project": "MKT" }));
    assert_eq!(project_choices(&page), choices(&[("MKT", "MKT")]));
    assert!(
        page.check_values(&map(json!({ "project": "MKT" })))
            .is_empty()
    );
    fresh.save_pane(pane_values());
    fresh.respond(
        PROJECTS,
        error(500, json!({ "error": "Database unavailable" })),
    );
    let page = fresh.page(json!({ "project": "MKT" }));
    assert_eq!(project_choices(&page), choices(&[("MKT", "MKT")]));
    assert!(project_notice(&page).is_some());
}

// ---- What a sync costs (BRUK-921) --------------------------------------------------------------

/// Answers the completed column's list with `issues`, for the window as the clock is now.
fn serve_done(f: &Fixture, filters: &str, issues: Vec<Value>) {
    let week_ago = time::format(f.now.load(Ordering::SeqCst) - 7 * 86_400);
    f.serve(
        &list_url(4, &format!("{filters}&updatedFrom={week_ago}")),
        issues,
    );
}

/// Looks up issue `number` directly, as Bruk does for one a list left out.
fn look_up(f: &Fixture, project: &IssueProject, number: u32) -> Result<Issue, ModuleError> {
    f.source()
        .lookup_work(
            &f.ctx(),
            project,
            WorkTarget::issue(number),
            &CancelToken::new(),
        )
        .map(|issue| issue.expect("a readable issue"))
}

#[test]
fn a_filtered_list_leaves_the_other_issues_details_for_the_next_list() {
    let f = Fixture::new();
    let p = f.board();
    let feature = with(listed(2, 2, &at(2)), json!({ "typeId": 21 }));
    let all = vec![listed(1, 2, &at(1)), feature.clone(), listed(3, 2, &at(3))];
    f.serve(&open_url(2), all.clone());
    f.serve_details(1..=4);
    let first = f.list(&p, &[]).unwrap();
    assert_eq!(f.details_read(0).len(), 3);

    for column in [1, 3] {
        f.serve(&list_url(column, "&typeId=21"), vec![]);
    }
    f.serve(&list_url(2, "&typeId=21"), vec![feature.clone()]);
    f.serve(
        &list_url(4, &format!("&typeId=21&updatedFrom={WEEK_AGO}")),
        vec![],
    );
    let features = [clause("type", "Feature")];
    let before = f.urls().len();
    let filtered = f.list(&p, &features).unwrap();
    assert!(filtered.complete);
    assert_eq!(numbers(&filtered), [2]);
    assert_eq!(f.list(&p, &[]).unwrap(), first);
    assert_eq!(f.details_read(before), Vec::<String>::new());

    // A filtered list can still add what it found and update what changed.
    let changed = with(feature, json!({ "updatedAt": "2026-12-06T10:00:00Z" }));
    let added = with(listed(4, 2, &at(4)), json!({ "typeId": 21 }));
    f.serve(
        &list_url(2, "&typeId=21"),
        vec![changed.clone(), added.clone()],
    );
    let before = f.urls().len();
    assert_eq!(numbers(&f.list(&p, &features).unwrap()), [2, 4]);
    assert_eq!(f.details_read(before), [details_url(2), details_url(4)]);
    f.serve(
        &open_url(2),
        vec![all[0].clone(), changed, all[2].clone(), added],
    );
    let before = f.urls().len();
    assert_eq!(numbers(&f.list(&p, &[]).unwrap()), [1, 2, 3, 4]);
    assert_eq!(f.details_read(before), Vec::<String>::new());
}

#[test]
fn an_issue_gone_from_a_complete_unfiltered_list_has_its_details_read_again() {
    let f = Fixture::new();
    let p = f.board();
    let all = vec![listed(1, 2, &at(1)), listed(2, 2, &at(2))];
    f.serve(&open_url(2), all.clone());
    f.serve_details(1..=2);
    f.list(&p, &[]).unwrap();

    f.serve(&open_url(2), vec![all[0].clone()]);
    let list = f.list(&p, &[]).unwrap();
    assert!(list.complete);
    assert_eq!(numbers(&list), [1]);

    // It comes back unchanged, so only a dropped entry makes its details be read again.
    f.serve(&open_url(2), all);
    let before = f.urls().len();
    assert_eq!(numbers(&f.list(&p, &[]).unwrap()), [1, 2]);
    assert_eq!(f.details_read(before), [details_url(2)]);
}

#[test]
fn lookups_share_the_project_and_members_a_list_read_for_thirty_seconds() {
    let f = Fixture::new();
    f.board();
    f.respond(PROJECT, board_answer(members_permission()));
    f.respond(&members_url(1), members_page(ada_and_grace(), 1, 2));
    let p = project(json!({ "project": "acme.MKT", "trust_roles": ["owner"] }));
    for number in 12..=14 {
        f.respond(&details_url(number), found(number, 4, json!([])));
    }
    // The requests one lookup sends.
    let requests = |number: u32| {
        let before = f.urls().len();
        let issue = look_up(&f, &p, number).unwrap();
        assert_eq!(issue.number, number);
        assert!(issue.author_trusted, "Ada is an owner");
        f.urls()[before..].to_vec()
    };
    let access = || vec![PROJECT.to_owned(), members_url(1)];
    let fresh = |number| [access(), vec![details_url(number)]].concat();

    f.list(&p, &[]).unwrap();
    for number in 12..=14 {
        assert_eq!(requests(number), [details_url(number.into())]);
    }
    // Lookups don't make what was read last any longer.
    f.advance(29);
    assert_eq!(requests(12), [details_url(12)]);
    f.advance(1);
    assert_eq!(requests(12), fresh(12));
    assert_eq!(requests(13), [details_url(13)]);

    // Lists and Test & Sync read their own, which the lookups after them share.
    for testing in [false, true] {
        f.advance(29);
        serve_done(&f, "", vec![]);
        let before = f.urls().len();
        if testing {
            f.test_and_sync(&p).unwrap();
        } else {
            f.list(&p, &[]).unwrap();
        }
        let urls = f.urls()[before..].to_vec();
        for url in access() {
            assert_eq!(urls.iter().filter(|sent| **sent == url).count(), 1, "{url}");
        }
        f.advance(29);
        assert_eq!(requests(14), [details_url(14)], "testing={testing}");
    }

    // The columns to choose from are always read from It's a Plan.
    let before = f.urls().len();
    f.source()
        .tracker_states(&f.ctx(), &p, WorkKind::Issue, &CancelToken::new())
        .unwrap();
    assert_eq!(f.urls()[before..], [PROJECT]);
}

#[test]
fn lookups_never_share_access_across_servers_keys_projects_or_trust_settings() {
    let base = json!({ "project": "acme.MKT", "server": SERVER, "api_key": "project-key" });
    let other_server = "https://other.example.com/api/projects/acme.MKT";
    let other_project = "https://plan.example.com/api/projects/acme.OPS";
    for (changes, replaced_key, expected) in [
        (
            json!({ "server": "https://other.example.com" }),
            None,
            other_server,
        ),
        (json!({ "project": "acme.OPS" }), None, other_project),
        (json!({ "api_key": "pane-key" }), None, PROJECT),
        (json!({}), Some("iap-project-replaced-000"), PROJECT),
        (json!({ "trust_members": false }), None, PROJECT),
    ] {
        let f = Fixture::new();
        f.board();
        f.respond(&details_url(12), found(12, 4, json!([])));
        for url in [other_server, other_project] {
            f.respond(url, HttpFixture::status(404));
        }
        let p = project(base.clone());
        f.list(&p, &[]).unwrap();
        let before = f.urls().len();
        assert!(look_up(&f, &p, 12).unwrap().author_trusted);
        assert_eq!(f.urls()[before..], [details_url(12)], "the same settings");

        if let Some(key) = replaced_key {
            f.host.secrets().insert_picked("project-key", key);
        }
        let before = f.urls().len();
        let issue = look_up(&f, &project(with(base.clone(), changes.clone())), 12);
        assert_eq!(f.urls()[before], expected, "{changes} {replaced_key:?}");
        if expected == PROJECT {
            assert_eq!(f.urls()[before..], [PROJECT.to_owned(), details_url(12)]);
            assert_eq!(
                issue.unwrap().author_trusted,
                changes.get("trust_members").is_none()
            );
        } else {
            assert!(issue.is_err());
        }
    }
}

/// A project that trusts only owners, and a lookup of issue 12 that has read the project and waits
/// to read its members while `meanwhile` happens. The lookup then goes on, and trusts Ada.
fn while_a_lookup_reads<T>(
    meanwhile: impl FnOnce(&Fixture, &IssueProject) -> T,
) -> (Fixture, IssueProject, T) {
    let mut f = Fixture::new();
    // A rate-limited request meets the test here twice: when it starts to wait, and to go on.
    let gate = Arc::new(Barrier::new(2));
    let (pause, clock) = (gate.clone(), f.now.clone());
    f.module = ItsAPlanModule::with_parts(
        Arc::new(move |_: &CancelToken, _: Duration| {
            pause.wait();
            pause.wait();
            false
        }),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    f.board();
    f.respond(PROJECT, board_answer(members_permission()));
    f.respond(
        &members_url(1),
        HttpFixture::status(429).with_header("Retry-After", "1"),
    );
    f.respond(&details_url(12), found(12, 4, json!([])));
    let p = project(json!({ "project": "acme.MKT", "trust_roles": ["owner"] }));
    // Checks wait until the lookup has ended: a panic before that would leave it waiting.
    let (looked_up, given) = std::thread::scope(|scope| {
        let lookup = scope.spawn(|| look_up(&f, &p, 12));
        gate.wait();
        f.respond(&members_url(1), members_page(ada_and_grace(), 1, 2));
        let given = meanwhile(&f, &p);
        gate.wait();
        (lookup.join().unwrap(), given)
    });
    let trusted = looked_up.unwrap().author_trusted;
    assert!(trusted, "it read the project first");
    (f, p, given)
}

#[test]
fn a_slow_read_never_replaces_the_access_that_a_newer_one_kept() {
    let mut without_ada: Value =
        serde_json::from_slice(&board_answer(members_permission()).body).unwrap();
    without_ada["assignees"].as_array_mut().unwrap().remove(0);
    // Both reads can begin in the same second.
    for later in [5, 0] {
        let (f, p, list) = while_a_lookup_reads(|f, p| {
            // Ada leaves, and a whole list goes by.
            f.advance(later);
            f.respond(PROJECT, HttpFixture::json(&without_ada));
            serve_done(f, "", vec![]);
            f.list(p, &[])
        });
        list.unwrap();
        let before = f.urls().len();
        assert!(!look_up(&f, &p, 12).unwrap().author_trusted);
        assert_eq!(f.urls()[before..], [details_url(12)], "the list's access");
    }
}

#[test]
fn a_slow_read_never_brings_back_access_refused_while_it_went_on() {
    let read_only = json!({ "work_items": { "read": true, "edit": false } });
    for (url, refusal) in [
        (PROJECT.to_owned(), HttpFixture::status(403)),
        (PROJECT.to_owned(), board_answer(read_only)),
        (members_url(1), HttpFixture::status(403)),
        (open_url(1), HttpFixture::status(401)),
    ] {
        let (f, p, list) = while_a_lookup_reads(|f, p| {
            f.respond(&url, refusal);
            let list = f.list(p, &[]);
            f.respond(&members_url(1), members_page(ada_and_grace(), 1, 2));
            list
        });
        list.unwrap_err();
        f.respond(PROJECT, board_answer(members_permission()));
        let before = f.urls().len();
        look_up(&f, &p, 12).unwrap();
        assert_eq!(
            f.urls()[before..],
            [PROJECT.to_owned(), members_url(1), details_url(12)],
            "after {url} was refused"
        );
        // What that lookup read is kept as usual.
        let before = f.urls().len();
        look_up(&f, &p, 12).unwrap();
        assert_eq!(f.urls()[before..], [details_url(12)]);
    }
}

#[test]
fn a_refused_issue_request_makes_the_next_lookup_read_the_project_again() {
    let f = Fixture::new();
    let p = f.board();
    let answer = || f.respond(&details_url(12), found(12, 4, json!([])));
    let requests = || {
        let before = f.urls().len();
        look_up(&f, &p, 12).unwrap();
        f.urls()[before..].to_vec()
    };
    answer();
    f.list(&p, &[]).unwrap();
    assert_eq!(requests(), [details_url(12)]);

    for (status, dropped) in [(401, true), (403, true), (404, false)] {
        f.respond(&details_url(12), HttpFixture::status(status));
        look_up(&f, &p, 12).unwrap_err();
        answer();
        let expected = if dropped {
            vec![PROJECT.to_owned(), details_url(12)]
        } else {
            vec![details_url(12)]
        };
        assert_eq!(requests(), expected, "after a {status}");
    }

    // The same goes for a list whose issues are refused after it read the project.
    for status in [401, 403] {
        f.respond(&open_url(1), HttpFixture::status(status));
        f.list(&p, &[]).unwrap_err();
        assert_eq!(
            requests(),
            [PROJECT.to_owned(), details_url(12)],
            "after a list's {status}"
        );
    }

    // So is a filter for the key's own user, when It's a Plan no longer knows the key.
    f.respond(ME, signed_out());
    f.list(&p, &[clause("assignee", "@me")]).unwrap_err();
    assert_eq!(requests(), [PROJECT.to_owned(), details_url(12)]);
}

#[test]
fn a_refused_change_makes_the_next_lookup_read_the_project_again() {
    let f = Fixture::new();
    let p = f.board();
    f.respond(&details_url(12), found(12, 2, json!([10, 11])));
    let requests = || {
        let before = f.urls().len();
        look_up(&f, &p, 12).unwrap();
        f.urls()[before..].to_vec()
    };
    let (source, cancel) = (f.source(), CancelToken::new());
    let target = || WorkTarget::issue(12);
    let comment = || source.comment_on_issue(&f.ctx(), &p, target(), "Done", &cancel);
    let ready = strings(&["agent-ready"]);
    let label = || source.update_labels(&f.ctx(), &p, target(), &[], &ready, &cancel);
    let status = || source.set_status(&f.ctx(), &p, target(), "closed", &cancel);
    let comments = format!("{ISSUE_12}/comments");
    type Change<'a> = &'a dyn Fn() -> Result<(), ModuleError>;
    let changes = [
        (HttpMethod::Post, comments.as_str(), &comment as Change),
        (HttpMethod::Patch, ISSUE_12, &label),
        (HttpMethod::Patch, ISSUE_12, &status),
    ];
    f.list(&p, &[]).unwrap();
    for (method, url, change) in changes {
        for (answer, dropped) in [(200, false), (500, false), (401, true), (403, true)] {
            f.host
                .http()
                .respond_to(method, url, HttpFixture::status(answer));
            assert_eq!(change().is_ok(), answer == 200);
            let expected = if dropped {
                vec![PROJECT.to_owned(), details_url(12)]
            } else {
                vec![details_url(12)]
            };
            assert_eq!(requests(), expected, "{method} {url} gave a {answer}");
        }
    }
}

#[test]
fn a_key_never_uses_the_details_another_one_read() {
    let f = Fixture::new();
    let p = f.board();
    let other = project(json!({ "project": "acme.MKT", "api_key": "project-key" }));
    f.serve(&open_url(2), vec![listed(1, 2, &at(1))]);
    f.serve_details([1]);
    let details = |p: &IssueProject| {
        let before = f.urls().len();
        assert_eq!(numbers(&f.list(p, &[]).unwrap()), [1]);
        f.details_read(before)
    };
    for p in [&p, &other] {
        assert_eq!(details(p), [details_url(1)]);
    }
    for p in [&p, &other] {
        assert!(details(p).is_empty(), "each goes on with its own");
    }
    f.host
        .secrets()
        .insert_picked("project-key", "iap-project-replaced-000");
    assert_eq!(details(&other), [details_url(1)]);
}

/// The project the issue measured: 72 listed issues, older closed ones of which each sync looks
/// up 20, and one intake whose filter It's a Plan has to check.
#[test]
fn the_second_sync_of_an_unchanged_project_takes_about_thirty_requests() {
    let f = Fixture::new();
    let p = f.board();
    let feature = with(listed(1, 2, &at(1)), json!({ "typeId": 21 }));
    let mut open = vec![feature.clone()];
    open.extend((2..=60).map(|number| listed(number, 2, &at(number as i64))));
    f.serve(&open_url(2), open);
    let done: Vec<_> = (61..=72)
        .map(|number| {
            with(
                listed(number, 4, &at(number as i64)),
                json!({ "updatedAt": days_ago(1), "completedAt": days_ago(1) }),
            )
        })
        .collect();
    for column in [1, 3] {
        f.serve(&list_url(column, "&typeId=21"), vec![]);
    }
    f.serve(&list_url(2, "&typeId=21"), vec![feature]);
    f.serve_details(1..=72);
    for number in 101..=140 {
        f.respond(&details_url(number), found(number, 4, json!([])));
    }
    let sync = |older: std::ops::RangeInclusive<u32>| {
        serve_done(&f, "", done.clone());
        serve_done(&f, "&typeId=21", vec![]);
        let before = f.urls().len();
        assert_eq!(f.list(&p, &[]).unwrap().issues.len(), 72);
        for number in older {
            look_up(&f, &p, number).unwrap();
        }
        assert_eq!(
            numbers(&f.list(&p, &[clause("type", "Feature")]).unwrap()),
            [1]
        );
        f.urls().len() - before
    };
    sync(121..=140);
    f.advance(300);
    let second = sync(101..=120);
    assert!(second <= 30, "the second sync sent {second} requests");
}
