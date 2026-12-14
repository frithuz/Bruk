//! Project-scoped tracker calls through the same host surface as the Work Queue.
use super::*;
use factory_module_api::{
    IssueSourceId,
    issues::{
        Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider, PullRequest, TrackerState, WorkKind,
        WorkTarget, standard,
    },
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_modules::IssueSourceInfo;
use serde_json::Value;
use std::{io::Write, sync::OnceLock};

#[derive(Default)]
pub(super) struct Kit(OnceLock<PathBuf>);

impl Module for Kit {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.tracker"), "Tracker", "1")
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Storage)
            .with_capability(Capability::Notifications)
            .with_issue_source(IssueSourceId::from_static("boards"))
            .with_issue_source(IssueSourceId::from_static("reviews"))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.0.set(ctx.storage().data_dir()?).unwrap();
        Ok(())
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        let data = self.0.get().unwrap();
        vec![
            Arc::new(Tracker("boards", data.join("boards"))),
            Arc::new(Tracker("reviews", data.join("reviews"))),
        ]
    }
}

struct Tracker(&'static str, PathBuf);

impl OperationVerifier for Tracker {
    fn lookup(&self, id: OperationId, _: &CancelToken) -> Result<Option<Evidence>, ModuleError> {
        // Each line is a posted comment. A missing receipt is inconclusive.
        let posts = fs::read_to_string(&self.1).unwrap_or_default();
        Ok(posts
            .lines()
            .map(|line| serde_json::from_str::<Evidence>(line).unwrap())
            .find(|e| e.operation_id == id))
    }
}

fn token(ctx: &ModuleContext, project: &IssueProject) -> Result<SecretString, ModuleError> {
    ctx.secrets()
        .get_picked(project.text_setting("token").unwrap())?
        .ok_or_else(|| ModuleError::denied("Missing token"))
}

fn final_state(kind: WorkKind) -> TrackerState {
    match kind {
        WorkKind::Issue => TrackerState::new("done", "Done", true),
        WorkKind::PullRequest => TrackerState::new("merged", "Merged", true),
    }
}

impl Tracker {
    fn board(&self, ctx: &ModuleContext, project: &IssueProject) -> Result<String, ModuleError> {
        assert_eq!(token(ctx, project)?.expose(), PICKED);
        Ok(format!(
            "{}/{}/{}",
            self.0,
            project.id,
            project.text_setting("board").unwrap()
        ))
    }

    // Report the tracker's actual destination and arguments to an in-memory sink.
    fn record(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        action: Value,
    ) -> Result<(), ModuleError> {
        let board = self.board(ctx, project)?;
        let key = action[0].as_str().unwrap();
        ctx.notifications().clear(key)?;
        ctx.notifications().notify(Notification::new(
            key,
            board,
            json!([target, action]).to_string(),
        ))
    }
}

fn item(board: &str, target: WorkTarget) -> Issue {
    let mut issue = Issue::new(target.number, board, "https://tracker.test/work")
        .with_author("alice")
        .with_author_trusted(target.kind == WorkKind::Issue)
        .with_label("ready");
    if target.kind == WorkKind::PullRequest {
        issue = issue.with_pull_request(PullRequest::new(
            "topic",
            "main",
            "a".repeat(40),
            true,
            format!("refs/pull/{}/head", target.number),
        ));
    }
    if target.number == 2 {
        issue = issue
            .with_completed_at("2026-12-05T14:49:59Z")
            .with_tracker_state(final_state(target.kind));
    } else {
        issue = issue.with_tracker_state(TrackerState::new("open", board, false));
    }
    issue
}

impl IssueSourceProvider for Tracker {
    fn comment_verifier(&self) -> Option<&dyn OperationVerifier> {
        (self.0 == "reviews").then_some(self)
    }

    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(self.0), self.0, "Tk")
            .with_trusted_authors("team members")
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        let id = match kind {
            WorkKind::Issue => standard::LABEL,
            WorkKind::PullRequest => "reviewer",
        };
        vec![IssueFilterQualifier::new(id, self.0, "Filter")]
    }

    fn settings_schema(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("tracker", self.0)
                .with_item(
                    Field::new("board", "Board", FieldKind::text())
                        .with_default(json!(project.name)),
                )
                .with_item(Field::new("token", "Token", FieldKind::secret_picker())),
        ))
    }

    fn settings_page(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        _: &CancelToken,
    ) -> Result<SettingsSchema, ModuleError> {
        let mut page = self.settings_schema(ctx, project)?;
        assert_eq!(token(ctx, project)?.expose(), PICKED);
        page.sections[0].title = format!("Connected to {} for {}", self.0, project.name);
        Ok(page)
    }

    fn validate_settings(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(if project.text_setting("board") == Some("private") {
            vec![FieldProblem::new("board", "Private board")]
        } else {
            vec![]
        })
    }

    fn test_and_sync(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let mut list = self.list_issues(ctx, project, filters, cancel)?;
        list.source_label.push_str(" checked");
        Ok(list)
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        assert_eq!(filters, [IssueFilterClause::label("ready")]);
        let board = self.board(ctx, project)?;
        let issues = [1, 2].map(|n| item(&board, WorkTarget::issue(n)));
        Ok(IssueList::new(board, issues.into()).with_server_filtered(true))
    }

    fn list_pull_requests(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        assert_eq!(filters, [IssueFilterClause::raw("reviewer", "pat", true)]);
        let board = self.board(ctx, project)?;
        let reviews = [1, 2].map(|number| {
            item(
                &board,
                WorkTarget {
                    kind: WorkKind::PullRequest,
                    number,
                },
            )
        });
        Ok(IssueList::new(board, reviews.into()).with_complete(false))
    }

    fn tracker_states(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        kind: WorkKind,
        _: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        Ok(vec![
            TrackerState::new("open", self.board(ctx, project)?, false),
            final_state(kind),
        ])
    }

    fn lookup_work(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        match target.number {
            404 => Ok(None),
            500 => Err(ModuleError::other(format!(
                "Tracker refused {}",
                token(ctx, project)?.expose()
            ))),
            408 => {
                ctx.notifications()
                    .notify(Notification::new("started", "Reading", ""))?;
                if !cancel.wait_timeout(WAIT * 2) {
                    return Err(ModuleError::other("Lookup was never cancelled"));
                }
                ctx.notifications()
                    .notify(Notification::new("cancelled", "Stopped", ""))?;
                Err(ModuleError::Cancelled)
            }
            _ => Ok(Some(item(&self.board(ctx, project)?, target))),
        }
    }

    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.record(ctx, project, target, json!(["comment", body]))
    }

    fn comment_for_operation(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.record(ctx, project, target, json!(["operation", body, id]))?;
        let receipt = posted(id);
        let mut posts = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.1)
            .unwrap();
        writeln!(&mut posts, "{}", json!(receipt)).unwrap();
        if body == "Lose reply" {
            // Exit the real SDK process after the tracker commits the write.
            std::process::exit(42);
        }
        Ok(())
    }

    fn update_labels(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.record(ctx, project, target, json!(["labels", add, remove]))
    }

    fn set_status(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        status: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.record(ctx, project, target, json!(["status", status]))
    }
}

fn posted(id: OperationId) -> Evidence {
    Evidence::new(
        id,
        Verification::Completed(json!({"output":"posted","status":"ok","exit_code":0})),
    )
}

struct Events(mpsc::Sender<Notification>);

impl NotificationSink for Events {
    fn show(&self, _: &ModuleId, event: &Notification) {
        self.0.send(event.clone()).unwrap();
    }
}

fn writes(
    host: &ModuleHost,
    web: &IssueProject,
    api: &IssueProject,
    events: &mpsc::Receiver<Notification>,
) {
    let cancel = CancelToken::new();
    let issue = WorkTarget::issue(1);
    let pr = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 1,
    };
    let id = OperationId::from_digest([0x9a; 32]);
    assert_eq!(host.verify_comment("reviews", id, &cancel), None);
    host.comment_on_issue("boards", web, issue, "Ready", &cancel)
        .unwrap();
    host.comment_for_operation("reviews", api, pr, "Approved", id, &cancel)
        .unwrap();
    assert_eq!(
        host.verify_comment("reviews", id, &cancel),
        Some(posted(id))
    );
    assert_eq!(host.verify_comment("boards", id, &cancel), None);
    host.update_issue_labels(
        "reviews",
        api,
        pr,
        &["done".into()],
        &["ready".into()],
        &cancel,
    )
    .unwrap();
    host.set_issue_status("boards", web, issue, "closed", &cancel)
        .unwrap();
    for (board, expected) in [
        ("boards/7/site", json!([issue, ["comment", "Ready"]])),
        ("reviews/8/api", json!([pr, ["operation", "Approved", id]])),
        (
            "reviews/8/api",
            json!([pr, ["labels", ["done"], ["ready"]]]),
        ),
        ("boards/7/site", json!([issue, ["status", "closed"]])),
    ] {
        let seen = events.recv_timeout(WAIT).unwrap();
        assert_eq!(seen.title, board);
        assert_eq!(serde_json::from_str::<Value>(&seen.body).unwrap(), expected);
    }
}

fn lose_reply(
    host: &ModuleHost,
    root: &Path,
    project: &IssueProject,
    events: &mpsc::Receiver<Notification>,
    changed: mpsc::Receiver<()>,
) {
    let cancel = CancelToken::new();
    let id = OperationId::from_digest([0xbe; 32]);
    let revision = host.native_packages()[0].revision;
    assert_eq!(
        host.comment_for_operation(
            "reviews",
            project,
            WorkTarget::issue(9),
            "Lose reply",
            id,
            &cancel
        ),
        Err(HostError::Module(ModuleError::Interrupted))
    );
    assert_eq!(events.recv_timeout(WAIT).unwrap().title, "reviews/8/api");
    loop {
        changed.recv_timeout(WAIT).unwrap();
        let row = &host.native_packages()[0];
        if row.running && row.revision != revision {
            break;
        }
    }
    let posts = root.join("acme.tracker/data/reviews");
    let before = fs::read_to_string(&posts).unwrap();
    assert_eq!(before.lines().count(), 2); // Approved and Lose reply
    for _ in 0..2 {
        assert_eq!(
            host.verify_comment("reviews", id, &cancel),
            Some(posted(id))
        );
    }
    assert_eq!(fs::read_to_string(posts).unwrap(), before);
    assert!(events.try_recv().is_err());
}

fn cancellation(host: &ModuleHost, project: &IssueProject, events: &mpsc::Receiver<Notification>) {
    let cancel = CancelToken::new();
    std::thread::scope(|scope| {
        let read =
            scope.spawn(|| host.lookup_work("boards", project, WorkTarget::issue(408), &cancel));
        assert_eq!(events.recv_timeout(WAIT).unwrap().dedupe_key, "started");
        cancel.cancel();
        // The peer must observe cancellation even if the host already returned.
        assert_eq!(events.recv_timeout(WAIT).unwrap().dedupe_key, "cancelled");
        assert_eq!(
            read.join().unwrap(),
            Err(HostError::Module(ModuleError::Cancelled))
        );
    });
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    sources: Vec<IssueSourceInfo>,
    issues: IssueList,
    reviews: IssueList,
    denied: HostError,
    failure: HostError,
}

fn exercise(remote: bool) -> Snapshot {
    let root = tempfile::tempdir().unwrap();
    let window = Arc::new(Window::default());
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()).with_picked_secrets(window.clone()),
        if remote {
            vec![]
        } else {
            vec![Arc::new(Kit::default())]
        },
    ));
    let changed = remote.then(|| {
        install(&host, root.path(), "issues-peer", &Kit::default());
        start_peer(&host)
    });
    let (send, events) = mpsc::channel();
    host.set_notification_sink(Some(Arc::new(Events(send))));
    let sources = host.issue_sources();
    assert_eq!(sources.len(), 2);
    let id = Kit::default().manifest().id;
    for (source, name) in sources.iter().zip(["boards", "reviews"]) {
        assert_eq!(source.module_id, id);
        assert_eq!(source.descriptor.id, name);
        assert_eq!(source.descriptor.trusted_authors_phrase(), "team members");
        for kind in [WorkKind::Issue, WorkKind::PullRequest] {
            assert_eq!(
                source.qualifiers[&kind],
                Tracker(name, PathBuf::new()).filter_qualifiers(kind)
            );
        }
    }

    let web = IssueProject::new(7, "web", "/web");
    let api = IssueProject::new(8, "api", "/api");
    let web_settings = SettingsMap::from([
        ("board".into(), json!("site")),
        ("token".into(), json!("web-key")),
    ]);
    let api_settings = SettingsMap::from([("token".into(), json!("api-key"))]);
    let invalid = SettingsMap::from([("board".into(), json!("private"))]);
    assert_eq!(
        host.save_issue_source_settings("boards", &web, &invalid),
        Err(HostError::InvalidSettings(vec![FieldProblem::new(
            "board",
            "Private board"
        )]))
    );
    host.save_issue_source_settings("boards", &web, &web_settings)
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Project(web.id),
        "issues/boards/token",
        Some("web-key"),
    )
    .unwrap();
    // Copying the reference to another project must not carry over access.
    host.save_issue_source_settings("reviews", &api, &web_settings)
        .unwrap();
    let cancel = CancelToken::new();
    let review_filter = [IssueFilterClause::raw("reviewer", "pat", true)];
    let denied = host
        .list_pull_requests("reviews", &api, &review_filter, &cancel)
        .unwrap_err();
    assert!(matches!(
        denied,
        HostError::Module(ModuleError::Denied { .. })
    ));
    assert!(window.reads.lock().unwrap().is_empty());
    host.save_issue_source_settings("reviews", &api, &api_settings)
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Project(api.id),
        "issues/reviews/token",
        Some("api-key"),
    )
    .unwrap();
    let page = host.issue_source_settings_schema("reviews", &api).unwrap();
    assert_eq!(page.sections[0].title, "Connected to reviews for api");
    assert_eq!(page.defaults()["board"], "api");
    assert_eq!(
        page.field("token").unwrap().kind,
        FieldKind::secret_picker()
    );

    let ready = [IssueFilterClause::label("ready")];
    let checked = host
        .test_and_sync_issues("boards", &web, &ready, &cancel)
        .unwrap();
    assert_eq!(checked.source_label, "boards/7/site checked");
    let issues = host.list_issues("boards", &web, &ready, &cancel).unwrap();
    let reviews = host
        .list_pull_requests("reviews", &api, &review_filter, &cancel)
        .unwrap();
    assert_eq!(
        *window.reads.lock().unwrap(),
        ["api-key", "web-key", "web-key", "api-key"]
    );
    assert!(issues.server_filtered && !reviews.complete);
    assert!(matches!(
        host.list_issues("boards", &web, &review_filter, &cancel),
        Err(HostError::Module(ModuleError::InvalidInput { .. }))
    ));
    for (source, project, kind, board, list) in [
        ("boards", &web, WorkKind::Issue, "boards/7/site", &issues),
        (
            "reviews",
            &api,
            WorkKind::PullRequest,
            "reviews/8/api",
            &reviews,
        ),
    ] {
        assert_eq!(list.source_label, board);
        let states = host.tracker_states(source, project, kind, &cancel).unwrap();
        assert_eq!(
            states,
            [TrackerState::new("open", board, false), final_state(kind)]
        );
        assert_eq!(list.issues.len(), 2);
        assert_eq!(list.issues[0].author_trusted, kind == WorkKind::Issue);
        assert!(list.issues[1].is_completed());
        assert_eq!(list.issues[1].tracker_state.as_ref(), Some(&states[1]));
        for entry in &list.issues {
            let target = WorkTarget {
                kind,
                number: entry.number,
            };
            assert_eq!(entry, &item(board, target));
            assert_eq!(
                host.lookup_work(source, project, target, &cancel)
                    .unwrap()
                    .as_ref(),
                Some(entry)
            );
        }
    }
    let lookup = |number| host.lookup_work("boards", &web, WorkTarget::issue(number), &cancel);
    assert_eq!(lookup(404), Ok(None));
    let failure = lookup(500).unwrap_err();
    assert!(
        matches!(&failure, HostError::Module(ModuleError::Other { message }) if message.starts_with("Tracker refused "))
    );
    assert_redacted(&format!("{failure:?}"));
    writes(&host, &web, &api, &events);
    if let Some(changed) = changed {
        lose_reply(&host, root.path(), &api, &events, changed);
    }
    host.set_picked_secret(
        &id,
        SettingsScope::Project(api.id),
        "issues/reviews/token",
        None,
    )
    .unwrap();
    let pr = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 1,
    };
    assert_eq!(
        host.comment_on_issue("reviews", &api, pr, "Revoked", &cancel),
        Err(denied.clone())
    );
    assert!(events.try_recv().is_err());
    cancellation(&host, &web, &events);

    if remote {
        host.set_package_enabled(&id, false).unwrap();
    } else {
        host.set_module_enabled(id.as_str(), false).unwrap();
    }
    assert!(host.issue_sources().is_empty());
    for (source, project, saved) in [
        ("boards", &web, web_settings),
        ("reviews", &api, api_settings),
    ] {
        assert!(!host.module_for_issue_source(source).unwrap().enabled);
        assert_eq!(
            host.issue_source_settings(source, project.id).unwrap(),
            saved
        );
        assert_eq!(
            host.list_issues(source, project, &ready, &cancel),
            Err(HostError::ModuleOff {
                module: "Tracker".into()
            })
        );
    }
    host.shutdown();
    Snapshot {
        sources,
        issues,
        reviews,
        denied,
        failure,
    }
}

pub(super) fn parity() {
    assert_eq!(exercise(false), exercise(true));
}
