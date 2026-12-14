use factory_module_api::{
    issues::{
        ISSUE_NUMBER_LIMIT, Issue, IssueFilterClause, IssueFilterQualifier, IssueList,
        IssueProject, IssueSourceDescriptor, PullRequest, TrackerState, WorkKind, WorkTarget,
    },
    settings::{FieldProblem, SettingsSection},
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};

use super::*;

pub(super) struct Trackers(pub(super) mpsc::Sender<CancelToken>);

impl Module for Trackers {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.trackers"), "Trackers", "1")
            .with_issue_source(IssueSourceId::from_static("alpha"))
            .with_issue_source(IssueSourceId::from_static("beta"))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![
            Arc::new(Source("beta", self.0.clone())),
            Arc::new(Source("alpha", self.0.clone())),
        ]
    }
}

struct Source(&'static str, mpsc::Sender<CancelToken>);

const TARGET: WorkTarget = WorkTarget {
    kind: WorkKind::PullRequest,
    number: 7,
};

fn pull_request() -> Issue {
    Issue::new(7, "Fix", "https://example.test/7")
        .with_pull_request(PullRequest::new(
            "fix",
            "main",
            "abc",
            false,
            "refs/pull/7/head",
        ))
        .with_completed_at("2026-12-01T12:00:00Z")
}

impl OperationVerifier for Source {
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        assert_eq!(self.0, "beta");
        self.1.send(cancel.clone()).unwrap();
        if id == OperationId::from_digest([1; 32]) {
            cancel.wait_timeout(WAIT);
            return Err(ModuleError::Cancelled);
        }
        let outcome =
            Verification::Completed(json!({"output":"posted","exit_code":0,"status":"completed"}));
        Ok(Some(Evidence::new(id, outcome)))
    }
}

impl IssueSourceProvider for Source {
    fn comment_verifier(&self) -> Option<&dyn OperationVerifier> {
        (self.0 == "beta").then_some(self)
    }

    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(self.0), self.0, "T")
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        vec![IssueFilterQualifier::new("team", self.0, kind.as_str())]
    }

    fn settings_schema(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(SettingsSection::new(self.0, &project.name)))
    }

    fn settings_page(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        _: &CancelToken,
    ) -> Result<SettingsSchema, ModuleError> {
        ctx.secrets()
            .get_picked(project.text_setting("token").unwrap())?;
        self.settings_schema(ctx, project)
    }

    fn validate_settings(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(vec![FieldProblem::new("token", "is missing")])
    }

    fn test_and_sync(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        Err(ModuleError::other("sync failed"))
    }

    fn list_issues(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
        _: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        if project.id == 2 {
            self.1.send(cancel.clone()).unwrap();
            cancel.wait_timeout(WAIT);
            return Err(ModuleError::Cancelled);
        }
        Ok(IssueList::new(self.0, vec![]))
    }

    fn list_pull_requests(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        assert_eq!(filters, &[IssueFilterClause::raw("team", "billing", true)]);
        Ok(
            IssueList::new(project.text_setting("repo").unwrap(), vec![pull_request()])
                .with_complete(false)
                .with_server_filtered(true),
        )
    }

    fn tracker_states(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        kind: WorkKind,
        _: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        Ok(vec![TrackerState::new("merged", kind.as_str(), true)])
    }

    fn lookup_work(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        _: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        Ok((target == TARGET).then(pull_request))
    }

    fn comment_on_issue(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        body: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        assert_eq!((target, body), (WorkTarget::issue(7), "plain"));
        Ok(())
    }

    fn comment_for_operation(
        &self,
        _: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        assert_eq!(
            (self.0, project.id, target, body),
            ("beta", 1, TARGET, "tracked")
        );
        assert_eq!(id, OperationId::from_digest([9; 32]));
        Ok(())
    }

    fn update_labels(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        assert_eq!(target, TARGET);
        assert_eq!(add, ["done"]);
        assert_eq!(remove, ["wip"]);
        Ok(())
    }

    fn set_status(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        status: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        assert_eq!((target, status), (TARGET, "merged"));
        Ok(())
    }
}

fn trackers() -> (Peer, mpsc::Receiver<CancelToken>) {
    let (tx, rx) = mpsc::channel();
    let peer = connect_module(Trackers(tx), |_, method, params, _| {
        assert_eq!(method, "host.secrets.get_picked");
        assert_eq!(params, json!({"reference":"selection","context":42}));
        Err(RpcError::typed(&ModuleError::denied("unavailable")))
    });
    (peer, rx)
}

#[test]
fn routes_projects_and_both_work_kinds_by_registered_id() {
    let (host, _) = trackers();
    let call = |method, params| host.call(method, params, &CancelToken::new(), WAIT);
    let project = IssueProject::new(1, "Shop", "/shop").with_settings(SettingsMap::from([
        ("repo".into(), json!("shop/api")),
        ("token".into(), json!("selection")),
    ]));
    let base = json!({"id":"beta","project":project});
    assert_eq!(
        call(
            "issues.filter_qualifiers",
            json!({"id":"alpha","kind":"pull_request"})
        ),
        Ok(json!([IssueFilterQualifier::new(
            "team",
            "alpha",
            "pull_request"
        )]))
    );
    assert_eq!(
        call("issues.settings_schema", base.clone()),
        Ok(json!(
            SettingsSchema::new().with_section(SettingsSection::new("beta", "Shop"))
        ))
    );
    assert_eq!(
        call("issues.validate_settings", base.clone()),
        Ok(json!([FieldProblem::new("token", "is missing")]))
    );
    let mut page = base.clone();
    page["pick_context"] = json!(42);
    assert_eq!(
        call("issues.settings_page", page),
        Err(RpcError::typed(&ModuleError::denied("unavailable")))
    );
    let mut list = base.clone();
    list["filters"] = json!([{"qualifier":"team","value":"billing","negated":true}]);
    assert_eq!(
        call("issues.test_and_sync", list.clone()),
        Err(RpcError::typed(&ModuleError::other("sync failed")))
    );
    assert_eq!(
        call("issues.list_issues", list.clone()),
        Ok(json!(IssueList::new("beta", vec![])))
    );
    assert_eq!(
        call("issues.list_pull_requests", list),
        Ok(json!(
            IssueList::new("shop/api", vec![pull_request()])
                .with_complete(false)
                .with_server_filtered(true)
        ))
    );
    let mut states = base;
    states["kind"] = json!("pull_request");
    assert_eq!(
        call("issues.tracker_states", states),
        Ok(json!([TrackerState::new("merged", "pull_request", true)]))
    );
}

#[test]
fn reads_and_writes_preserve_work_target_and_operation_id() {
    let (host, _) = trackers();
    let call = |method, mut params: Value| {
        params["project"] = json!(IssueProject::new(1, "Shop", "/shop"));
        params["id"] = json!("beta");
        host.call(method, params, &CancelToken::new(), WAIT)
    };
    let issue = WorkTarget::issue(7);
    assert_eq!(
        call("issues.lookup_work", json!({"target":issue})),
        Ok(Value::Null)
    );
    assert_eq!(
        call("issues.lookup_work", json!({"target":TARGET})),
        Ok(json!(pull_request()))
    );
    assert_eq!(
        call(
            "issues.comment_on_issue",
            json!({"target":issue,"body":"plain"})
        ),
        Ok(Value::Null)
    );
    assert_eq!(
        call(
            "issues.comment_for_operation",
            json!({"target":TARGET,"body":"tracked","operation_id": OperationId::from_digest([9;32])})
        ),
        Ok(Value::Null)
    );
    assert_eq!(
        call(
            "issues.update_labels",
            json!({"target":TARGET,"add":["done"],"remove":["wip"]})
        ),
        Ok(Value::Null)
    );
    assert_eq!(
        call(
            "issues.set_status",
            json!({"target":TARGET,"status":"merged"})
        ),
        Ok(Value::Null)
    );
}

#[test]
fn rejects_unknown_sources_and_malformed_calls_before_dispatch() {
    let (host, _) = trackers();
    let project = IssueProject::new(1, "Shop", "/shop");
    for (method, mut params) in [
        ("issues.settings_schema", json!({"id":"missing"})),
        ("issues.filter_qualifiers", json!({"kind":"story"})),
        (
            "issues.settings_schema",
            json!({"project":[1,"Shop","/shop"]}),
        ),
        ("issues.list_issues", json!({})),
        (
            "issues.list_issues",
            json!({"filters":[["team","billing",true]]}),
        ),
        ("issues.lookup_work", json!({"target":["issue",7]})),
        (
            "issues.lookup_work",
            json!({"target":WorkTarget::issue(ISSUE_NUMBER_LIMIT)}),
        ),
        (
            "issues.comment_for_operation",
            json!({"target":TARGET,"body":"tracked","operation_id":[9]}),
        ),
        ("issues.comment_on_issue", json!({"target":TARGET})),
        (
            "issues.update_labels",
            json!({"target":TARGET,"add":["done"],"remove":[0]}),
        ),
        ("issues.set_status", json!({"target":TARGET,"status":false})),
    ] {
        let args = params.as_object_mut().unwrap();
        args.entry("project").or_insert(json!(project));
        args.entry("id").or_insert(json!("alpha"));
        assert_eq!(
            host.call(method, params, &CancelToken::new(), WAIT),
            Err(RpcError::invalid()),
            "{method}"
        );
    }
    assert_eq!(
        host.call("issues.unknown", json!({}), &CancelToken::new(), WAIT),
        Err(RpcError::unknown())
    );
}

#[test]
fn list_cancellation_reaches_the_active_source() {
    let (host, tokens) = trackers();
    let stop = CancelToken::new();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let args =
                json!({"id":"alpha","project":IssueProject::new(2,"Docs","/docs"),"filters":[]});
            host.call("issues.list_issues", args, &stop, WAIT)
        });
        let token = tokens.recv_timeout(WAIT).unwrap();
        stop.cancel();
        assert_eq!(waiting.join().unwrap(), Err(RpcError::cancelled()));
        assert!(token.wait_timeout(WAIT));
    });
}
