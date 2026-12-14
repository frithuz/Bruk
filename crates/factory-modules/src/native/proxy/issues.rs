//! Remote issue sources use the same project settings, intake and write paths
//! as built-ins. Only the provider calls cross the connection.

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    issues::{
        Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider, TrackerState, WorkKind, WorkTarget,
    },
    settings::{FieldProblem, SettingsSchema},
    verification::{Evidence, OperationId, OperationVerifier},
};
use factory_module_protocol::{Peer, Registration};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{ACTION_TIMEOUT, NativeModule, SHORT_TIMEOUT, execution_error, module_error, verify};

type Qualifiers = BTreeMap<WorkKind, Vec<IssueFilterQualifier>>;

struct Source {
    native: Arc<NativeModule>,
    descriptor: IssueSourceDescriptor,
    qualifiers: Qualifiers,
    verifies: bool,
}

/// Collect constant metadata on the registration worker before the host takes
/// its publication locks. One deadline covers all sources and kinds.
pub(super) fn prepare(
    native: &Arc<NativeModule>,
    registration: &Registration,
) -> Result<Vec<Arc<dyn IssueSourceProvider>>, String> {
    let start = Instant::now();
    let mut providers: Vec<Arc<dyn IssueSourceProvider>> = Vec::new();
    for descriptor in &registration.issue_sources {
        providers.push(Arc::new(Source {
            native: native.clone(),
            descriptor: descriptor.clone(),
            qualifiers: read_qualifiers(native.peer(), descriptor, start)?,
            verifies: registration.comment_verifiers.contains(&descriptor.id),
        }));
    }
    Ok(providers)
}

fn read_qualifiers(
    peer: &Peer,
    descriptor: &IssueSourceDescriptor,
    start: Instant,
) -> Result<Qualifiers, String> {
    let mut qualifiers = BTreeMap::new();
    let cancel = CancelToken::new();
    for &kind in &descriptor.work_kinds {
        let list = peer
            .request(
                "issues.filter_qualifiers",
                json!({"id": descriptor.id, "kind": kind}),
                &cancel,
                SHORT_TIMEOUT.saturating_sub(start.elapsed()),
            )
            .map_err(|err| format!("Could not read filters for `{}`: {err}", descriptor.id))?;
        qualifiers.insert(kind, list);
    }
    Ok(qualifiers)
}

impl Source {
    fn params(&self, project: &IssueProject, mut params: Value) -> Result<Value, ModuleError> {
        params["id"] = json!(self.descriptor.id);
        params["project"] = serde_json::to_value(project)
            .map_err(|_| ModuleError::invalid_input("Cannot encode the issue project"))?;
        Ok(params)
    }

    /// The project carries settings and display data. The scoped host context
    /// determines which credential selections the provider may resolve.
    fn request<T: DeserializeOwned>(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        method: &str,
        params: Value,
        cancel: Option<&CancelToken>,
    ) -> Result<T, ModuleError> {
        let params = self.params(project, params)?;
        match cancel {
            Some(cancel) => self
                .native
                .scoped_request(ctx, method, params, cancel, ACTION_TIMEOUT),
            None => {
                self.native
                    .scoped_request(ctx, method, params, &CancelToken::new(), SHORT_TIMEOUT)
            }
        }
    }
}

impl OperationVerifier for Source {
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        verify(
            self.native.peer(),
            "issues.verify",
            self.descriptor.id.as_str(),
            id,
            &[],
            cancel,
        )
    }
}

fn post_comment(peer: &Peer, params: Value, cancel: &CancelToken) -> Result<(), ModuleError> {
    peer.request(
        "issues.comment_for_operation",
        params,
        cancel,
        ACTION_TIMEOUT,
    )
    .map_err(execution_error)
}

impl IssueSourceProvider for Source {
    fn comment_verifier(&self) -> Option<&dyn OperationVerifier> {
        self.verifies.then_some(self)
    }

    fn descriptor(&self) -> IssueSourceDescriptor {
        self.descriptor.clone()
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        self.qualifiers.get(&kind).cloned().unwrap_or_default()
    }

    fn settings_schema(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        self.request(ctx, project, "issues.settings_schema", json!({}), None)
    }

    fn settings_page(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        cancel: &CancelToken,
    ) -> Result<SettingsSchema, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.settings_page",
            json!({}),
            Some(cancel),
        )
    }

    fn validate_settings(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        self.request(ctx, project, "issues.validate_settings", json!({}), None)
    }

    fn test_and_sync(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.test_and_sync",
            json!({"filters": filters}),
            Some(cancel),
        )
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.list_issues",
            json!({"filters": filters}),
            Some(cancel),
        )
    }

    fn list_pull_requests(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.list_pull_requests",
            json!({"filters": filters}),
            Some(cancel),
        )
    }

    fn tracker_states(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        kind: WorkKind,
        cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.tracker_states",
            json!({"kind": kind}),
            Some(cancel),
        )
    }

    fn lookup_work(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        self.request(
            ctx,
            project,
            "issues.lookup_work",
            json!({"target": target}),
            Some(cancel),
        )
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
        let mut params = self.params(
            project,
            json!({"target": target, "body": body, "operation_id": id}),
        )?;
        let _scope = self
            .native
            .bind_context(ctx, &mut params, cancel)
            .map_err(module_error)?;
        post_comment(self.native.peer(), params, cancel)
    }

    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.request(
            ctx,
            project,
            "issues.comment_on_issue",
            json!({"target": target, "body": body}),
            Some(cancel),
        )
    }

    fn update_labels(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.request(
            ctx,
            project,
            "issues.update_labels",
            json!({"target": target, "add": add, "remove": remove}),
            Some(cancel),
        )
    }

    fn set_status(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.request(
            ctx,
            project,
            "issues.set_status",
            json!({"target": target, "status": status}),
            Some(cancel),
        )
    }
}

#[cfg(test)]
#[test]
fn a_durable_comment_needs_a_null_acknowledgement_or_a_typed_error() {
    let (read, write) = std::io::pipe().unwrap();
    let peer = Peer::start(read, write, |_, method, params, _| {
        assert_eq!(method, "issues.comment_for_operation");
        if params["refuse"] == true {
            return Err(factory_module_protocol::RpcError::typed(
                &ModuleError::denied("closed"),
            ));
        }
        Ok(params["reply"].clone())
    });
    let send = |params| post_comment(&peer, params, &CancelToken::new());
    assert_eq!(send(json!({"reply": null})), Ok(()));
    assert_eq!(
        send(json!({"refuse":true})),
        Err(ModuleError::denied("closed"))
    );
    for reply in [json!(true), json!([]), json!({}), json!("private text")] {
        assert_eq!(send(json!({"reply":reply})), Err(ModuleError::Interrupted));
    }
    peer.close();
}

#[cfg(test)]
#[test]
fn a_failed_kind_rejects_the_source_without_exposing_the_reply() {
    use factory_module_api::IssueSourceId;
    use factory_module_protocol::RpcError;

    let source = IssueSourceDescriptor::new(IssueSourceId::from_static("boards"), "Boards", "B")
        .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest]);
    for result in [
        Ok(json!([{"id": "sensitive-value"}])),
        Err(RpcError::new(-32603, "sensitive-value")),
        Err(RpcError::typed(&ModuleError::other("sensitive-value"))),
    ] {
        let (read, write) = std::io::pipe().unwrap();
        let peer = Peer::start(read, write, move |_, method, params, _| {
            if method == "issues.filter_qualifiers"
                && params == json!({"id": "boards", "kind": "pull_request"})
            {
                result.clone()
            } else {
                Ok(json!([]))
            }
        });
        let error = read_qualifiers(&peer, &source, Instant::now()).unwrap_err();
        peer.close();
        assert!(error.contains("boards"));
        assert!(!error.contains("sensitive-value"));
    }
}
