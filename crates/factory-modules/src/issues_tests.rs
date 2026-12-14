//! Issue sources (`issues.backend`) through the host, with a fake tracker module.

use std::sync::{Arc, Mutex, mpsc};

use factory_module_api::{
    CancelToken, Capability, IssueSourceId, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    issues::{
        ISSUE_NUMBER_LIMIT, Issue, IssueFilterClause, IssueFilterQualifier, IssueList,
        IssueProject, IssueSourceDescriptor, IssueSourceProvider, PullRequest, TrackerState,
        WorkKind, WorkTarget, standard,
    },
    services::{HttpRequest, ProcessSpec, SettingsScope},
    settings::{
        Field, FieldKind, FieldProblem, Notice, NoticeTone, SettingsMap, SettingsSchema,
        SettingsSection,
    },
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use serde_json::json;

use crate::{HostError, MemorySettings, ModuleHost, ModuleHostConfig, SettingsBackend, lock};

const PICKED: &str = "trk_SECRET_0123456789";

/// What the fake tracker saw.
#[derive(Default)]
struct Seen {
    projects: Vec<IssueProject>,
    filters: Vec<Vec<IssueFilterClause>>,
    calls: Vec<String>,
    receipts: Vec<Evidence>,
    lookups: Vec<OperationId>,
    /// The project each time the settings page was drawn.
    pages: Vec<IssueProject>,
}

struct Tracker {
    id: &'static str,
    seen: Arc<Mutex<Seen>>,
    /// Blocks `list_issues` until something is sent, after saying it started.
    hold: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl Tracker {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            seen: Arc::default(),
            hold: Mutex::new(None),
        }
    }
}

fn pull_request(number: u32) -> Issue {
    Issue::new(number, "Change", "https://tracker.example/change").with_pull_request(
        PullRequest::new(
            "topic",
            "main",
            "a".repeat(40),
            false,
            format!("refs/pull/{number}/head"),
        ),
    )
}

impl OperationVerifier for Tracker {
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let mut seen = lock(&self.seen);
        seen.lookups.push(id);
        Ok(seen.receipts.iter().find(|r| r.operation_id == id).cloned())
    }
}

impl IssueSourceProvider for Tracker {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::new(self.id).unwrap(), "Tracker", "Tk")
            .with_description("Cards from one board")
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        if kind == WorkKind::PullRequest {
            return vec![IssueFilterQualifier::new(
                standard::COMMENTS,
                "Comments",
                "Count",
            )];
        }
        vec![
            IssueFilterQualifier::new(standard::LABEL, "Has label", "Label"),
            IssueFilterQualifier::new("sprint", "Sprint", "Sprint name"),
        ]
    }

    fn settings_schema(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        let mut board = Field::new("board", "Board", FieldKind::text()).with_required(true);
        if let Some(remote) = &project.git_remote_url {
            board = board.with_default(json!(remote));
        }
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("tracker", "Tracker")
                .with_item(board)
                .with_item(
                    Field::new("column", "Column", FieldKind::text()).with_default(json!("Todo")),
                )
                .with_item(Field::new("token", "Token", FieldKind::secret_picker())),
        ))
    }

    /// The page, with what the board offers, as a page that reads the tracker would.
    fn settings_page(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        _cancel: &CancelToken,
    ) -> Result<SettingsSchema, ModuleError> {
        lock(&self.seen).pages.push(project.clone());
        let mut schema = self.settings_schema(ctx, project)?;
        schema.sections[0]
            .items
            .push(Notice::new("found", NoticeTone::Info, "On the board", "3 columns").into());
        Ok(schema)
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(match project.text_setting("board") {
            Some(board) if board.contains(' ') => {
                vec![FieldProblem::new("board", "can't have spaces")]
            }
            _ => Vec::new(),
        })
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        _cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        {
            let mut seen = lock(&self.seen);
            seen.projects.push(project.clone());
            seen.filters.push(filters.to_vec());
            seen.calls.push("list".to_owned());
        }
        if let Some((started, release)) = lock(&self.hold).take() {
            started.send(()).unwrap();
            release.recv().unwrap();
        }
        if let Some(reference) = project.text_setting("token") {
            let token = ctx.secrets().get_picked(reference)?.unwrap();
            return Err(ModuleError::other(format!(
                "the board refused {}",
                token.expose()
            )));
        }
        Ok(IssueList::new(
            project.text_setting("board").unwrap_or_default(),
            vec![
                Issue::new(1, "First", "https://tracker.example/1"),
                pull_request(2),
                Issue::new(1 << 31, "Too big", "https://tracker.example/x"),
            ],
        ))
    }

    fn list_pull_requests(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        _cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        lock(&self.seen).filters.push(filters.to_vec());
        Ok(IssueList::new(
            project.text_setting("column").unwrap(),
            vec![
                pull_request(1),
                pull_request(1 << 31),
                Issue::new(2, "Wrong kind", "https://tracker.example/2"),
            ],
        )
        .with_complete(false)
        .with_server_filtered(true))
    }

    fn tracker_states(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
        kind: WorkKind,
        _cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        let initial = TrackerState::new("todo", project.text_setting("column").unwrap(), false);
        let last = match kind {
            WorkKind::Issue => TrackerState::new("cancelled", "Cancelled", true),
            WorkKind::PullRequest => TrackerState::new("merged", "Merged", true),
        };
        Ok(vec![initial, last])
    }

    fn lookup_work(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        lock(&self.seen).calls.push("lookup".into());
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        match target.number {
            1 if target.kind == WorkKind::PullRequest => Ok(Some(pull_request(1))),
            1 => Ok(Some(
                Issue::new(1, "Card", "https://tracker.example/1")
                    .with_body(project.text_setting("column").unwrap())
                    .with_label("bug")
                    .with_state("cancelled")
                    .with_tracker_state(TrackerState::new("cancelled", "Cancelled", true)),
            )),
            2 => Ok(None),
            3 => Err(ModuleError::denied("access denied")),
            4 => Ok(Some(pull_request(4))),
            _ => Ok(Some(Issue::new(
                1,
                "Wrong number",
                "https://tracker.example/1",
            ))),
        }
    }

    fn comment_verifier(&self) -> Option<&dyn OperationVerifier> {
        Some(self)
    }

    fn comment_for_operation(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.comment_on_issue(ctx, project, target, body, cancel)?;
        let result = json!({"output":"posted","exit_code":0,"status":"completed"});
        lock(&self.seen)
            .receipts
            .push(Evidence::new(id, Verification::Completed(result)));
        Err(ModuleError::denied("lost acknowledgement"))
    }

    fn comment_on_issue(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        target: WorkTarget,
        body: &str,
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        lock(&self.seen).calls.push(format!(
            "comment {}#{}: {body}",
            target.kind.as_str(),
            target.number
        ));
        Ok(())
    }

    fn update_labels(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        lock(&self.seen).calls.push(format!(
            "labels {}#{}: +{add:?} -{remove:?}",
            target.kind.as_str(),
            target.number
        ));
        Ok(())
    }
}

struct TrackerModule {
    id: &'static str,
    manifest_sources: Vec<&'static str>,
    sources: Vec<Arc<Tracker>>,
    capabilities: Vec<Capability>,
}

impl TrackerModule {
    fn new(id: &'static str, source: &'static str) -> Self {
        Self {
            id,
            manifest_sources: vec![source],
            sources: vec![Arc::new(Tracker::new(source))],
            capabilities: vec![Capability::Secrets],
        }
    }

    fn tracker(&self) -> Arc<Tracker> {
        Arc::clone(&self.sources[0])
    }
}

impl Module for TrackerModule {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = ModuleManifest::new(ModuleId::new(self.id).unwrap(), "Tracker Kit", "1");
        for capability in &self.capabilities {
            manifest = manifest.with_capability(capability.clone());
        }
        for source in &self.manifest_sources {
            manifest = manifest.with_issue_source(IssueSourceId::new(*source).unwrap());
        }
        manifest
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        self.sources
            .iter()
            .map(|source| Arc::clone(source) as Arc<dyn IssueSourceProvider>)
            .collect()
    }
}

struct Picks;

impl crate::PickedSecrets for Picks {
    fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
        Ok((reference == "secret-1").then(|| secrecy::SecretString::from(PICKED.to_owned())))
    }
}

fn host(
    settings: Arc<MemorySettings>,
    modules: Vec<Arc<dyn Module>>,
) -> (tempfile::TempDir, ModuleHost) {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_settings(settings)
            .with_picked_secrets(Arc::new(Picks)),
        modules,
    );
    (home, host)
}

fn project(id: u64) -> IssueProject {
    IssueProject::new(id, "api", "/src/api")
}

fn map(value: serde_json::Value) -> SettingsMap {
    serde_json::from_value(value).unwrap()
}

#[test]
fn issue_sources_come_from_the_modules_that_are_on() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module.clone()]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    let sources = host.issue_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].module_id, "acme.tracker");
    assert_eq!(sources[0].module_name, "Tracker Kit");
    assert_eq!(sources[0].descriptor.name, "Tracker");
    assert_eq!(sources[0].qualifiers[&WorkKind::Issue].len(), 2);
    assert!(host.issue_source("tracker").is_some());

    host.set_module_enabled("acme.tracker", false).unwrap();
    assert!(host.issue_sources().is_empty());
    let err = host
        .list_issues("tracker", &project(1), &[], &CancelToken::new())
        .unwrap_err();
    assert!(
        matches!(&err, HostError::ModuleOff { module } if module == "Tracker Kit"),
        "{err:?}"
    );
    assert!(lock(&module.tracker().seen).calls.is_empty());
    assert!(matches!(
        host.list_issues("jira", &project(1), &[], &CancelToken::new()),
        Err(HostError::UnknownIssueSource(_))
    ));

    host.set_module_enabled("acme.tracker", true).unwrap();
    assert_eq!(host.issue_sources().len(), 1);
}

#[test]
fn modules_whose_issue_sources_dont_fit_are_left_out() {
    let mut unlisted = TrackerModule::new("acme.unlisted", "tracker");
    unlisted.manifest_sources.clear();
    let mut missing = TrackerModule::new("acme.missing", "tracker");
    missing.sources.clear();
    let first = TrackerModule::new("acme.first", "shared");
    let second = TrackerModule::new("acme.second", "shared");
    let (_home, host) = host(
        Arc::new(MemorySettings::new()),
        vec![
            Arc::new(unlisted),
            Arc::new(missing),
            Arc::new(first),
            Arc::new(second),
        ],
    );
    let failures: Vec<(String, String)> = host
        .failures()
        .iter()
        .map(|failure| {
            (
                failure.module_id.as_ref().unwrap().to_string(),
                failure.error.to_string(),
            )
        })
        .collect();
    assert_eq!(
        failures,
        [
            (
                "acme.unlisted".to_owned(),
                "module `acme.unlisted` returns issue source `tracker`, which its manifest doesn't list".to_owned()
            ),
            (
                "acme.missing".to_owned(),
                "module `acme.missing` lists issue source `tracker` but doesn't return it".to_owned()
            ),
            (
                "acme.second".to_owned(),
                "module `acme.second` provides the issue source `shared`, which module `acme.first` already provides".to_owned()
            ),
        ]
    );
    assert_eq!(host.issue_sources().len(), 1);
}

#[test]
fn project_settings_are_checked_saved_per_project_and_passed_to_every_call() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module.clone()]);
    let tracker = module.tracker();

    let with_remote = project(7).with_git_remote_url("acme/board");
    let schema = host
        .issue_source_settings_schema("tracker", &with_remote)
        .unwrap();
    assert_eq!(schema.defaults()["board"], "acme/board");

    // What doesn't fit the schema, or the source's own check, isn't saved.
    let err = host
        .save_issue_source_settings("tracker", &project(7), &map(json!({ "column": "Doing" })))
        .unwrap_err();
    assert!(
        matches!(&err, HostError::InvalidSettings(p) if p[0].field == "board"),
        "{err:?}"
    );
    let err = host
        .save_issue_source_settings("tracker", &project(7), &map(json!({ "board": "a b" })))
        .unwrap_err();
    assert_eq!(err.to_string(), "board can't have spaces");

    // The module's other keys for the project stay; fields not on the page aren't kept.
    settings
        .save(
            &ModuleId::from_static("acme.tracker"),
            SettingsScope::Project(7),
            &map(json!({ "cursor": 42 })),
        )
        .unwrap();
    host.save_issue_source_settings(
        "tracker",
        &project(7),
        &map(json!({ "board": "acme/board", "stray": true })),
    )
    .unwrap();
    assert_eq!(
        host.issue_source_settings("tracker", 7).unwrap(),
        map(json!({ "board": "acme/board", "cursor": 42 }))
    );
    assert!(host.issue_source_settings("tracker", 8).unwrap().is_empty());

    // Each call gets the project's values with the defaults filled in.
    let list = host
        .list_issues("tracker", &project(7), &[], &CancelToken::new())
        .unwrap();
    assert_eq!(list.source_label, "acme/board");
    let seen = lock(&tracker.seen);
    assert_eq!(seen.projects[0].id, 7);
    assert_eq!(seen.projects[0].settings["board"], "acme/board");
    assert_eq!(seen.projects[0].settings["column"], "Todo");
    drop(seen);

    host.comment_on_issue(
        "tracker",
        &project(7),
        WorkTarget::issue(1),
        "Done",
        &CancelToken::new(),
    )
    .unwrap();
    host.update_issue_labels(
        "tracker",
        &project(7),
        WorkTarget::issue(1),
        &["working".to_owned()],
        &[],
        &CancelToken::new(),
    )
    .unwrap();
    let err = host
        .set_issue_status(
            "tracker",
            &project(7),
            WorkTarget::issue(1),
            "Done",
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(err.to_string().contains("isn't supported"), "{err}");
    assert_eq!(
        lock(&tracker.seen).calls[1..],
        [
            "comment issue#1: Done",
            "labels issue#1: +[\"working\"] -[]"
        ]
    );
}

#[test]
fn the_page_is_drawn_from_settings_page_while_calls_and_saves_read_settings_schema() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module.clone()]);
    let tracker = module.tracker();

    // Saving checks the values with the schema read offline, drawing nothing.
    host.save_issue_source_settings(
        "tracker",
        &project(7),
        &map(json!({ "board": "acme/board" })),
    )
    .unwrap();
    assert!(lock(&tracker.seen).pages.is_empty());

    // The page people see is the source's settings_page, from what is stored.
    let page = host
        .issue_source_settings_schema("tracker", &project(7))
        .unwrap();
    assert!(page.items().any(|item| item.id() == "found"));
    {
        let seen = lock(&tracker.seen);
        assert_eq!(seen.pages.len(), 1);
        assert_eq!(
            seen.pages[0].settings,
            map(json!({ "board": "acme/board" }))
        );
    }

    // A sync fills in defaults from the schema read offline, drawing nothing either.
    host.list_issues("tracker", &project(7), &[], &CancelToken::new())
        .unwrap();
    let seen = lock(&tracker.seen);
    assert_eq!(seen.pages.len(), 1);
    assert_eq!(seen.projects[0].settings["column"], "Todo");
}

#[test]
fn seeding_fills_only_projects_with_nothing_stored() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module]);
    assert!(
        host.seed_issue_source_settings("tracker", 3, &map(json!({ "board": "old" })))
            .unwrap()
    );
    assert!(
        !host
            .seed_issue_source_settings("tracker", 3, &map(json!({ "board": "new" })))
            .unwrap()
    );
    assert_eq!(
        host.issue_source_settings("tracker", 3).unwrap()["board"],
        "old"
    );

    // While the module is off too.
    host.set_module_enabled("acme.tracker", false).unwrap();
    assert!(
        host.seed_issue_source_settings("tracker", 4, &map(json!({ "board": "b" })))
            .unwrap()
    );
}

#[test]
fn issue_lists_reject_unknown_filters_and_drop_unusable_items() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module.clone()]);
    host.save_issue_source_settings("tracker", &project(1), &map(json!({ "board": "b" })))
        .unwrap();
    let filters = [
        IssueFilterClause::label("bug"),
        IssueFilterClause::raw("sprint", "42", false),
        IssueFilterClause::raw("involves", "alice", false),
    ];
    assert!(matches!(
        host.test_and_sync_issues("tracker", &project(1), &filters, &CancelToken::new()),
        Err(HostError::Module(ModuleError::InvalidInput { .. }))
    ));
    assert!(lock(&module.tracker().seen).filters.is_empty());
    let list = host
        .test_and_sync_issues("tracker", &project(1), &filters[..2], &CancelToken::new())
        .unwrap();
    assert_eq!(
        list.issues.iter().map(|i| i.number).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(lock(&module.tracker().seen).filters[0], filters[..2]);
}

#[test]
fn comment_filters_can_be_supported_only_for_pull_requests() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module.clone()]);
    let info = host.issue_source("tracker").unwrap();
    assert_eq!(
        info.qualifiers[&WorkKind::PullRequest][0].id,
        standard::COMMENTS
    );
    assert!(
        !info.qualifiers[&WorkKind::Issue]
            .iter()
            .any(|q| q.id == standard::COMMENTS)
    );
    let filters = [IssueFilterClause::raw(standard::COMMENTS, ">3", false)];
    let cancel = CancelToken::new();
    assert!(matches!(
        host.list_issues("tracker", &project(1), &filters, &cancel),
        Err(HostError::Module(ModuleError::InvalidInput { .. }))
    ));
    assert!(matches!(
        host.list_pull_requests(
            "tracker",
            &project(1),
            &[IssueFilterClause::label("bug")],
            &cancel
        ),
        Err(HostError::Module(ModuleError::InvalidInput { .. }))
    ));
    let list = host
        .list_pull_requests("tracker", &project(1), &filters, &cancel)
        .unwrap();
    assert_eq!(lock(&module.tracker().seen).filters, [filters]);
    assert_eq!(list.issues, [pull_request(1)]);
    assert_eq!(list.source_label, "Todo");
    assert!(list.server_filtered);
    assert!(!list.complete);
}

#[test]
fn errors_have_the_secrets_the_module_read_removed() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module]);
    host.save_issue_source_settings(
        "tracker",
        &project(1),
        &map(json!({ "board": "b", "token": "secret-1" })),
    )
    .unwrap();
    host.set_picked_secret(
        &ModuleId::from_static("acme.tracker"),
        SettingsScope::Project(1),
        "issues/tracker/token",
        Some("secret-1"),
    )
    .unwrap();
    let err = host
        .list_issues("tracker", &project(1), &[], &CancelToken::new())
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("the board refused"), "{err}");
    assert!(!err.contains(PICKED), "{err}");
}

#[test]
fn a_module_cant_be_turned_off_while_its_issue_source_is_busy() {
    let settings = Arc::new(MemorySettings::new());
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::clone(&settings), vec![module.clone()]);
    let host = Arc::new(host);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&module.tracker().hold) = Some((started_tx, release_rx));
    let syncing = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            host.list_issues("tracker", &project(1), &[], &CancelToken::new())
        })
    };
    started_rx.recv().unwrap();
    assert!(matches!(
        host.set_module_enabled("acme.tracker", false),
        Err(HostError::ModuleBusy { .. })
    ));
    release_tx.send(()).unwrap();
    syncing.join().unwrap().unwrap();
    host.set_module_enabled("acme.tracker", false).unwrap();
}

#[test]
fn issue_sources_reach_only_the_hosts_and_processes_their_manifest_asks_for() {
    struct Probe {
        ctx: Mutex<Option<ModuleContext>>,
        capabilities: Vec<Capability>,
    }
    impl Module for Probe {
        fn manifest(&self) -> ModuleManifest {
            let mut manifest =
                ModuleManifest::new(ModuleId::from_static("acme.probe"), "Probe", "1")
                    .with_issue_source(IssueSourceId::from_static("probe"));
            for capability in &self.capabilities {
                manifest = manifest.with_capability(capability.clone());
            }
            manifest
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.ctx) = Some(ctx.clone());
            Ok(())
        }
        fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
            vec![Arc::new(Tracker::new("probe"))]
        }
    }
    let probe = Arc::new(Probe {
        ctx: Mutex::new(None),
        capabilities: vec![Capability::network(["tracker.example"])],
    });
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![probe.clone()]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let ctx = lock(&probe.ctx).clone().unwrap();
    let cancel = CancelToken::new();
    let denied = ctx
        .http()
        .send(HttpRequest::post("https://evil.example/issues"), &cancel)
        .unwrap_err();
    assert!(denied.to_string().contains("evil.example"), "{denied}");
    assert!(
        ctx.process()
            .run(ProcessSpec::new("/bin/echo"), &cancel)
            .is_err(),
        "a module without the process capability can't run anything"
    );
    assert!(ctx.process().login_shell_path().is_err());
}

#[test]
fn the_tool_path_stands_in_for_the_login_shells() {
    struct Probe(Mutex<Option<ModuleContext>>);
    impl Module for Probe {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.probe"), "Probe", "1")
                .with_capability(Capability::process_with_login_shell_path())
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.0) = Some(ctx.clone());
            Ok(())
        }
    }
    let home = tempfile::tempdir().unwrap();
    let probe = Arc::new(Probe(Mutex::new(None)));
    let _host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_tool_path([home.path().join("bin")]),
        vec![probe.clone()],
    );
    let ctx = lock(&probe.0).clone().unwrap();
    assert_eq!(
        ctx.process().login_shell_path().unwrap(),
        [home.path().join("bin")]
    );
}

#[test]
fn the_built_in_github_module_loads_as_an_issue_source() {
    let (_home, host) = host(
        Arc::new(MemorySettings::new()),
        crate::offline_builtin_modules(),
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let github = host.issue_source("github").unwrap();
    assert_eq!(github.module_id, "bruk.github");
    assert_eq!(github.descriptor.name, "GitHub");
    assert_eq!(github.qualifiers[&WorkKind::Issue].len(), 18);
    assert!(
        github.qualifiers[&WorkKind::PullRequest]
            .iter()
            .any(|q| q.id == "review-requested")
    );
}

#[test]
fn tracker_states_and_lookups_use_the_project_and_kind() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module]);
    let project = project(1);
    let cancel = CancelToken::new();
    host.save_issue_source_settings(
        "tracker",
        &project,
        &map(json!({"board":"team","column":"Backlog"})),
    )
    .unwrap();
    let states = host
        .tracker_states("tracker", &project, WorkKind::Issue, &cancel)
        .unwrap();
    assert_eq!(
        states,
        [
            TrackerState::new("todo", "Backlog", false),
            TrackerState::new("cancelled", "Cancelled", true)
        ]
    );
    let pr_states = host
        .tracker_states("tracker", &project, WorkKind::PullRequest, &cancel)
        .unwrap();
    assert_eq!(pr_states[1], TrackerState::new("merged", "Merged", true));
    let lookup = |target| host.lookup_work("tracker", &project, target, &cancel);
    let card = lookup(WorkTarget::issue(1)).unwrap().unwrap();
    assert_eq!(card.tracker_state.as_ref(), Some(&states[1]));
    assert_eq!(card.completed_at, None);
    assert_eq!(card.labels, ["bug"]);
    assert_eq!(card.body, "Backlog");
    assert_eq!(
        lookup(WorkTarget {
            kind: WorkKind::PullRequest,
            number: 1
        })
        .unwrap(),
        Some(pull_request(1))
    );
}

#[test]
fn only_confirmed_absence_is_a_missing_item() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module]);
    let cancel = CancelToken::new();
    let lookup =
        |number| host.lookup_work("tracker", &project(1), WorkTarget::issue(number), &cancel);
    assert_eq!(lookup(2).unwrap(), None);
    assert!(matches!(
        lookup(3),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    // A wrong kind or number must never pass for a missing item.
    for number in [4, 5] {
        assert!(matches!(
            lookup(number),
            Err(HostError::Module(ModuleError::InvalidInput { .. }))
        ));
    }
    cancel.cancel();
    assert!(matches!(
        lookup(2),
        Err(HostError::Module(ModuleError::Cancelled))
    ));
}

#[test]
fn an_issue_only_source_rejects_pull_request_reads_and_writes() {
    let (_home, host) = host(
        Arc::new(MemorySettings::new()),
        crate::offline_builtin_modules(),
    );
    let target = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 7,
    };
    let cancel = CancelToken::new();
    for result in [
        host.tracker_states("itsaplan", &project(1), target.kind, &cancel)
            .map(drop),
        host.lookup_work("itsaplan", &project(1), target, &cancel)
            .map(drop),
        host.comment_on_issue("itsaplan", &project(1), target, "Done", &cancel),
        host.update_issue_labels(
            "itsaplan",
            &project(1),
            target,
            &["working".into()],
            &[],
            &cancel,
        ),
        host.set_issue_status("itsaplan", &project(1), target, "closed", &cancel),
    ] {
        assert!(
            matches!(
                &result,
                Err(HostError::Module(ModuleError::Unsupported { operation })) if operation.contains("itsaplan")
            ),
            "{result:?}"
        );
    }
}

#[test]
fn reads_and_writes_reject_out_of_range_numbers_before_calling_the_provider() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module.clone()]);
    let project = project(1);
    let cancel = CancelToken::new();
    for kind in [WorkKind::Issue, WorkKind::PullRequest] {
        for number in [ISSUE_NUMBER_LIMIT, u32::MAX] {
            let target = WorkTarget { kind, number };
            for result in [
                host.lookup_work("tracker", &project, target, &cancel)
                    .map(drop),
                host.comment_on_issue("tracker", &project, target, "Done", &cancel),
                host.update_issue_labels(
                    "tracker",
                    &project,
                    target,
                    &["working".into()],
                    &[],
                    &cancel,
                ),
                host.set_issue_status("tracker", &project, target, "closed", &cancel),
            ] {
                assert!(
                    matches!(
                        result,
                        Err(HostError::Module(ModuleError::InvalidInput { .. }))
                    ),
                    "{result:?}"
                );
            }
        }
    }
    assert!(lock(&module.tracker().seen).calls.is_empty());
}

#[test]
fn comment_receipts_survive_lost_acknowledgements_without_reposting_or_text_search() {
    let module = Arc::new(TrackerModule::new("acme.tracker", "tracker"));
    let tracker = module.tracker();
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![module]);
    let cancel = CancelToken::new();
    let target = WorkTarget::issue(1);
    let project = project(7);
    host.save_issue_source_settings("tracker", &project, &map(json!({"board":"acme/board"})))
        .unwrap();
    let id = OperationId::from_digest([8; 32]);
    let other = ModuleId::from_static("acme.previous");
    let owner = ModuleId::from_static("acme.tracker");
    let post = |module| {
        host.comment_for_module_operation(
            ("tracker", module),
            &project,
            target,
            "Done",
            id,
            &cancel,
        )
    };
    assert!(matches!(
        post(&other),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    assert!(lock(&tracker.seen).calls.is_empty());
    assert!(post(&owner).is_err());
    assert_eq!(
        host.verify_comment_for_module("tracker", &other, id, &cancel),
        None
    );
    assert!(lock(&tracker.seen).lookups.is_empty());
    assert!(
        host.verify_comment("tracker", OperationId::from_digest([9; 32]), &cancel)
            .is_none()
    );
    let receipt = host
        .verify_comment_for_module("tracker", &owner, id, &cancel)
        .unwrap();
    assert_eq!(receipt.operation_id, id);
    assert!(matches!(receipt.outcome,Verification::Completed(ref v) if v["output"]=="posted"));
    assert_eq!(host.verify_comment("tracker", id, &cancel), Some(receipt));
    cancel.cancel();
    assert!(host.verify_comment("tracker", id, &cancel).is_none());
    assert_eq!(lock(&tracker.seen).calls, ["comment issue#1: Done"]);
}
