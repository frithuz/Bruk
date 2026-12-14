//! Issue sources (`issues.backend`): the issue trackers modules contribute, each project's
//! settings for them, and the calls the Work Queue and workflow steps make into them.
//!
//! A source's settings are the module's, stored per project (`SettingsScope::Project`) in
//! `module_settings`, so a module with two sources shares one map per project between them. Every
//! call gets the project's stored values with the schema's defaults filled in
//! ([`IssueProject::settings`]), runs while the module counts as busy (so it can't be turned off
//! under a sync), and has the secrets the module read removed from its errors.

use std::{collections::BTreeMap, sync::Arc};

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleError, ModuleId,
    issues::{
        ISSUE_NUMBER_LIMIT, Issue, IssueFilterClause, IssueFilterQualifier, IssueList,
        IssueProject, IssueSourceDescriptor, IssueSourceProvider, TrackerState, WorkKind,
        WorkTarget,
    },
    services::SettingsScope,
    settings::{SettingsMap, SettingsSchema},
    verification::{Evidence, OperationId},
};

use crate::{
    HostError, ModuleHost,
    host::{Busy, ModuleActivity},
};

/// An issue source a module that is on contributes, as Project Settings lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueSourceInfo {
    pub module_id: ModuleId,
    /// The name of the module it comes from, for its badge.
    pub module_name: String,
    pub descriptor: IssueSourceDescriptor,
    /// The filter qualifiers the source supports, in the order the intake editors offer them.
    pub qualifiers: BTreeMap<WorkKind, Vec<IssueFilterQualifier>>,
}

impl IssueSourceInfo {
    /// Read the same metadata at startup and when the host loads the provider.
    pub fn read(
        module_id: &ModuleId,
        module_name: &str,
        provider: &dyn IssueSourceProvider,
    ) -> Self {
        let descriptor = provider.descriptor();
        let qualifiers = descriptor
            .work_kinds
            .iter()
            .map(|&kind| (kind, provider.filter_qualifiers(kind)))
            .collect();
        Self {
            module_id: module_id.clone(),
            module_name: module_name.to_owned(),
            descriptor,
            qualifiers,
        }
    }
}

/// An issue source of a loaded module that is on.
#[derive(Clone)]
pub(crate) struct LoadedIssueSource {
    /// Asked for once, when the module was turned on.
    pub(crate) info: Arc<IssueSourceInfo>,
    pub(crate) provider: Arc<dyn IssueSourceProvider>,
    pub(crate) ctx: crate::host::HostContext,
    pub(crate) activity: Arc<ModuleActivity>,
}

/// A source ready for one call: the project with its settings, and the module held busy.
struct Prepared {
    source: LoadedIssueSource,
    project: IssueProject,
    _busy: Busy,
}

impl ModuleHost {
    /// The issue sources of the modules that are on, in load order.
    pub fn issue_sources(&self) -> Vec<IssueSourceInfo> {
        let sources = self.issue_sources_ref();
        let mut infos: Vec<IssueSourceInfo> = Vec::new();
        for manifest in self.modules() {
            for id in &manifest.contributions.issue_sources {
                if let Some(source) = sources.get(id)
                    && source.info.module_id == manifest.id
                {
                    infos.push(source.info.as_ref().clone());
                }
            }
        }
        infos
    }

    /// The issue source `source`, while its module is on.
    pub fn issue_source(&self, source: &str) -> Option<IssueSourceInfo> {
        self.issue_sources_ref()
            .get(source)
            .map(|source| source.info.as_ref().clone())
    }

    /// The module whose manifest lists the issue source `source`, on or off.
    pub fn module_for_issue_source(&self, source: &str) -> Option<crate::ModuleInfo> {
        let module = self.module_of_issue_source(source).ok()?;
        self.module_info(module.as_str())
    }

    /// The source, with the module held busy until the result is dropped.
    fn loaded_issue_source(
        &self,
        source: &str,
        project: Option<u64>,
    ) -> Result<(LoadedIssueSource, Busy), HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        if let Some(loaded) = self.issue_sources_ref().get(source) {
            // Counted while the module is known to be on, so turning it off sees it.
            let busy = Busy::new(&loaded.activity);
            let mut source = loaded.clone();
            source.ctx = source.ctx.for_project(project);
            return Ok((source, busy));
        }
        match self.modules().into_iter().find(|manifest| {
            manifest
                .contributions
                .issue_sources
                .iter()
                .any(|id| id.as_str() == source)
        }) {
            Some(manifest) => Err(HostError::ModuleOff {
                module: manifest.name,
            }),
            None => Err(HostError::UnknownIssueSource(source.to_owned())),
        }
    }

    /// The source's settings schema for `project`, from the values stored for it.
    fn issue_source_schema(
        &self,
        source: &LoadedIssueSource,
        project: &IssueProject,
    ) -> Result<SettingsSchema, HostError> {
        let schema = self.call("describing its issue source's settings", || {
            source.provider.settings_schema(&source.ctx, project)
        })?;
        Self::checked_schema(source, schema)
    }

    /// `schema`, from `source`, once [`SettingsSchema::validate`] passes.
    fn checked_schema(
        source: &LoadedIssueSource,
        schema: SettingsSchema,
    ) -> Result<SettingsSchema, HostError> {
        schema.validate().map_err(|err| {
            HostError::Module(ModuleError::invalid_input(format!(
                "the settings of the issue source `{}` are malformed: {err}",
                source.info.descriptor.id
            )))
        })?;
        Ok(schema)
    }

    fn prepare(
        &self,
        source: &str,
        project: &IssueProject,
        owner: Option<&ModuleId>,
    ) -> Result<Prepared, HostError> {
        let (loaded, busy) = self.loaded_issue_source(source, Some(project.id))?;
        if owner.is_some_and(|module| module != &loaded.info.module_id) {
            return Err(HostError::Module(ModuleError::denied(
                "The module providing this issue source changed before dispatch.",
            )));
        }
        let stored = self.stored_issue_settings(&loaded.info.module_id, project.id)?;
        let with_stored = project.clone().with_settings(stored.clone());
        let schema = self.issue_source_schema(&loaded, &with_stored)?;
        Ok(Prepared {
            project: project.clone().with_settings(schema.resolve(&stored)),
            source: loaded,
            _busy: busy,
        })
    }

    fn stored_issue_settings(
        &self,
        module: &ModuleId,
        project_id: u64,
    ) -> Result<SettingsMap, HostError> {
        Ok(self
            .shared
            .settings
            .load(module, SettingsScope::Project(project_id))?)
    }

    /// The settings page of `source` for `project`, as people see it
    /// ([`IssueSourceProvider::settings_page`], which may reach the tracker), drawn from the values
    /// stored for it (`project.settings` is ignored), checked with [`SettingsSchema::validate`].
    /// Blocks; call it from a worker thread.
    pub fn issue_source_settings_schema(
        &self,
        source: &str,
        project: &IssueProject,
    ) -> Result<SettingsSchema, HostError> {
        let (loaded, _busy) = self.loaded_issue_source(source, Some(project.id))?;
        let stored = self.stored_issue_settings(&loaded.info.module_id, project.id)?;
        let project = project.clone().with_settings(stored);
        let schema = self.call("drawing its issue source's settings page", || {
            loaded
                .provider
                .settings_page(&loaded.ctx, &project, &CancelToken::new())
        })?;
        Self::checked_schema(&loaded, schema)
    }

    /// What is stored for `source`'s module for project `project_id` (defaults not filled in).
    /// Readable while the module is off.
    pub fn issue_source_settings(
        &self,
        source: &str,
        project_id: u64,
    ) -> Result<SettingsMap, HostError> {
        let module = self.module_of_issue_source(source)?;
        self.stored_issue_settings(&module, project_id)
    }

    fn module_of_issue_source(&self, source: &str) -> Result<ModuleId, HostError> {
        if let Some(info) = self.issue_source(source) {
            return Ok(info.module_id);
        }
        self.modules()
            .into_iter()
            .find(|manifest| {
                manifest
                    .contributions
                    .issue_sources
                    .iter()
                    .any(|id| id.as_str() == source)
            })
            .map(|manifest| manifest.id)
            .ok_or_else(|| HostError::UnknownIssueSource(source.to_owned()))
    }

    /// Saves what people entered on `source`'s settings page for `project`. Only the page's own
    /// fields are kept; every value has to fit its field and then pass the source's own
    /// [`IssueSourceProvider::validate_settings`]. Whatever else the module keeps for the project
    /// stays as it is.
    pub fn save_issue_source_settings(
        &self,
        source: &str,
        project: &IssueProject,
        values: &SettingsMap,
    ) -> Result<(), HostError> {
        let (loaded, _busy) = self.loaded_issue_source(source, Some(project.id))?;
        let mut stored = self.stored_issue_settings(&loaded.info.module_id, project.id)?;
        let schema =
            self.issue_source_schema(&loaded, &project.clone().with_settings(stored.clone()))?;
        let own: SettingsMap = values
            .iter()
            .filter(|(id, _)| schema.field(id).is_some())
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let mut problems = schema.check_values(&own);
        if problems.is_empty() {
            let checking = project.clone().with_settings(schema.resolve(&own));
            problems = self.call("checking its issue source's settings", || {
                loaded.provider.validate_settings(&loaded.ctx, &checking)
            })?;
            problems = self.shared.redactors.redact_value(problems);
        }
        if !problems.is_empty() {
            return Err(HostError::InvalidSettings(problems));
        }
        stored.retain(|id, _| schema.field(id).is_none());
        stored.extend(own);
        Ok(self.shared.settings.save(
            &loaded.info.module_id,
            SettingsScope::Project(project.id),
            &stored,
        )?)
    }

    /// Stores `values` as `source`'s settings for project `project_id` when nothing is stored for
    /// it yet, as when Bruk moves settings it kept itself to the module, and says whether it did.
    /// Works while the module is off.
    pub fn seed_issue_source_settings(
        &self,
        source: &str,
        project_id: u64,
        values: &SettingsMap,
    ) -> Result<bool, HostError> {
        let module = self.module_of_issue_source(source)?;
        if !self.stored_issue_settings(&module, project_id)?.is_empty() {
            return Ok(false);
        }
        self.shared
            .settings
            .save(&module, SettingsScope::Project(project_id), values)?;
        Ok(true)
    }

    /// Never broaden a query by silently omitting a filter for a different work kind.
    fn prepare_list(
        &self,
        source: &str,
        project: &IssueProject,
        kind: WorkKind,
        filters: &[IssueFilterClause],
    ) -> Result<Prepared, HostError> {
        let prepared = self.prepare(source, project, None)?;
        let work = match kind {
            WorkKind::Issue => "issues",
            WorkKind::PullRequest => "pull requests",
        };
        let Some(qualifiers) = prepared.source.info.qualifiers.get(&kind) else {
            return Err(HostError::Module(ModuleError::unsupported(format!(
                "listing {work} from `{source}`"
            ))));
        };
        if let Some(unknown) = filters
            .iter()
            .find(|clause| !qualifiers.iter().any(|q| q.id == clause.qualifier))
        {
            return Err(HostError::Module(ModuleError::invalid_input(format!(
                "source `{source}` doesn't support the `{}` filter for {work}",
                unknown.qualifier
            ))));
        }
        Ok(prepared)
    }

    /// Keep only work that can be addressed in the requested number space.
    fn usable(source: &str, kind: WorkKind, mut list: IssueList) -> IssueList {
        let before = list.issues.len();
        list.issues
            .retain(|item| item.number < ISSUE_NUMBER_LIMIT && item.work_kind() == kind);
        if list.issues.len() < before {
            log::warn!(
                target: "bruk::modules",
                "issue_source={source} kind={} items_dropped={} reason=invalid_number_or_kind",
                kind.as_str(),
                before - list.issues.len()
            );
        }
        list
    }

    /// *Test & Sync*: checks `project`'s settings for `source` reach the tracker, and lists the
    /// open issues that pass `filters`. Blocks; call it from a worker thread.
    pub fn test_and_sync_issues(
        &self,
        source: &str,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, HostError> {
        let prepared = self.prepare_list(source, project, WorkKind::Issue, filters)?;
        let list = self.call("testing its issue source", || {
            prepared.source.provider.test_and_sync(
                &prepared.source.ctx,
                &prepared.project,
                filters,
                cancel,
            )
        })?;
        Ok(Self::usable(source, WorkKind::Issue, list))
    }

    /// The open issues of `project` in `source` that pass `filters`, for the Work Queue. Blocks.
    pub fn list_issues(
        &self,
        source: &str,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, HostError> {
        let prepared = self.prepare_list(source, project, WorkKind::Issue, filters)?;
        let list = self.call("listing issues", || {
            prepared.source.provider.list_issues(
                &prepared.source.ctx,
                &prepared.project,
                filters,
                cancel,
            )
        })?;
        Ok(Self::usable(source, WorkKind::Issue, list))
    }

    /// The open pull requests of `project` in `source` that pass `filters`, for the Work Queue. Blocks.
    pub fn list_pull_requests(
        &self,
        source: &str,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, HostError> {
        let prepared = self.prepare_list(source, project, WorkKind::PullRequest, filters)?;
        let list = self.call("listing pull requests", || {
            prepared.source.provider.list_pull_requests(
                &prepared.source.ctx,
                &prepared.project,
                filters,
                cancel,
            )
        })?;
        Ok(Self::usable(source, WorkKind::PullRequest, list))
    }

    fn prepare_target(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        owner: Option<&ModuleId>,
    ) -> Result<Prepared, HostError> {
        if target.number >= ISSUE_NUMBER_LIMIT {
            return Err(HostError::Module(ModuleError::invalid_input(format!(
                "work number {} must be below {ISSUE_NUMBER_LIMIT}",
                target.number
            ))));
        }
        let prepared = self.prepare(source, project, owner)?;
        if !prepared.source.info.descriptor.supports(target.kind) {
            let kind = match target.kind {
                WorkKind::Issue => "issue",
                WorkKind::PullRequest => "pull request",
            };
            return Err(HostError::Module(ModuleError::unsupported(format!(
                "addressing {kind} #{} in `{source}`",
                target.number
            ))));
        }
        Ok(prepared)
    }

    /// All states in this project's tracker for the requested kind. Blocks.
    pub fn tracker_states(
        &self,
        source: &str,
        project: &IssueProject,
        kind: WorkKind,
        cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, HostError> {
        let prepared = self.prepare_list(source, project, kind, &[])?;
        let states = self.call("listing tracker states", || {
            prepared.source.provider.tracker_states(
                &prepared.source.ctx,
                &prepared.project,
                kind,
                cancel,
            )
        })?;
        let mut ids = std::collections::HashSet::new();
        for state in &states {
            if state.id.trim().is_empty() || state.name.trim().is_empty() || !ids.insert(&state.id)
            {
                return Err(HostError::Module(ModuleError::invalid_input(format!(
                    "source `{source}` returned blank or duplicate tracker states"
                ))));
            }
        }
        Ok(states)
    }

    /// Reads an item outside list filters. Only a confirmed absence is `Ok(None)`. Blocks.
    pub fn lookup_work(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, HostError> {
        let prepared = self.prepare_target(source, project, target, None)?;
        let item = self.call("looking up work", || {
            prepared.source.provider.lookup_work(
                &prepared.source.ctx,
                &prepared.project,
                target,
                cancel,
            )
        })?;
        if let Some(item) = &item
            && (item.number != target.number || item.work_kind() != target.kind)
        {
            return Err(HostError::Module(ModuleError::invalid_input(format!(
                "source `{source}` returned the wrong item for {} #{}",
                target.kind.as_str(),
                target.number
            ))));
        }
        Ok(item)
    }

    /// Record a single outcome including failures before the call reached the tracker.
    /// Provider messages can quote the submitted comment, labels or credentials.
    fn issue_write(
        &self,
        (source, owner): (&str, Option<&ModuleId>),
        project: &IssueProject,
        target: WorkTarget,
        op: &str,
        what: &str,
        write: impl FnOnce(&Prepared) -> Result<(), ModuleError>,
    ) -> Result<(), HostError> {
        let result = self
            .prepare_target(source, project, target, owner)
            .and_then(|prepared| self.call(what, || write(&prepared)));
        let error = match &result {
            Ok(()) => "",
            Err(e) if e.is_cancelled() => " err=cancelled",
            Err(HostError::ModuleOff { .. }) => " err=module_off",
            Err(HostError::UnknownIssueSource(_)) => " err=unknown_source",
            Err(HostError::Module(ModuleError::Unsupported { .. })) => " err=unsupported",
            Err(HostError::Module(ModuleError::Denied { .. })) => " err=denied",
            Err(HostError::Module(ModuleError::InvalidInput { .. })) => " err=invalid_input",
            Err(HostError::Storage(_)) => " err=storage",
            Err(_) => " err=provider",
        };
        log::info!(target: "bruk::modules",
            "issue.write source={} kind={} number={} op={op} ok={}{error} project_id={}",
            source.escape_debug(), target.kind.as_str(), target.number, result.is_ok(), project.id);
        result
    }

    /// Comments `body` on `target` of `project` in `source`. Blocks.
    pub fn comment_on_issue(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.issue_write(
            (source, None),
            project,
            target,
            "comment",
            "commenting on an issue",
            |prepared| {
                prepared.source.provider.comment_on_issue(
                    &prepared.source.ctx,
                    &prepared.project,
                    target,
                    body,
                    cancel,
                )
            },
        )
    }

    /// As for an ordinary comment, with an ID durably recorded before the write.
    pub fn comment_for_operation(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.post_operation((source, None), project, target, body, id, cancel)
    }

    /// Post only through the owner named in the durable operation. Reserve
    /// that provider before loading any project settings or sending the body.
    pub fn comment_for_module_operation(
        &self,
        (source, module): (&str, &ModuleId),
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.post_operation((source, Some(module)), project, target, body, id, cancel)
    }

    fn post_operation(
        &self,
        provider: (&str, Option<&ModuleId>),
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.issue_write(
            provider,
            project,
            target,
            "comment",
            "commenting on an issue",
            |prepared| {
                prepared.source.provider.comment_for_operation(
                    &prepared.source.ctx,
                    &prepared.project,
                    target,
                    body,
                    id,
                    cancel,
                )
            },
        )
    }

    /// Read a receipt from the source's current owner. For recovery from a
    /// saved operation use [Self::verify_comment_for_module] with its original owner.
    pub fn verify_comment(
        &self,
        source: &str,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Option<Evidence> {
        let owner = self.issue_source(source)?.module_id;
        self.verify_comment_for_module(source, &owner, id, cancel)
    }

    /// Check the owner on the reserved provider before sharing the operation ID.
    /// A source ID may have changed hands since recovery checked the destination.
    pub fn verify_comment_for_module(
        &self,
        source: &str,
        module: &ModuleId,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Option<Evidence> {
        let (loaded, _busy) = self.loaded_issue_source(source, None).ok()?;
        if loaded.info.module_id != *module {
            return None;
        }
        self.lookup_operation(id, cancel, || loaded.provider.comment_verifier())
    }

    /// Adds the labels in `add` to `target` and removes those in `remove`. Blocks.
    pub fn update_issue_labels(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.issue_write(
            (source, None),
            project,
            target,
            "labels",
            "changing an issue's labels",
            |prepared| {
                prepared.source.provider.update_labels(
                    &prepared.source.ctx,
                    &prepared.project,
                    target,
                    add,
                    remove,
                    cancel,
                )
            },
        )
    }

    /// Moves `target` to `status`. Blocks.
    pub fn set_issue_status(
        &self,
        source: &str,
        project: &IssueProject,
        target: WorkTarget,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        self.issue_write(
            (source, None),
            project,
            target,
            "status",
            "setting an issue's status",
            |prepared| {
                prepared.source.provider.set_status(
                    &prepared.source.ctx,
                    &prepared.project,
                    target,
                    status,
                    cancel,
                )
            },
        )
    }
}

/// Checks the issue sources a module returns against its manifest and the sources already loaded,
/// and describes each.
pub(crate) fn collect_issue_sources(
    module_id: &ModuleId,
    module_name: &str,
    declared: &[IssueSourceId],
    providers: Vec<Arc<dyn IssueSourceProvider>>,
    ctx: &crate::host::HostContext,
    activity: &Arc<ModuleActivity>,
    already: impl Fn(&IssueSourceId) -> Option<ModuleId>,
) -> Result<Vec<LoadedIssueSource>, ModuleError> {
    let invalid = |message: String| ModuleError::InvalidManifest { message };
    let mut declared: Vec<&IssueSourceId> = declared.iter().collect();
    let mut loaded: Vec<LoadedIssueSource> = Vec::new();
    for provider in providers {
        let info = crate::host::guard("describing an issue source", || {
            IssueSourceInfo::read(module_id, module_name, provider.as_ref())
        })?;
        let id = info.descriptor.id.clone();
        if loaded.iter().any(|source| source.info.descriptor.id == id) {
            return Err(invalid(format!(
                "module `{module_id}` returns issue source `{id}` twice"
            )));
        }
        let Some(position) = declared.iter().position(|listed| **listed == id) else {
            return Err(invalid(format!(
                "module `{module_id}` returns issue source `{id}`, which its manifest doesn't list"
            )));
        };
        declared.remove(position);
        if let Some(other) = already(&id) {
            return Err(invalid(format!(
                "module `{module_id}` provides the issue source `{id}`, which module `{other}` already provides"
            )));
        }
        loaded.push(LoadedIssueSource {
            info: Arc::new(info),
            provider,
            ctx: ctx.clone(),
            activity: Arc::clone(activity),
        });
    }
    if let Some(missing) = declared.first() {
        return Err(invalid(format!(
            "module `{module_id}` lists issue source `{missing}` but doesn't return it"
        )));
    }
    Ok(loaded)
}
