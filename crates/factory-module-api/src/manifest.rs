//! The module manifest: who a module is, what it needs from the host, and what it contributes.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    API_VERSION, AgentProviderId, ApiVersion, CommandId, IssueSourceId, ModuleId, StepTypeId,
    ViewId,
    commands::{
        CommandContribution, MenuItemContribution, StatusBarItemContribution,
        ToolbarItemContribution,
    },
    definitions::{DefinitionKind, DefinitionsManifest, is_definition_id},
    views::{
        InspectorPanelContribution, RunTabContribution, SidebarSectionContribution,
        ViewContribution,
    },
};

/// A host resource a module asks for in its manifest. Built-in modules declare these too, and
/// the host enforces them the same way for every module.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Capability {
    /// Start processes through [`ProcessService`](crate::services::ProcessService).
    Process {
        /// Also read the login shell's `PATH`
        /// ([`ProcessService::login_shell_path`](crate::services::ProcessService::login_shell_path)).
        #[serde(default)]
        allow_login_shell_path: bool,
    },
    /// Folders under `<Bruk home>/modules/<module id>/`
    /// ([`StorageService`](crate::services::StorageService)).
    Storage,
    /// HTTP requests and downloads ([`HttpService`](crate::services::HttpService)).
    Network {
        /// Host names the module may reach (`"cdn.agentclientprotocol.com"`), matched exactly,
        /// ignoring case, on every request and redirect. Empty means any host, which the host
        /// only allows for modules it trusts.
        #[serde(default)]
        hosts: Vec<String>,
    },
    /// The module's own settings ([`SettingsStore`](crate::services::SettingsStore)).
    Settings,
    /// Read a session's resolved environment, secrets included, with
    /// [`EnvironmentService::agent_env`](crate::services::EnvironmentService::agent_env).
    /// Passing a [`SessionEnvToken`](crate::services::SessionEnvToken) on to a process doesn't
    /// need this.
    AgentEnvironment,
    /// macOS notifications and Inbox › Setup items
    /// ([`NotificationService`](crate::services::NotificationService)).
    Notifications,
    /// Keep secrets of its own, such as an API key typed into its sign-in form, in the Keychain,
    /// and read the secrets people picked for it from Bruk's
    /// ([`SecretsService`](crate::services::SecretsService)).
    Secrets,
    /// Read what Bruk's window shows: the selected project, the run open in the run view, its
    /// selected step, a step's output and the run's changes
    /// ([`WorkspaceReadService`](crate::services::WorkspaceReadService)). Since API 0.3.
    WorkspaceRead,
    /// Host approval for a provider operation. Derived from the descriptor
    /// by ModuleManifest::requested_access. Never accepted as a host service.
    SecretProvider {
        operation: crate::secret_provider::Operation,
    },
    /// Handle approved artifact deliveries. Grants no standing file access.
    ArtifactExport,
}

impl Capability {
    /// [`Capability::Process`] without the login shell's `PATH`.
    pub fn process() -> Self {
        Self::Process {
            allow_login_shell_path: false,
        }
    }

    /// [`Capability::Process`] including the login shell's `PATH`.
    pub fn process_with_login_shell_path() -> Self {
        Self::Process {
            allow_login_shell_path: true,
        }
    }

    /// [`Capability::Network`] limited to `hosts`.
    pub fn network<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::Network {
            hosts: hosts.into_iter().map(Into::into).collect(),
        }
    }

    /// The capability's name as it appears in manifests (`"process"`, `"network"`, ...).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Process { .. } => "process",
            Self::Storage => "storage",
            Self::Network { .. } => "network",
            Self::Settings => "settings",
            Self::AgentEnvironment => "agent_environment",
            Self::Notifications => "notifications",
            Self::Secrets => "secrets",
            Self::WorkspaceRead => "workspace_read",
            Self::ArtifactExport => "artifact_export",
            Self::SecretProvider { .. } => "secret_provider",
        }
    }

    /// Check the same constraints on a manifest's requests and on persisted grants.
    pub fn validate_all(module: &ModuleId, capabilities: &[Self]) -> Result<(), ManifestError> {
        for capability in capabilities {
            if let Self::Network { hosts } = capability
                && let Some(host) = hosts.iter().find(|host| !is_host_name(host))
            {
                return Err(ManifestError::InvalidNetworkHost {
                    module: module.clone(),
                    host: host.clone(),
                });
            }
        }
        Ok(())
    }

    /// Whether `capabilities` cover `request`.
    pub fn granted(capabilities: &[Capability], request: CapabilityRequest<'_>) -> bool {
        capabilities
            .iter()
            .any(|capability| match (capability, request) {
                (Self::Process { .. }, CapabilityRequest::Process) => true,
                (
                    Self::Process {
                        allow_login_shell_path,
                    },
                    CapabilityRequest::LoginShellPath,
                ) => *allow_login_shell_path,
                (Self::Storage, CapabilityRequest::Storage) => true,
                (Self::Network { hosts }, CapabilityRequest::Network { host }) => {
                    hosts.is_empty()
                        || hosts
                            .iter()
                            .any(|allowed| allowed.eq_ignore_ascii_case(host))
                }
                (Self::Settings, CapabilityRequest::Settings) => true,
                (Self::AgentEnvironment, CapabilityRequest::AgentEnvironment) => true,
                (Self::Notifications, CapabilityRequest::Notifications) => true,
                (Self::Secrets, CapabilityRequest::Secrets) => true,
                (Self::WorkspaceRead, CapabilityRequest::WorkspaceRead) => true,
                (Self::ArtifactExport, CapabilityRequest::ArtifactExport) => true,
                _ => false,
            })
    }
}

/// A host service call, to check against a module's [`Capability`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CapabilityRequest<'a> {
    Process,
    LoginShellPath,
    Storage,
    Network { host: &'a str },
    Settings,
    AgentEnvironment,
    Notifications,
    Secrets,
    WorkspaceRead,
    ArtifactExport,
}

impl CapabilityRequest<'_> {
    /// What the request needs, for messages (`"network access to dl.google.com"`).
    pub fn describe(&self) -> String {
        match self {
            Self::Process => "the `process` capability".to_owned(),
            Self::LoginShellPath => {
                "the `process` capability with `allow_login_shell_path`".to_owned()
            }
            Self::Storage => "the `storage` capability".to_owned(),
            Self::Network { host } => format!("the `network` capability for {host}"),
            Self::Settings => "the `settings` capability".to_owned(),
            Self::AgentEnvironment => "the `agent_environment` capability".to_owned(),
            Self::Notifications => "the `notifications` capability".to_owned(),
            Self::Secrets => "the `secrets` capability".to_owned(),
            Self::WorkspaceRead => "the `workspace_read` capability".to_owned(),
            Self::ArtifactExport => "the `artifact_export` capability".to_owned(),
        }
    }
}

/// Describes a module to the host: its identity, the API version it was built against, the
/// capabilities it needs, and what it contributes.
///
/// [`Module::manifest`](crate::Module::manifest) returns it. Build one with
/// [`ModuleManifest::new`], which records [`API_VERSION`], and the `with_*` setters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ModuleManifest {
    pub id: ModuleId,
    /// Shown to people (`"Codex"`).
    pub name: String,
    /// The module's own version (`"0.1.0"`).
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub api_version: ApiVersion,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage_url: Option<String>,
    /// SPDX license expression (`"MIT OR Apache-2.0"`).
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub contributions: ContributionManifest,
}

impl ModuleManifest {
    pub fn new(id: ModuleId, name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            version: version.into(),
            description: String::new(),
            api_version: API_VERSION,
            author: None,
            homepage_url: None,
            license: None,
            capabilities: Vec::new(),
            contributions: ContributionManifest::default(),
        }
    }

    /// Lists an agent provider the module contributes.
    #[must_use]
    pub fn with_agent_provider(mut self, id: AgentProviderId) -> Self {
        self.contributions.agent_providers.push(id);
        self
    }

    /// Says the module has a settings pane (`settings.pane`), which
    /// [`Module::settings_handler`](crate::Module::settings_handler) returns.
    #[must_use]
    pub fn with_settings_pane(mut self) -> Self {
        self.contributions.settings_pane = true;
        self
    }

    /// Lists an issue source the module contributes (`issues.backend`), which
    /// [`Module::issue_sources`](crate::Module::issue_sources) returns.
    #[must_use]
    pub fn with_issue_source(mut self, id: IssueSourceId) -> Self {
        self.contributions.issue_sources.push(id);
        self
    }

    /// Lists a workflow step type the module contributes (`step.type`), which
    /// [`Module::step_handlers`](crate::Module::step_handlers) returns.
    #[must_use]
    pub fn with_step_type(mut self, id: StepTypeId) -> Self {
        self.contributions.step_types.push(id);
        self
    }

    /// Lists the definitions the module contributes (`definitions`), which
    /// [`Module::definitions`](crate::Module::definitions) returns; usually
    /// [`DefinitionBundle::manifest`](crate::definitions::DefinitionBundle::manifest) of them.
    #[must_use]
    pub fn with_definitions(mut self, definitions: DefinitionsManifest) -> Self {
        self.contributions.definitions = definitions;
        self
    }

    /// Adds help to Bruk's manual: one Markdown page, or a landing page and its child pages.
    #[must_use]
    pub fn with_manual(mut self, manual: crate::manual::ManualContribution) -> Self {
        self.contributions.manual = Some(manual);
        self
    }

    /// Offers a color theme in Settings › Appearance.
    #[must_use]
    pub fn with_theme(mut self, theme: crate::themes::ThemeContribution) -> Self {
        self.contributions.themes.push(theme);
        self
    }

    /// Lists a command the module contributes (`command`), which the
    /// [`CommandHandler`](crate::commands::CommandHandler) that
    /// [`Module::command_handler`](crate::Module::command_handler) returns runs.
    #[must_use]
    pub fn with_command(mut self, command: CommandContribution) -> Self {
        self.contributions.commands.push(command);
        self
    }

    /// Lists a menu item the module contributes (`menu.item`).
    #[must_use]
    pub fn with_menu_item(mut self, item: MenuItemContribution) -> Self {
        self.contributions.menu_items.push(item);
        self
    }

    /// Lists a toolbar item the module contributes (`toolbar.item`).
    #[must_use]
    pub fn with_toolbar_item(mut self, item: ToolbarItemContribution) -> Self {
        self.contributions.toolbar_items.push(item);
        self
    }

    /// Lists a status bar item the module contributes (`statusbar.item`).
    #[must_use]
    pub fn with_statusbar_item(mut self, item: StatusBarItemContribution) -> Self {
        self.contributions.statusbar_items.push(item);
        self
    }

    /// Lists a view the module contributes, which the
    /// [`ViewProvider`](crate::views::ViewProvider) that
    /// [`Module::view_provider`](crate::Module::view_provider) returns draws. A view shows where
    /// the module puts it (a status bar item's popover, say).
    #[must_use]
    pub fn with_view(mut self, view: ViewContribution) -> Self {
        self.contributions.views.push(view);
        self
    }

    /// Lists a sidebar section the module contributes (`sidebar.section`): one of its views,
    /// under *Projects* in the sidebar, for the selected project.
    #[must_use]
    pub fn with_sidebar_section(mut self, section: SidebarSectionContribution) -> Self {
        self.contributions.sidebar_sections.push(section);
        self
    }

    /// Lists a run view tab the module contributes (`run.tab`): one of its views, beside *Output*
    /// and *Diff* on the Workflow Run page.
    #[must_use]
    pub fn with_run_tab(mut self, tab: RunTabContribution) -> Self {
        self.contributions.run_tabs.push(tab);
        self
    }

    /// Lists a step inspector panel the module contributes (`inspector.panel`): one of its views,
    /// in the step inspector of the Workflow Run and Workflow Editor pages, for the kinds of step
    /// it names.
    #[must_use]
    pub fn with_inspector_panel(mut self, panel: InspectorPanelContribution) -> Self {
        self.contributions.inspector_panels.push(panel);
        self
    }

    #[must_use]
    pub fn with_secret_provider(
        mut self,
        contribution: crate::secret_provider::ProviderDescriptor,
    ) -> Self {
        self.contributions.secret_provider = Some(contribution);
        self
    }

    #[must_use]
    pub fn with_artifact_exporter(mut self, contribution: crate::artifact::Contribution) -> Self {
        self.contributions.artifact_exporter = Some(contribution);
        self
    }

    #[must_use]
    pub fn with_exporter(mut self, contribution: crate::exporter::Contribution) -> Self {
        self.contributions.exporter = Some(contribution);
        self
    }

    /// Profile grants needed to run this module. Each new provider operation
    /// requires review, independently of access to module-private credentials.
    pub fn requested_access(&self) -> std::borrow::Cow<'_, [Capability]> {
        let Some(provider) = self.contributions.secret_provider.as_ref() else {
            return std::borrow::Cow::Borrowed(&self.capabilities);
        };
        let mut access = self.capabilities.clone();
        access.extend(
            provider
                .operations
                .iter()
                .map(|&operation| Capability::SecretProvider { operation }),
        );
        std::borrow::Cow::Owned(access)
    }

    /// Whether the manifest's capabilities cover `request`.
    pub fn grants(&self, request: CapabilityRequest<'_>) -> bool {
        Capability::granted(&self.capabilities, request)
    }

    /// Checks what can be checked without loading the module. The host also checks
    /// [`ModuleManifest::api_version`] against its own with [`ApiVersion::check_supports`].
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self
            .capabilities
            .iter()
            .any(|c| matches!(c, Capability::SecretProvider { .. }))
            || self
                .contributions
                .secret_provider
                .as_ref()
                .is_some_and(|decl| {
                    decl.validate().is_err() || self.api_version < ApiVersion::new(0, 11)
                })
        {
            return Err(ManifestError::InvalidSecretProvider {
                module: self.id.clone(),
            });
        }
        let artifacts = self.contributions.artifact_exporter;
        if artifacts.is_some() != self.grants(CapabilityRequest::ArtifactExport)
            || artifacts.is_some_and(|decl| {
                decl.version != crate::artifact::VERSION || self.api_version < ApiVersion::new(0, 8)
            })
        {
            return Err(ManifestError::InvalidArtifactExporter {
                module: self.id.clone(),
            });
        }
        if let Some(decl) = self.contributions.exporter
            && (!decl.valid()
                || self.api_version < ApiVersion::new(0, 7)
                || decl.supports_logs() && self.api_version < ApiVersion::new(0, 8))
        {
            return Err(ManifestError::InvalidExporter {
                module: self.id.clone(),
            });
        }
        if self.name.trim().is_empty() {
            return Err(ManifestError::MissingName {
                module: self.id.clone(),
            });
        }
        if self.version.trim().is_empty() {
            return Err(ManifestError::MissingVersion {
                module: self.id.clone(),
            });
        }
        let mut seen = BTreeSet::new();
        for provider in &self.contributions.agent_providers {
            if !seen.insert(provider) {
                return Err(ManifestError::DuplicateAgentProvider {
                    module: self.id.clone(),
                    provider: provider.clone(),
                });
            }
        }
        let mut seen = BTreeSet::new();
        for source in &self.contributions.issue_sources {
            if !seen.insert(source) {
                return Err(ManifestError::DuplicateIssueSource {
                    module: self.id.clone(),
                    issue_source: source.clone(),
                });
            }
        }
        let mut seen = BTreeSet::new();
        for step_type in &self.contributions.step_types {
            if !seen.insert(step_type) {
                return Err(ManifestError::DuplicateStepType {
                    module: self.id.clone(),
                    step_type: step_type.clone(),
                });
            }
        }
        for kind in DefinitionKind::ALL {
            let mut seen = BTreeSet::new();
            for id in self.contributions.definitions.of_kind(kind) {
                if !is_definition_id(id) {
                    return Err(ManifestError::InvalidDefinitionId {
                        module: self.id.clone(),
                        definition_kind: kind,
                        id: id.clone(),
                    });
                }
                if !seen.insert(id) {
                    return Err(ManifestError::DuplicateDefinition {
                        module: self.id.clone(),
                        definition_kind: kind,
                        id: id.clone(),
                    });
                }
            }
        }
        let mut seen = BTreeSet::new();
        for theme in &self.contributions.themes {
            let reason = if self.api_version < ApiVersion::new(0, 10) {
                "requires module API 0.10 or later"
            } else if !seen.insert(&theme.id) {
                "is listed more than once"
            } else if theme.title.trim().is_empty()
                || theme.title.contains(char::is_control)
                || theme.title.chars().count() > 80
            {
                "needs a single-line title of 1 to 80 characters"
            } else {
                continue;
            };
            return Err(ManifestError::InvalidTheme {
                module: self.id.clone(),
                theme: theme.id.clone(),
                reason: reason.to_owned(),
            });
        }
        if let Some((page, reason)) = self
            .contributions
            .manual
            .as_ref()
            .and_then(crate::manual::ManualContribution::problem)
        {
            return Err(ManifestError::InvalidManual {
                module: self.id.clone(),
                page,
                reason,
            });
        }
        crate::commands::validate(&self.id, &self.contributions)?;
        crate::views::validate(&self.id, &self.contributions)?;
        Capability::validate_all(&self.id, &self.capabilities)
    }
}

setters!(ModuleManifest {
    with_description(description): into String;
    with_api_version(api_version): exact ApiVersion;
    with_author(author): some String;
    with_homepage_url(homepage_url): some String;
    with_license(license): some String;
    with_capability(capabilities): push Capability;
    with_contributions(contributions): exact ContributionManifest;
});

fn is_host_name(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// What a module contributes, one entry per contribution point.
///
/// Version 0.1 had one point, `agent.provider`; version 0.2 adds `settings.pane`,
/// `definitions`, `issues.backend` and `step.type`; version 0.3 adds `command`, `menu.item`,
/// `toolbar.item`, `statusbar.item`, the views they show, and the places views show in the
/// window: `sidebar.section`, `run.tab` and `inspector.panel`. Later API versions add fields
/// here, each defaulting to empty, so older manifests stay valid.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ContributionManifest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_provider: Option<crate::secret_provider::ProviderDescriptor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_exporter: Option<crate::artifact::Contribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exporter: Option<crate::exporter::Contribution>,
    /// Ids of the [`AgentProvider`](crate::agent::AgentProvider)s the module returns from
    /// [`Module::agent_providers`](crate::Module::agent_providers).
    pub agent_providers: Vec<AgentProviderId>,
    /// The module has a settings pane (`settings.pane`): a page of its own under it in
    /// Settings › Modules, drawn from the schema of the
    /// [`ModuleSettingsHandler`](crate::ModuleSettingsHandler) that
    /// [`Module::settings_handler`](crate::Module::settings_handler) returns. Since API 0.2.
    #[serde(skip_serializing_if = "is_false")]
    pub settings_pane: bool,
    /// The ids of the agents, composites, workflows and skills the module contributes
    /// (`definitions`), which [`Module::definitions`](crate::Module::definitions) returns.
    /// Since API 0.2.
    #[serde(skip_serializing_if = "DefinitionsManifest::is_empty")]
    pub definitions: DefinitionsManifest,
    /// Ids of the [`IssueSourceProvider`](crate::issues::IssueSourceProvider)s the module returns
    /// from [`Module::issue_sources`](crate::Module::issue_sources) (`issues.backend`). Since
    /// API 0.2.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issue_sources: Vec<IssueSourceId>,
    /// Ids of the [`WorkflowStepHandler`](crate::steps::WorkflowStepHandler)s the module returns
    /// from [`Module::step_handlers`](crate::Module::step_handlers) (`step.type`). Since API 0.2.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub step_types: Vec<StepTypeId>,
    /// Color themes (`theme`) for Settings › Appearance. Since API 0.10.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub themes: Vec<crate::themes::ThemeContribution>,
    /// Bundled Markdown help (`manual`) under *Modules* in Help › Documentation, which bruk-help
    /// also serves. Bruk reads it from the package without launching the module.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual: Option<crate::manual::ManualContribution>,
    /// The module's commands (`command`), which the command palette lists and the
    /// [`CommandHandler`](crate::commands::CommandHandler) that
    /// [`Module::command_handler`](crate::Module::command_handler) returns runs. See
    /// [`commands`](crate::commands). Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandContribution>,
    /// Items in the *From modules* group of the `View`, `Project`, `Workflow` and `Run` menus
    /// (`menu.item`), each running one of the module's commands. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub menu_items: Vec<MenuItemContribution>,
    /// Buttons at the trailing end of the window's header toolbar (`toolbar.item`), each running
    /// one of the module's commands or opening a menu of them. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub toolbar_items: Vec<ToolbarItemContribution>,
    /// Short texts in the window's footer bar (`statusbar.item`), each running one of the
    /// module's commands, or opening one of its views in a popover, when pressed. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub statusbar_items: Vec<StatusBarItemContribution>,
    /// The module's views: declarative [`ViewDocument`](crate::views::ViewDocument)s the
    /// [`ViewProvider`](crate::views::ViewProvider) that
    /// [`Module::view_provider`](crate::Module::view_provider) returns draws, shown where the
    /// module's other contributions put them. See [`views`](crate::views). Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ViewContribution>,
    /// Sections under *Projects* in the sidebar (`sidebar.section`), each showing one of the
    /// module's views for the selected project. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidebar_sections: Vec<SidebarSectionContribution>,
    /// Tabs beside *Output* and *Diff* on the Workflow Run page (`run.tab`), each showing one of
    /// the module's views for the open run. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub run_tabs: Vec<RunTabContribution>,
    /// Cards in the step inspector of the Workflow Run and Workflow Editor pages
    /// (`inspector.panel`), each showing one of the module's views for the selected step, for the
    /// kinds of step it names. Since API 0.3.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inspector_panels: Vec<InspectorPanelContribution>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl ContributionManifest {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.secret_provider.is_none()
            && self.exporter.is_none()
            && self.artifact_exporter.is_none()
            && self.agent_providers.is_empty()
            && !self.settings_pane
            && self.definitions.is_empty()
            && self.issue_sources.is_empty()
            && self.step_types.is_empty()
            && self.themes.is_empty()
            && self.manual.is_none()
            && !self.has_chrome()
            && self.views.is_empty()
            && !self.has_view_places()
    }

    /// Whether the module puts views in the sidebar, the run view or the step inspector.
    pub fn has_view_places(&self) -> bool {
        !(self.sidebar_sections.is_empty()
            && self.run_tabs.is_empty()
            && self.inspector_panels.is_empty())
    }

    /// Whether the module contributes commands, menu items, toolbar items or status bar items.
    pub fn has_chrome(&self) -> bool {
        !(self.commands.is_empty()
            && self.menu_items.is_empty()
            && self.toolbar_items.is_empty()
            && self.statusbar_items.is_empty())
    }

    /// The command `id`, when the module lists it.
    pub fn command(&self, id: &str) -> Option<&CommandContribution> {
        self.commands
            .iter()
            .find(|command| command.id.as_str() == id)
    }

    /// The view `id`, when the module lists it.
    pub fn view(&self, id: &str) -> Option<&ViewContribution> {
        self.views.iter().find(|view| view.id.as_str() == id)
    }
}

setters!(ContributionManifest {
    with_agent_provider(agent_providers): push AgentProviderId;
    with_settings_pane(settings_pane): exact bool;
    with_definitions(definitions): exact DefinitionsManifest;
    with_issue_source(issue_sources): push IssueSourceId;
    with_step_type(step_types): push StepTypeId;
    with_theme(themes): push crate::themes::ThemeContribution;
    with_manual(manual): some crate::manual::ManualContribution;
    with_command(commands): push CommandContribution;
    with_menu_item(menu_items): push MenuItemContribution;
    with_toolbar_item(toolbar_items): push ToolbarItemContribution;
    with_statusbar_item(statusbar_items): push StatusBarItemContribution;
    with_view(views): push ViewContribution;
    with_sidebar_section(sidebar_sections): push SidebarSectionContribution;
    with_run_tab(run_tabs): push RunTabContribution;
    with_inspector_panel(inspector_panels): push InspectorPanelContribution;
});

/// A problem with a [`ModuleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ManifestError {
    #[error("module `{module}` has an invalid secret provider declaration")]
    InvalidSecretProvider { module: ModuleId },
    #[error("module `{module}` theme `{theme}` {reason}")]
    InvalidTheme {
        module: ModuleId,
        theme: crate::ThemeId,
        reason: String,
    },
    /// A `manual` contribution the host refuses. `page` is empty when the problem isn't one page's.
    #[error("module `{module}` manual {reason}")]
    InvalidManual {
        module: ModuleId,
        page: String,
        reason: String,
    },
    #[error("module `{module}` has an invalid artifact exporter declaration")]
    InvalidArtifactExporter { module: ModuleId },
    #[error("module `{module}` has an invalid telemetry exporter declaration")]
    InvalidExporter { module: ModuleId },
    #[error("module `{module}` has no name")]
    MissingName { module: ModuleId },
    #[error("module `{module}` has no version")]
    MissingVersion { module: ModuleId },
    #[error("module `{module}` lists agent provider `{provider}` more than once")]
    DuplicateAgentProvider {
        module: ModuleId,
        provider: AgentProviderId,
    },
    #[error("module `{module}` lists issue source `{issue_source}` more than once")]
    DuplicateIssueSource {
        module: ModuleId,
        issue_source: IssueSourceId,
    },
    #[error("module `{module}` lists step type `{step_type}` more than once")]
    DuplicateStepType {
        module: ModuleId,
        step_type: StepTypeId,
    },
    #[error("module `{module}` asks for network access to `{host}`, which isn't a host name")]
    InvalidNetworkHost { module: ModuleId, host: String },
    #[error(
        "module `{module}` lists the {definition_kind} `{id}`, which isn't an id (lowercase letters, digits, '-' and '_')"
    )]
    InvalidDefinitionId {
        module: ModuleId,
        definition_kind: DefinitionKind,
        id: String,
    },
    #[error("module `{module}` lists the {definition_kind} `{id}` more than once")]
    DuplicateDefinition {
        module: ModuleId,
        definition_kind: DefinitionKind,
        id: String,
    },
    #[error("module `{module}` lists command `{command}` more than once")]
    DuplicateCommand {
        module: ModuleId,
        command: CommandId,
    },
    #[error("module `{module}`: its {item} runs the command `{command}`, which it doesn't list")]
    UnknownCommand {
        module: ModuleId,
        /// The item, as people would name it (`"Project menu item"`, `"toolbar item `sync`"`).
        item: String,
        command: CommandId,
    },
    /// A command, menu item, toolbar item or status bar item that isn't right.
    #[error("module `{module}`: its {item} {message}")]
    InvalidChrome {
        module: ModuleId,
        item: String,
        message: String,
    },
    /// A view the manifest lists that isn't right.
    #[error("module `{module}`: its view `{view}` {message}")]
    InvalidView {
        module: ModuleId,
        view: ViewId,
        message: String,
    },
    #[error("module `{module}`: its {item} opens the view `{view}`, which it doesn't list")]
    UnknownView {
        module: ModuleId,
        /// The item, as people would name it (`"status bar item `deploys`"`).
        item: String,
        view: ViewId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.codex"), "Codex", "0.1.0")
            .with_description("OpenAI's coding agent")
            .with_license("Apache-2.0")
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::network([
                "cdn.agentclientprotocol.com",
                "nodejs.org",
            ]))
            .with_capability(Capability::Storage)
            .with_agent_provider(AgentProviderId::from_static("codex"))
    }

    #[test]
    fn serializes_with_tagged_capabilities() {
        let json = serde_json::to_value(manifest()).unwrap();
        assert_eq!(json["id"], "bruk.codex");
        assert_eq!(
            json["api_version"],
            serde_json::json!({ "major": 0, "minor": 11 })
        );
        assert_eq!(
            json["capabilities"][0],
            serde_json::json!({ "kind": "process", "allow_login_shell_path": true })
        );
        assert_eq!(
            json["capabilities"][2],
            serde_json::json!({ "kind": "storage" })
        );
        assert_eq!(
            json["contributions"],
            serde_json::json!({ "agent_providers": ["codex"] })
        );
        let back: ModuleManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back, manifest());
    }

    #[test]
    fn a_settings_pane_is_listed_only_when_there_is_one() {
        let json = serde_json::to_value(manifest().with_settings_pane()).unwrap();
        assert_eq!(
            json["contributions"],
            serde_json::json!({ "agent_providers": ["codex"], "settings_pane": true })
        );
        let back: ModuleManifest = serde_json::from_value(json).unwrap();
        assert!(back.contributions.settings_pane);

        let pane_only = ModuleManifest::new(ModuleId::from_static("acme.pane"), "Pane", "1")
            .with_settings_pane();
        assert!(!pane_only.contributions.is_empty());
        pane_only.validate().unwrap();
        assert!(
            !serde_json::to_value(manifest()).unwrap()["contributions"]
                .as_object()
                .unwrap()
                .contains_key("settings_pane")
        );
    }

    #[test]
    fn definitions_are_listed_only_when_there_are_some() {
        let listed = manifest().with_definitions(
            DefinitionsManifest::new()
                .with_agent("security-reviewer")
                .with_composite("two-model-review"),
        );
        let json = serde_json::to_value(&listed).unwrap();
        assert_eq!(
            json["contributions"],
            serde_json::json!({
                "agent_providers": ["codex"],
                "definitions": {
                    "agents": ["security-reviewer"],
                    "composites": ["two-model-review"],
                },
            })
        );
        let back: ModuleManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back, listed);
        listed.validate().unwrap();

        let only_definitions = ModuleManifest::new(ModuleId::from_static("acme.kit"), "Kit", "1")
            .with_definitions(DefinitionsManifest::new().with_skill("threat-model"));
        assert!(!only_definitions.contributions.is_empty());
        assert!(
            !serde_json::to_value(manifest()).unwrap()["contributions"]
                .as_object()
                .unwrap()
                .contains_key("definitions")
        );
    }

    #[test]
    fn validate_refuses_definition_ids_a_repository_could_not_use_and_repeats() {
        let dotted = manifest().with_definitions(DefinitionsManifest::new().with_agent("a.b"));
        assert_eq!(
            dotted.validate().unwrap_err().to_string(),
            "module `bruk.codex` lists the agent `a.b`, which isn't an id (lowercase letters, digits, '-' and '_')"
        );
        let qualified =
            manifest().with_definitions(DefinitionsManifest::new().with_workflow("acme/deploy"));
        assert!(matches!(
            qualified.validate(),
            Err(ManifestError::InvalidDefinitionId {
                definition_kind: DefinitionKind::Workflow,
                ..
            })
        ));
        let twice = manifest().with_definitions(
            DefinitionsManifest::new()
                .with_skill("threat-model")
                .with_skill("threat-model"),
        );
        assert_eq!(
            twice.validate().unwrap_err().to_string(),
            "module `bruk.codex` lists the skill `threat-model` more than once"
        );
        // The same id may name one definition of each kind.
        manifest()
            .with_definitions(
                DefinitionsManifest::new()
                    .with_agent("review")
                    .with_composite("review")
                    .with_workflow("review")
                    .with_skill("review"),
            )
            .validate()
            .unwrap();
    }

    #[test]
    fn issue_sources_are_listed_only_when_there_are_some_and_only_once() {
        let listed = manifest().with_issue_source(IssueSourceId::from_static("github"));
        let json = serde_json::to_value(&listed).unwrap();
        assert_eq!(
            json["contributions"],
            serde_json::json!({ "agent_providers": ["codex"], "issue_sources": ["github"] })
        );
        let back: ModuleManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back, listed);
        listed.validate().unwrap();
        assert!(
            !serde_json::to_value(manifest()).unwrap()["contributions"]
                .as_object()
                .unwrap()
                .contains_key("issue_sources")
        );

        let only_source = ModuleManifest::new(ModuleId::from_static("acme.jira"), "Jira", "1")
            .with_issue_source(IssueSourceId::from_static("jira"));
        assert!(!only_source.contributions.is_empty());

        let twice = only_source.with_issue_source(IssueSourceId::from_static("jira"));
        assert_eq!(
            twice.validate().unwrap_err().to_string(),
            "module `acme.jira` lists issue source `jira` more than once"
        );
    }

    #[test]
    fn step_types_are_listed_only_when_there_are_some_and_only_once() {
        let listed = manifest().with_step_type(StepTypeId::from_static("post"));
        let json = serde_json::to_value(&listed).unwrap();
        assert_eq!(
            json["contributions"],
            serde_json::json!({ "agent_providers": ["codex"], "step_types": ["post"] })
        );
        let back: ModuleManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back, listed);
        listed.validate().unwrap();
        assert!(
            !serde_json::to_value(manifest()).unwrap()["contributions"]
                .as_object()
                .unwrap()
                .contains_key("step_types")
        );

        let only_steps = ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "1")
            .with_step_type(StepTypeId::from_static("post"));
        assert!(!only_steps.contributions.is_empty());
        let twice = only_steps.with_step_type(StepTypeId::from_static("post"));
        assert_eq!(
            twice.validate().unwrap_err().to_string(),
            "module `acme.chat` lists step type `post` more than once"
        );
    }

    #[test]
    fn older_manifests_without_optional_fields_still_load() {
        let manifest: ModuleManifest = serde_json::from_value(serde_json::json!({
            "id": "acme.tool",
            "name": "Tool",
            "version": "1.0.0",
            "api_version": { "major": 0, "minor": 1 }
        }))
        .unwrap();
        assert!(manifest.capabilities.is_empty());
        assert!(manifest.contributions.is_empty());
        assert!(!manifest.contributions.settings_pane);
        assert!(manifest.contributions.definitions.is_empty());
        assert!(manifest.contributions.issue_sources.is_empty());
        assert!(manifest.contributions.step_types.is_empty());
        assert!(manifest.contributions.commands.is_empty());
        assert!(!manifest.contributions.has_chrome());
        manifest.validate().unwrap();
    }

    #[test]
    fn grants_follow_the_declared_capabilities() {
        let manifest = manifest();
        assert!(manifest.grants(CapabilityRequest::Process));
        assert!(manifest.grants(CapabilityRequest::LoginShellPath));
        assert!(manifest.grants(CapabilityRequest::Storage));
        assert!(manifest.grants(CapabilityRequest::Network { host: "NodeJS.org" }));
        assert!(!manifest.grants(CapabilityRequest::Network {
            host: "evil.example"
        }));
        assert!(!manifest.grants(CapabilityRequest::Settings));
        assert!(!manifest.grants(CapabilityRequest::AgentEnvironment));
        assert!(!manifest.grants(CapabilityRequest::Secrets));
        let keeping = manifest.clone().with_capability(Capability::Secrets);
        assert!(keeping.grants(CapabilityRequest::Secrets));
        assert_eq!(Capability::Secrets.name(), "secrets");
        assert_eq!(
            serde_json::to_value(Capability::Secrets).unwrap(),
            serde_json::json!({ "kind": "secrets" })
        );

        let plain = ModuleManifest::new(ModuleId::from_static("a"), "A", "1")
            .with_capability(Capability::process())
            .with_capability(Capability::network(Vec::<String>::new()));
        assert!(!plain.grants(CapabilityRequest::LoginShellPath));
        assert!(plain.grants(CapabilityRequest::Network {
            host: "anything.example"
        }));
    }

    #[test]
    fn validate_catches_malformed_manifests() {
        manifest().validate().unwrap();

        let unnamed = ModuleManifest::new(ModuleId::from_static("a"), " ", "1");
        assert!(matches!(
            unnamed.validate(),
            Err(ManifestError::MissingName { .. })
        ));

        let twice = manifest().with_agent_provider(AgentProviderId::from_static("codex"));
        assert!(matches!(
            twice.validate(),
            Err(ManifestError::DuplicateAgentProvider { .. })
        ));

        let url_host = manifest().with_capability(Capability::network(["https://nodejs.org"]));
        assert!(matches!(
            url_host.validate(),
            Err(ManifestError::InvalidNetworkHost { .. })
        ));
    }
}
