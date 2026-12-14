use factory_module_api::{
    CancelToken, ModuleContext,
    issues::{ISSUE_NUMBER_LIMIT, IssueFilterClause, IssueProject, WorkTarget},
    verification::OperationId,
};
use factory_module_protocol::RpcError;
use serde::Deserialize;
use serde_json::Value;

use super::{Handlers, Reply, object, reply};

impl Handlers {
    pub(super) fn dispatch_issues(
        &self,
        ctx: &ModuleContext,
        method: &str,
        params: &Value,
        cancel: &CancelToken,
    ) -> Reply {
        if self.sources.is_empty() {
            return Err(RpcError::unknown());
        }
        let text = |key: &str| params[key].as_str().ok_or_else(RpcError::invalid);
        let source = || self.sources.get(text("id")?).ok_or_else(RpcError::invalid);
        let project = || object::<IssueProject>(&params["project"]);
        let kind = || text("kind")?.parse().map_err(|_| RpcError::invalid());
        let filters = || {
            params["filters"]
                .as_array()
                .ok_or_else(RpcError::invalid)?
                .iter()
                .map(object::<IssueFilterClause>)
                .collect::<Result<Vec<_>, _>>()
        };
        let target = || {
            let value = &params["target"];
            let target = object::<WorkTarget>(value)?;
            if !value["kind"].is_string() || target.number >= ISSUE_NUMBER_LIMIT {
                return Err(RpcError::invalid());
            }
            Ok(target)
        };
        let labels =
            |key: &str| Vec::<String>::deserialize(&params[key]).map_err(|_| RpcError::invalid());
        match method {
            "issues.filter_qualifiers" => reply(Ok(source()?.filter_qualifiers(kind()?))),
            "issues.settings_schema" => reply(source()?.settings_schema(ctx, &project()?)),
            "issues.settings_page" => reply(source()?.settings_page(ctx, &project()?, cancel)),
            "issues.validate_settings" => reply(source()?.validate_settings(ctx, &project()?)),
            "issues.test_and_sync" => {
                reply(source()?.test_and_sync(ctx, &project()?, &filters()?, cancel))
            }
            "issues.list_issues" => {
                reply(source()?.list_issues(ctx, &project()?, &filters()?, cancel))
            }
            "issues.list_pull_requests" => {
                reply(source()?.list_pull_requests(ctx, &project()?, &filters()?, cancel))
            }
            "issues.tracker_states" => {
                reply(source()?.tracker_states(ctx, &project()?, kind()?, cancel))
            }
            "issues.lookup_work" => {
                reply(source()?.lookup_work(ctx, &project()?, target()?, cancel))
            }
            "issues.comment_on_issue" => reply(source()?.comment_on_issue(
                ctx,
                &project()?,
                target()?,
                text("body")?,
                cancel,
            )),
            "issues.comment_for_operation" => reply(
                source()?.comment_for_operation(
                    ctx,
                    &project()?,
                    target()?,
                    text("body")?,
                    OperationId::deserialize(&params["operation_id"])
                        .map_err(|_| RpcError::invalid())?,
                    cancel,
                ),
            ),
            "issues.update_labels" => reply(source()?.update_labels(
                ctx,
                &project()?,
                target()?,
                &labels("add")?,
                &labels("remove")?,
                cancel,
            )),
            "issues.set_status" => {
                reply(source()?.set_status(ctx, &project()?, target()?, text("status")?, cancel))
            }
            _ => Err(RpcError::unknown()),
        }
    }
}
