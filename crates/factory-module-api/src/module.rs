//! The trait every module implements, and the settings pane it may contribute.

use std::sync::Arc;

use crate::{
    ModuleContext, ModuleError, ModuleManifest,
    agent::AgentProvider,
    commands::CommandHandler,
    definitions::DefinitionBundle,
    issues::IssueSourceProvider,
    settings::{FieldProblem, SettingActionOutcome, SettingsMap, SettingsSchema},
    steps::WorkflowStepHandler,
    views::ViewProvider,
};

/// A Bruk module.
///
/// The host loads a module in this order:
///
/// 1. [`Module::manifest`]. The host checks it with
///    [`ModuleManifest::validate`] and its API version with
///    [`ApiVersion::check_supports`](crate::ApiVersion::check_supports), and refuses the module if
///    either fails. Keep it cheap and return the same manifest every time.
/// 2. [`Module::init`], once, with the module's [`ModuleContext`]. Keep a clone of the context
///    if the module needs host services later.
/// 3. One method per contribution point, such as [`Module::agent_providers`],
///    [`Module::settings_handler`], [`Module::definitions`], [`Module::issue_sources`] and
///    [`Module::step_handlers`], [`Module::command_handler`] and [`Module::view_provider`]. What
///    they return has to match [`ModuleManifest::contributions`].
/// 4. [`Module::shutdown`], once, when the module is turned off or Bruk quits, after every
///    session it opened has been closed.
///
/// People can turn a module off in Settings › Modules. Bruk then skips steps 2 and 3 when it
/// starts, until the module is turned on again; turning it on runs them, and turning it off runs
/// step 4. A module that is off contributes nothing.
///
/// New contribution points arrive as new methods with defaults, so a module only implements the
/// ones it contributes to.
pub trait Module: Send + Sync {
    fn manifest(&self) -> ModuleManifest;

    /// Embedded Markdown for a built-in module's declared manual page.
    /// Like the manifest, this must work before init and without I/O.
    /// For standalone modules Bruk reads the files from the package itself.
    fn manual_markdown(&self, _path: &str) -> Option<&'static str> {
        None
    }

    /// Since API 0.11. Must match the reviewed secret provider declaration.
    fn secret_provider(&self) -> Option<Arc<dyn crate::secret_provider::SecretProvider>> {
        None
    }

    /// Since API 0.8. Independent of the OpenTelemetry exporter.
    fn artifact_exporter(&self) -> Option<Arc<dyn crate::artifact::Exporter>> {
        None
    }

    /// Since API 0.7. The manifest must declare exactly the supported signals.
    fn exporter(&self) -> Option<Arc<dyn crate::exporter::Exporter>> {
        None
    }

    fn init(&self, _ctx: &ModuleContext) -> Result<(), ModuleError> {
        Ok(())
    }

    fn shutdown(&self) -> Result<(), ModuleError> {
        Ok(())
    }

    /// The module's agents (`agent.provider`), one per id in
    /// [`ContributionManifest::agent_providers`](crate::ContributionManifest::agent_providers).
    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        Vec::new()
    }

    /// The module's settings pane (`settings.pane`): `Some` exactly when
    /// [`ContributionManifest::settings_pane`](crate::ContributionManifest::settings_pane) is set.
    /// Since API 0.2.
    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        None
    }

    /// The module's agents, composites, workflows and skills (`definitions`), as data: exactly
    /// the ids [`ContributionManifest::definitions`](crate::ContributionManifest::definitions)
    /// lists, each once (`None` when it lists none). Bruk reads them into every project's catalog
    /// under `<module id>/`, below the repository's own definitions, while the module is on. See
    /// [`definitions`](crate::definitions). Since API 0.2.
    fn definitions(&self) -> Option<DefinitionBundle> {
        None
    }

    /// The module's issue sources (`issues.backend`), one per id in
    /// [`ContributionManifest::issue_sources`](crate::ContributionManifest::issue_sources): issue
    /// trackers a project can take its work from. See [`issues`](crate::issues). Since API 0.2.
    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        Vec::new()
    }

    /// The module's workflow step types (`step.type`), one per id in
    /// [`ContributionManifest::step_types`](crate::ContributionManifest::step_types): steps
    /// workflows can run, offered in the Workflow Editor's palette under *From modules*. See
    /// [`steps`](crate::steps). Since API 0.2.
    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        Vec::new()
    }

    /// What runs the module's commands (`command`): `Some` exactly when
    /// [`ContributionManifest::commands`](crate::ContributionManifest::commands) lists some. Its
    /// menu items, toolbar items and status bar items run them too. See
    /// [`commands`](crate::commands). Since API 0.3.
    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        None
    }

    /// What draws the module's views and handles their controls: `Some` exactly when
    /// [`ContributionManifest::views`](crate::ContributionManifest::views) lists some. See
    /// [`views`](crate::views). Since API 0.3.
    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        None
    }
}

/// The module's settings pane (`settings.pane`): a page under the module in Settings ›
/// Modules, for settings that belong to the module rather than to one of its agents (an API key
/// picked from Bruk's secrets, a default model, an endpoint).
///
/// It is the same contract as an agent's settings page
/// ([`AgentProvider::settings_schema`](crate::agent::AgentProvider::settings_schema) and
/// [`AgentProvider::invoke_setting_action`](crate::agent::AgentProvider::invoke_setting_action)):
/// the module describes the page as a [`SettingsSchema`], Bruk draws it with its own controls,
/// checks what people enter against the schema and stores it through the module's
/// [`SettingsStore`](crate::services::SettingsStore) under
/// [`SettingsScope::Global`](crate::services::SettingsScope::Global), and calls the module back
/// for its buttons. A module with both a pane and agents shares one settings map between them, so
/// their field ids must differ.
///
/// Bruk calls these from worker threads, never the UI thread, and only while the module is on.
pub trait ModuleSettingsHandler: Send + Sync {
    /// The pane. Called when the pane is shown, and again after
    /// [`SettingActionOutcome::RefreshSchema`] (or `RefreshStatus`, which a pane treats the
    /// same way).
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError>;

    /// Checks values the schema can't check by itself, such as two fields that only make sense
    /// together, before Bruk saves them. `values` are the pane's fields with defaults filled in,
    /// and each value already fits its field. Return what's wrong, field by field; an empty list
    /// lets Bruk save. Keep it quick: it runs on every change.
    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        _values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(Vec::new())
    }

    /// Run a user-initiated module pane action with a single masked input.
    /// Keep this out of settings, diagnostics and results. If it must survive
    /// this call, use the module's private SecretsService with its own grant.
    /// The host clears the draft even on failure. Since API 0.11.
    fn invoke_private_action(
        &self,
        _ctx: &ModuleContext,
        _action_id: &str,
        _values: &SettingsMap,
        _input: crate::secret::SecretString,
    ) -> Result<SettingActionOutcome, ModuleError> {
        Err(ModuleError::unsupported("a private settings action"))
    }

    /// Runs one of the schema's [`SettingAction`](crate::settings::SettingAction) buttons (a
    /// *Test Connection*, say), with the values on the pane, defaults filled in.
    fn invoke_setting_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        _values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        Err(ModuleError::unsupported(format!(
            "the setting action `{action_id}`"
        )))
    }
}
