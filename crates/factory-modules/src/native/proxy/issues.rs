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
    verification::OperationId,
};
use factory_module_protocol::Peer;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{ACTION_TIMEOUT, NativeModule, SHORT_TIMEOUT};

type Qualifiers = BTreeMap<WorkKind, Vec<IssueFilterQualifier>>;

struct Source {
    native: Arc<NativeModule>,
    descriptor: IssueSourceDescriptor,
    qualifiers: Qualifiers,
}

/// Collect constant metadata on the registration worker before the host takes
/// its publication locks. One deadline covers all sources and kinds.
pub(super) fn prepare(
    native: &Arc<NativeModule>,
    descriptors: &[IssueSourceDescriptor],
) -> Result<Vec<Arc<dyn IssueSourceProvider>>, String> {
    let start = Instant::now();
    let mut providers: Vec<Arc<dyn IssueSourceProvider>> = Vec::new();
    for descriptor in descriptors {
        providers.push(Arc::new(Source {
            native: native.clone(),
            descriptor: descriptor.clone(),
            qualifiers: read_qualifiers(native.peer(), descriptor, start)?,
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
    /// The project carries settings and display data. The scoped host context
    /// determines which credential selections the provider may resolve.
    fn request<T: DeserializeOwned>(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        method: &str,
        mut params: Value,
        cancel: Option<&CancelToken>,
    ) -> Result<T, ModuleError> {
        params["id"] = json!(self.descriptor.id);
        params["project"] = serde_json::to_value(project)
            .map_err(|_| ModuleError::invalid_input("Cannot encode the issue project"))?;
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

impl IssueSourceProvider for Source {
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
        self.request(
            ctx,
            project,
            "issues.comment_for_operation",
            json!({"target": target, "body": body, "operation_id": id}),
            Some(cancel),
        )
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
