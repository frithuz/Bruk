//! Views (BRUK-83): the declarative views modules draw, through the host.
//!
//! A module's views are data ([`ViewDocument`]) its [`ViewProvider`] returns, which the host
//! checks ([`ViewDocument::validate`]) and removes every live secret from before Bruk draws
//! them, and whose controls call the module back ([`ModuleHost::view_action`]) once the action is
//! checked against the document people saw. Each call runs while the module counts as busy.
//!
//! Two services reach from modules to Bruk's window, through whatever the window registers:
//!
//! - [`UiRefreshService`]: a module asks for one of its views to be drawn again, which the host
//!   hands to the [`ViewRefreshSink`] the window set ([`ModuleHost::set_view_refresh_sink`]);
//! - [`WorkspaceReadService`], behind [`Capability::WorkspaceRead`]: what the window shows, from
//!   the source the window set ([`ModuleHost::set_workspace`]), with live secrets removed. Without
//!   one (no window), nothing is selected and no run is open.
//!
//! [`Capability::WorkspaceRead`]: factory_module_api::Capability::WorkspaceRead

use std::{
    collections::BTreeSet,
    sync::{Arc, RwLock},
};

use factory_module_api::{
    ModuleError, ModuleId, ViewId,
    services::{
        DiffSnapshot, ProjectSnapshot, RunSnapshot, StepOutput, StepSnapshot, UiRefreshService,
        WorkspaceReadService,
    },
    views::{
        InspectorPanelContribution, RunTabContribution, SidebarSectionContribution, ViewAction,
        ViewActionOutcome, ViewContribution, ViewDocument, ViewRequest, view_ref,
    },
};

use crate::{
    HostError, ModuleHost,
    host::{Busy, ModuleEntry},
    lock,
    log::ActiveRedactors,
};

/// Where a module's requests to draw one of its views again go: Bruk's window, which draws the
/// view again wherever it shows. Called from any thread, the module's own included.
pub trait ViewRefreshSink: Send + Sync {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId);
}

/// What the window registered for modules' views: where refresh requests go, and what it shows.
#[derive(Default)]
pub(crate) struct ViewCenter {
    sink: RwLock<Option<Arc<dyn ViewRefreshSink>>>,
    workspace: RwLock<Option<Arc<dyn WorkspaceReadService>>>,
}

impl ViewCenter {
    pub(crate) fn new() -> Arc<Self> {
        Arc::default()
    }

    fn sink(&self) -> Option<Arc<dyn ViewRefreshSink>> {
        self.sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn workspace(&self) -> Option<Arc<dyn WorkspaceReadService>> {
        self.workspace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A module's [`UiRefreshService`]: only its own views, as its manifest lists them.
pub(crate) struct HostUiRefreshService {
    module_id: ModuleId,
    views: BTreeSet<ViewId>,
    center: Arc<ViewCenter>,
}

impl HostUiRefreshService {
    pub(crate) fn new(
        module_id: ModuleId,
        views: impl IntoIterator<Item = ViewId>,
        center: Arc<ViewCenter>,
    ) -> Self {
        Self {
            module_id,
            views: views.into_iter().collect(),
            center,
        }
    }
}

impl UiRefreshService for HostUiRefreshService {
    fn refresh_view(&self, view: &ViewId) -> Result<(), ModuleError> {
        if !self.views.contains(view) {
            return Err(ModuleError::invalid_input(format!(
                "module `{}` lists no view `{view}`",
                self.module_id
            )));
        }
        log::debug!(
            target: "bruk::modules",
            "view.refresh_requested view={}",
            view_ref(&self.module_id, view)
        );
        if let Some(sink) = self.center.sink() {
            sink.refresh_view(&self.module_id, view);
        }
        Ok(())
    }
}

/// A module's [`WorkspaceReadService`]: what the window shows, live secrets removed. The gate in
/// front of it checks [`Capability::WorkspaceRead`](factory_module_api::Capability::WorkspaceRead).
pub(crate) struct HostWorkspaceService {
    center: Arc<ViewCenter>,
    redactors: Arc<ActiveRedactors>,
}

impl HostWorkspaceService {
    pub(crate) fn new(center: Arc<ViewCenter>, redactors: Arc<ActiveRedactors>) -> Self {
        Self { center, redactors }
    }

    fn read<T>(
        &self,
        f: impl FnOnce(&dyn WorkspaceReadService) -> Result<Option<T>, ModuleError>,
    ) -> Result<Option<T>, ModuleError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        let Some(source) = self.center.workspace() else {
            return Ok(None);
        };
        f(source.as_ref())?
            .map(|value| {
                self.redactors.try_redact_value(&value).ok_or_else(|| {
                    ModuleError::other("The workspace snapshot couldn’t be safely redacted.")
                })
            })
            .transpose()
    }
}

impl WorkspaceReadService for HostWorkspaceService {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        self.read(|source| source.selected_project())
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        self.read(|source| source.active_run())
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        self.read(|source| source.selected_step())
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        self.read(|source| source.step_output(step))
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        self.read(|source| source.run_diff())
    }
}

/// The views of a module that is on, and the places in the window it puts them, as its manifest
/// lists them.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleViews {
    pub module_id: ModuleId,
    /// The module's name, for its badge.
    pub module_name: String,
    pub views: Vec<ViewContribution>,
    /// Its sections of the sidebar (`sidebar.section`).
    pub sidebar_sections: Vec<SidebarSectionContribution>,
    /// Its tabs of the run view (`run.tab`).
    pub run_tabs: Vec<RunTabContribution>,
    /// Its panels of the step inspector (`inspector.panel`).
    pub inspector_panels: Vec<InspectorPanelContribution>,
}

impl ModuleViews {
    /// The view `id` of this module.
    pub fn view(&self, id: &str) -> Option<&ViewContribution> {
        self.views.iter().find(|view| view.id.as_str() == id)
    }
}

type ViewCall = (
    Arc<ModuleEntry>,
    Arc<dyn factory_module_api::views::ViewProvider>,
    Busy,
);

impl ModuleHost {
    /// The views of the modules that are on, and the places they put them, in load order. Modules
    /// that list none are left out; one turned on or off changes what this returns.
    pub fn views(&self) -> Vec<ModuleViews> {
        self.entries()
            .iter()
            .filter(|entry| !entry.manifest.contributions.views.is_empty() && entry.is_on())
            .map(|entry| {
                let contributions = &entry.manifest.contributions;
                ModuleViews {
                    module_id: entry.manifest.id.clone(),
                    module_name: entry.manifest.name.clone(),
                    views: contributions.views.clone(),
                    sidebar_sections: contributions.sidebar_sections.clone(),
                    run_tabs: contributions.run_tabs.clone(),
                    inspector_panels: contributions.inspector_panels.clone(),
                }
            })
            .collect()
    }

    /// Where modules' requests to draw a view again go (Bruk's window); none drops them.
    pub fn set_view_refresh_sink(&self, sink: Option<Arc<dyn ViewRefreshSink>>) {
        *self
            .shared
            .views
            .sink
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sink;
    }

    /// What modules with the `workspace_read` capability read of Bruk's window; without one, nothing
    /// is selected and no run is open.
    pub fn set_workspace(&self, source: Option<Arc<dyn WorkspaceReadService>>) {
        *self
            .shared
            .views
            .workspace
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = source;
    }

    /// Asks a module for one of its views, for Bruk to draw. Blocks; call it from a worker thread.
    ///
    /// The view has to be one the module lists, and the module has to be on. The call runs while
    /// the module counts as busy. The document comes back checked, a document Bruk can't draw
    /// being an error ([`HostError::InvalidView`]), with every live secret removed.
    pub fn render_view(
        &self,
        module: &str,
        request: ViewRequest,
    ) -> Result<ViewDocument, HostError> {
        self.draw_view(&self.view_call(module, &request.view)?, request)
    }

    /// Bind a worker job to the live provider that contributed the view.
    /// Dropping the job without calling it releases the reservation as well.
    pub fn prepare_render_view(
        self: &Arc<Self>,
        module: &str,
        request: ViewRequest,
    ) -> Result<impl FnOnce() -> Result<ViewDocument, HostError> + Send + 'static, HostError> {
        let call = self.view_call(module, &request.view)?;
        let host = self.clone();
        Ok(move || host.draw_view(&call, request))
    }

    fn draw_view(
        &self,
        (entry, provider, _): &ViewCall,
        request: ViewRequest,
    ) -> Result<ViewDocument, HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        let reference = view_ref(&entry.manifest.id, &request.view);
        let document = self.call("drawing a view", || {
            let ctx = entry
                .ctx
                .for_project(request.context.project.as_ref().map(|p| p.id));
            provider.render_view(&ctx, &request)
        });
        let document = self.checked(&reference, document)?;
        log::debug!(
            target: "bruk::modules",
            "view.drawn view={reference} nodes={} view_shown={}",
            document.nodes.len(),
            request.context.view.as_str()
        );
        Ok(document)
    }

    /// Hands a module what people did with one of its view's controls, once it is checked against
    /// `shown`, the document they saw ([`ViewDocument::check_action`]), and gives what to show
    /// next: the module's message, and the view drawn again (the module's document, or the view
    /// asked for again when it returned none), checked and with live secrets removed. Blocks; call
    /// it from a worker thread.
    pub fn view_action(
        &self,
        module: &str,
        shown: &ViewDocument,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, HostError> {
        self.dispatch_view_action(&self.view_call(module, &action.view_id)?, shown, action)
    }

    /// Capture the same provider for the click and any follow-up render.
    /// The window can discard this job if the selection changed meanwhile.
    pub fn prepare_view_action(
        self: &Arc<Self>,
        module: &str,
        shown: ViewDocument,
        action: ViewAction,
    ) -> Result<impl FnOnce() -> Result<ViewActionOutcome, HostError> + Send + 'static, HostError>
    {
        let call = self.view_call(module, &action.view_id)?;
        let host = self.clone();
        Ok(move || host.dispatch_view_action(&call, &shown, action))
    }

    fn dispatch_view_action(
        &self,
        call: &ViewCall,
        shown: &ViewDocument,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        let (entry, provider, _) = call;
        let reference = view_ref(&entry.manifest.id, &action.view_id);
        shown.check_action(&action).map_err(|err| {
            HostError::InvalidViewAction(self.shared.redactors.redact(&err.to_string()))
        })?;
        log::info!(
            target: "bruk::modules",
            "view.action view={reference} action={}",
            self.shared.redactors.redact(&action.action_id)
        );
        let request = ViewRequest::new(action.view_id.clone(), action.context.clone());
        let outcome = self.call("handling a view's control", || {
            let ctx = entry
                .ctx
                .for_project(action.context.project.as_ref().map(|p| p.id));
            provider.on_view_action(&ctx, action)
        });
        let mut outcome = match outcome {
            Ok(outcome) => outcome,
            Err(err) => {
                log::warn!(
                    target: "bruk::modules",
                    "view.action_failed view={reference} error={err}"
                );
                return Err(err);
            }
        };
        outcome.document = Some(match outcome.document.take() {
            Some(document) => self.checked(&reference, Ok(document))?,
            None => self.draw_view(call, request)?,
        });
        outcome.message = outcome
            .message
            .map(|text| self.shared.redactors.redact(&text));
        Ok(outcome)
    }

    /// The module, its view provider and a mark that it is busy, for a call about its view `view`.
    fn view_call(&self, module: &str, view: &ViewId) -> Result<ViewCall, HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        let entry = self.entry(module)?;
        let reference = view_ref(&entry.manifest.id, view);
        if entry.manifest.contributions.view(view.as_str()).is_none() {
            return Err(HostError::UnknownView(reference));
        }
        let running = lock(&entry.running);
        let Some(running) = running.as_ref() else {
            return Err(HostError::ModuleOff {
                module: entry.manifest.name.clone(),
            });
        };
        let Some(provider) = running.views.clone() else {
            return Err(HostError::UnknownView(reference));
        };
        // Counted while the module is known to be on, so turning it off sees it.
        Ok((entry.clone(), provider, Busy::new(&entry.activity)))
    }

    /// A document the module returned, once it's one Bruk can draw, with live secrets removed.
    fn checked(
        &self,
        reference: &str,
        document: Result<ViewDocument, HostError>,
    ) -> Result<ViewDocument, HostError> {
        let document = match document {
            Ok(document) => document,
            Err(err) => {
                log::warn!(target: "bruk::modules", "view.failed view={reference} error={err}");
                return Err(err);
            }
        };
        let invalid = |reason: &str| {
            let message = self.shared.redactors.redact(reason);
            log::warn!(target: "bruk::modules", "view.invalid view={reference} error={message}");
            HostError::InvalidView {
                view: reference.to_owned(),
                message,
            }
        };
        document
            .validate()
            .map_err(|err| invalid(&err.to_string()))?;
        // Redaction can turn a valid ID into an invalid one or merge two
        // different options. Check the actual controls the window will draw.
        let safe = self
            .shared
            .redactors
            .try_redact_value(&document)
            .ok_or_else(|| invalid("The view couldn’t be safely redacted."))?;
        safe.validate().map_err(|err| invalid(&err.to_string()))?;
        Ok(safe)
    }
}

#[cfg(test)]
#[test]
fn invalid_documents_never_expose_the_original_in_errors_or_logs() {
    use crate::{ModuleHostConfig, log::capture};
    use factory_module_api::{
        settings::SelectChoice,
        views::{Select, Text, TextStyle},
    };
    use factory_secrets::SecretRedactor;

    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(ModuleHostConfig::new(home.path()), vec![]);
    let secret = "view-value-123456789";
    let redactor = Arc::new(SecretRedactor::from_raw_pairs([
        ("VIEW_TOKEN".into(), secret.into()),
        ("OTHER_TOKEN".into(), "secondary".into()),
    ]));
    let masked = redactor.redact(secret);
    assert_ne!(masked, secret);
    host.set_app_redactor(Some(redactor));
    let select = |other: &str| {
        ViewDocument::new().with_node(Select::new(
            "branch",
            "Branch",
            [
                SelectChoice::new(secret, "Option A"),
                SelectChoice::new(other, "Option B"),
            ],
        ))
    };
    let already_invalid = select(secret);
    let invalid_after_masking = select(&masked);
    invalid_after_masking.validate().unwrap();
    // A secret also matches an enum tag. Deserialization must never fall
    // back to the original text if the sanitized document can't be decoded.
    let undecodable =
        ViewDocument::new().with_node(Text::new(secret).with_style(TextStyle::Secondary));
    let log = capture("bruk::modules", || {
        for doc in [already_invalid, invalid_after_masking, undecodable] {
            let error = host.checked("acme.deploy/watch", Ok(doc)).unwrap_err();
            assert!(matches!(error, HostError::InvalidView { .. }));
            assert!(!error.to_string().contains(secret));
        }
    });
    assert_eq!(log.matches("view.invalid").count(), 3);
    assert!(!log.contains(secret));
}
