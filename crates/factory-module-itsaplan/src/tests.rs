//! The It's a Plan module against the test host: It's a Plan's API answered by the fake HTTP
//! service, the pane's saved settings and the picked keys kept in memory.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleSettingsHandler,
    issues::{IssueList, IssueProject, IssueSourceProvider},
    secret::SecretString,
    services::{HttpError, HttpMethod, SettingsScope},
    settings::{Field, FieldKind, SettingActionOutcome, SettingsItem, SettingsMap, SettingsSchema},
    testing::{HttpFixture, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    ItsAPlanModule,
    api::{ApiError, Client, Route, parse_retry_after, percent_encode},
    check_project_ref,
    config::{self, Origin, Server},
    normalize_server, settings,
};

const SERVER: &str = "https://plan.example.com";
const ME: &str = "https://plan.example.com/api/me";
const PROJECT: &str = "https://plan.example.com/api/projects/acme.MKT";
const PANE: &str = "Settings › Modules › It's a Plan";
const PROJECT_PAGE: &str = "Project Settings › Issues & intake";
const PANE_KEY: &str = "iap-pane-0123456789";
const PROJECT_KEY: &str = "iap-project-9876543210";

struct Fixture {
    _temp: TempDir,
    host: TestHost,
    module: ItsAPlanModule,
    /// How long each rate limit was waited out, in order.
    pauses: Arc<Mutex<Vec<Duration>>>,
    /// Whether a wait ends as if the call were cancelled during it.
    cancel_while_waiting: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let pauses: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let cancel_while_waiting = Arc::new(AtomicBool::new(false));
        let module = {
            let (pauses, cancelled) = (pauses.clone(), cancel_while_waiting.clone());
            ItsAPlanModule::with_pause(Arc::new(move |_: &CancelToken, wait: Duration| {
                pauses.lock().unwrap().push(wait);
                cancelled.load(Ordering::SeqCst)
            }))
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
        }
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

fn field<'a>(schema: &'a SettingsSchema, id: &str) -> &'a Field {
    schema.field(id).unwrap_or_else(|| panic!("no field {id}"))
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
    assert!(
        page.defaults().is_empty(),
        "a default would hide the pane's value"
    );
    assert!(field(&page, settings::PROJECT).required);
    for id in [
        settings::SERVER,
        settings::API_KEY,
        settings::COMPLETED_DAYS,
    ] {
        assert!(!field(&page, id).required, "{id} can be left to the pane");
    }
    assert_eq!(
        placeholder(field(&page, settings::PROJECT)),
        Some("team.KEY")
    );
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
    assert!(message(&err).starts_with("Set the It's a Plan project (team.KEY)"));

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
    f.respond(PROJECT, project_answer(all_permissions(), json!([])));
    let err = f
        .test_and_sync(&project(json!({
            "project": "acme.MKT",
            "server": "https://plan.example.com/api",
            "api_key": "project-key",
        })))
        .unwrap_err();
    assert!(matches!(err, ModuleError::Unsupported { .. }), "{err}");

    assert_eq!(f.urls(), [ME, PROJECT]);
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
    let err = f
        .test_and_sync(&project(json!({ "project": "acme.MKT" })))
        .unwrap_err();
    assert!(matches!(err, ModuleError::Unsupported { .. }), "{err}");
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

    // A key that can't create labels doesn't stop the check: listing comes next, and its outcome
    // carries what was found.
    let no_labels =
        json!({ "work_items": { "read": true, "edit": true }, "labels": { "create": false } });
    let (_, err) = run(
        &own_server_with_panes_key,
        signed_in(),
        Some(project_answer(
            no_labels.clone(),
            json!([{ "id": 1, "name": "bug" }]),
        )),
    );
    assert_eq!(
        message(&err),
        format!(
            "This API key can't create labels in acme.MKT, so the agent-working label works only once the project has it. {own_server_pane_key} Syncing issues from It's a Plan isn't supported."
        )
    );
    let (_, err) = run(
        &own_server_with_panes_key,
        signed_in(),
        Some(project_answer(
            no_labels,
            json!([{ "id": 2, "name": "Agent-Working" }]),
        )),
    );
    assert_eq!(
        err,
        ModuleError::unsupported("syncing issues from It's a Plan"),
        "the project has the label already"
    );

    let (f, err) = run(
        &from_pane_with_own_key,
        signed_in(),
        Some(project_answer(all_permissions(), json!([]))),
    );
    assert_eq!(
        err,
        ModuleError::unsupported("syncing issues from It's a Plan")
    );
    assert!(f.host.log().contains(
        "itsaplan.check.passed host=plan.example.com project=acme.MKT server_from=module key_from=project completed_days=7 completed_days_from=default notes=0"
    ));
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
fn listing_commenting_and_labelling_are_not_built_yet() {
    let f = Fixture::new();
    let source = f.source();
    let project =
        project(json!({ "project": "acme.MKT", "server": SERVER, "api_key": "project-key" }));
    let cancel = CancelToken::new();
    assert!(matches!(
        source.list_issues(&f.ctx(), &project, &[], &cancel),
        Err(ModuleError::Unsupported { .. })
    ));
    assert!(matches!(
        source.comment_on_issue(&f.ctx(), &project, 12, "Done", &cancel),
        Err(ModuleError::Unsupported { .. })
    ));
    assert!(matches!(
        source.update_labels(
            &f.ctx(),
            &project,
            12,
            &["agent-working".to_owned()],
            &[],
            &cancel
        ),
        Err(ModuleError::Unsupported { .. })
    ));
    assert!(matches!(
        source.set_status(&f.ctx(), &project, 12, "done", &cancel),
        Err(ModuleError::Unsupported { .. })
    ));
    assert!(f.urls().is_empty());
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
