//! Issue sources (`issues.backend`): the issue trackers modules contribute, each project's
//! settings for them, and the calls the Work Queue and workflow steps make into them.
//!
//! A source's settings are the module's, stored per project (`SettingsScope::Project`) in
//! `module_settings`, so a module with two sources shares one map per project between them. Every
//! call gets the project's stored values with the schema's defaults filled in
//! ([`IssueProject::settings`]), runs while the module counts as busy (so it can't be turned off
//! under a sync), and has the secrets the module read removed from its errors.

use std::sync::Arc;

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError, ModuleId,
    issues::{
        ISSUE_NUMBER_LIMIT, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider,
    },
    services::SettingsScope,
    settings::{SettingsMap, SettingsSchema},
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
    pub qualifiers: Vec<IssueFilterQualifier>,
}

/// An issue source of a loaded module that is on.
#[derive(Clone)]
pub(crate) struct LoadedIssueSource {
    pub(crate) module_id: ModuleId,
    pub(crate) module_name: String,
    pub(crate) provider: Arc<dyn IssueSourceProvider>,
    /// Asked for once, when the module was turned on.
    pub(crate) descriptor: IssueSourceDescriptor,
    pub(crate) qualifiers: Vec<IssueFilterQualifier>,
    pub(crate) ctx: ModuleContext,
    pub(crate) activity: Arc<ModuleActivity>,
}

impl LoadedIssueSource {
    fn info(&self) -> IssueSourceInfo {
        IssueSourceInfo {
            module_id: self.module_id.clone(),
            module_name: self.module_name.clone(),
            descriptor: self.descriptor.clone(),
            qualifiers: self.qualifiers.clone(),
        }
    }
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
                if let Some(source) = sources.get(id) {
                    infos.push(source.info());
                }
            }
        }
        infos
    }

    /// The issue source `source`, while its module is on.
    pub fn issue_source(&self, source: &str) -> Option<IssueSourceInfo> {
        self.issue_sources_ref()
            .get(source)
            .map(LoadedIssueSource::info)
    }

    /// The module whose manifest lists the issue source `source`, on or off.
    pub fn module_for_issue_source(&self, source: &str) -> Option<crate::ModuleInfo> {
        let module = self.module_of_issue_source(source).ok()?;
        self.module_info(module.as_str())
    }

    /// The source, with the module held busy until the result is dropped.
    fn loaded_issue_source(&self, source: &str) -> Result<(LoadedIssueSource, Busy), HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        if let Some(loaded) = self.issue_sources_ref().get(source) {
            // Counted while the module is known to be on, so turning it off sees it.
            let busy = Busy::new(&loaded.activity);
            return Ok((loaded.clone(), busy));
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
                source.descriptor.id
            )))
        })?;
        Ok(schema)
    }

    fn prepare(&self, source: &str, project: &IssueProject) -> Result<Prepared, HostError> {
        let (loaded, busy) = self.loaded_issue_source(source)?;
        let stored = self.stored_issue_settings(&loaded.module_id, project.id)?;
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
        let (loaded, _busy) = self.loaded_issue_source(source)?;
        let stored = self.stored_issue_settings(&loaded.module_id, project.id)?;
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
        let (loaded, _busy) = self.loaded_issue_source(source)?;
        let mut stored = self.stored_issue_settings(&loaded.module_id, project.id)?;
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
            &loaded.module_id,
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

    /// The clauses of `filters` the source supports; any other is left out, and logged.
    fn supported(
        source: &LoadedIssueSource,
        filters: &[IssueFilterClause],
    ) -> Vec<IssueFilterClause> {
        filters
            .iter()
            .filter(|clause| {
                let known = source.qualifiers.iter().any(|q| q.id == clause.qualifier);
                if !known {
                    log::warn!(
                        target: "bruk::modules",
                        "issue_source={} filter_dropped qualifier={}",
                        source.descriptor.id,
                        clause.qualifier
                    );
                }
                known
            })
            .cloned()
            .collect()
    }

    /// Leaves out issues whose number Bruk can't use.
    fn usable(source: &LoadedIssueSource, mut list: IssueList) -> IssueList {
        let before = list.issues.len();
        list.issues
            .retain(|issue| issue.number < ISSUE_NUMBER_LIMIT);
        if list.issues.len() < before {
            log::warn!(
                target: "bruk::modules",
                "issue_source={} issues_dropped={} reason=number_too_large",
                source.descriptor.id,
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
        let prepared = self.prepare(source, project)?;
        let filters = Self::supported(&prepared.source, filters);
        let list = self.call("testing its issue source", || {
            prepared.source.provider.test_and_sync(
                &prepared.source.ctx,
                &prepared.project,
                &filters,
                cancel,
            )
        })?;
        Ok(Self::usable(&prepared.source, list))
    }

    /// The open issues of `project` in `source` that pass `filters`, for the Work Queue. Blocks.
    pub fn list_issues(
        &self,
        source: &str,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, HostError> {
        let prepared = self.prepare(source, project)?;
        let filters = Self::supported(&prepared.source, filters);
        let list = self.call("listing issues", || {
            prepared.source.provider.list_issues(
                &prepared.source.ctx,
                &prepared.project,
                &filters,
                cancel,
            )
        })?;
        Ok(Self::usable(&prepared.source, list))
    }

    /// Comments `body` on issue `issue` of `project` in `source`. Blocks.
    pub fn comment_on_issue(
        &self,
        source: &str,
        project: &IssueProject,
        issue: u32,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        let prepared = self.prepare(source, project)?;
        self.call("commenting on an issue", || {
            prepared.source.provider.comment_on_issue(
                &prepared.source.ctx,
                &prepared.project,
                issue,
                body,
                cancel,
            )
        })
    }

    /// Adds the labels in `add` to issue `issue` and removes those in `remove`. Blocks.
    pub fn update_issue_labels(
        &self,
        source: &str,
        project: &IssueProject,
        issue: u32,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        let prepared = self.prepare(source, project)?;
        self.call("changing an issue's labels", || {
            prepared.source.provider.update_labels(
                &prepared.source.ctx,
                &prepared.project,
                issue,
                add,
                remove,
                cancel,
            )
        })
    }

    /// Moves issue `issue` to `status`. Blocks.
    pub fn set_issue_status(
        &self,
        source: &str,
        project: &IssueProject,
        issue: u32,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), HostError> {
        let prepared = self.prepare(source, project)?;
        self.call("setting an issue's status", || {
            prepared.source.provider.set_status(
                &prepared.source.ctx,
                &prepared.project,
                issue,
                status,
                cancel,
            )
        })
    }
}

/// Checks the issue sources a module returns against its manifest and the sources already loaded,
/// and describes each.
pub(crate) fn collect_issue_sources(
    module_id: &ModuleId,
    module_name: &str,
    declared: &[IssueSourceId],
    providers: Vec<Arc<dyn IssueSourceProvider>>,
    ctx: &ModuleContext,
    activity: &Arc<ModuleActivity>,
    already: impl Fn(&IssueSourceId) -> Option<ModuleId>,
) -> Result<Vec<LoadedIssueSource>, ModuleError> {
    let invalid = |message: String| ModuleError::InvalidManifest { message };
    let mut declared: Vec<&IssueSourceId> = declared.iter().collect();
    let mut loaded: Vec<LoadedIssueSource> = Vec::new();
    for provider in providers {
        let descriptor =
            crate::host::guard("describing an issue source", || provider.descriptor())?;
        let qualifiers = crate::host::guard("listing its filter qualifiers", || {
            provider.filter_qualifiers()
        })?;
        let id = descriptor.id.clone();
        if loaded.iter().any(|source| source.descriptor.id == id) {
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
            module_id: module_id.clone(),
            module_name: module_name.to_owned(),
            provider,
            descriptor,
            qualifiers,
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
