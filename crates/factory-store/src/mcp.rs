//! A project's MCP servers, the errors agents had starting them, and the fixes the Inbox offers.

use factory_config::ProjectSettingsTab;
use factory_types::AgentProviderId;
use nsh_core::prelude::*;

use crate::inbox::Inbox;
use crate::project_settings::{ProjectSettingsState, open_project_settings_tab, project_settings};
use crate::shell::set_status_message;
use crate::state::core;

/// The last error an agent reported for an MCP server it failed to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerError {
    pub server: String,
    pub provider: AgentProviderId,
    /// What went wrong, as a fragment that reads after the server's name (`failed to start: …`).
    pub reason: String,
    /// Where it happened (`Chat 'Refactor'`, `Step 'Plan' · Fix issue #4`).
    pub context: String,
    /// When, in unix seconds.
    pub at: i64,
}

/// What Project Settings › MCP servers shows for the selected project.
#[derive(Debug, Clone, Default)]
pub struct ProjectMcpView {
    /// Its MCP file as the project's checkout has it.
    pub state: factory_config::mcp::ProjectMcpState,
    /// Where that file is, when there is one.
    pub path: Option<std::path::PathBuf>,
    /// The last error each agent reported for its servers, newest first.
    pub errors: Vec<McpServerError>,
}

pub fn project_mcp_view() -> ProjectMcpView {
    core().with(|core| {
        project_settings().with(|settings| {
            let name = core.selected_project_name();
            let Some(root) = core.project_root_by_name(&name) else {
                return ProjectMcpView::default();
            };
            let state = factory_config::mcp::load_project_mcp(&root);
            ProjectMcpView {
                path: state.file().map(|file| root.join(file.relative_path())),
                state,
                errors: settings.mcp_server_errors_for(&name),
            }
        })
    })
}

/// Opens the selected project's MCP file in its default app.
pub fn open_project_mcp_file() {
    let Some(path) = project_mcp_view().path else {
        return;
    };
    let answer = nsh_core::element::open_path(path.clone());
    Owner::detached().run(|| {
        spawn(async move {
            if answer.await.is_err() {
                set_status_message(format!("Couldn't open '{}'.", path.display()));
            }
        });
    });
}

/// Takes the user to where `fix` gets done (for notifications, banners and the Inbox).
pub fn apply_mcp_fix(project_name: Option<&str>, fix: &factory_config::mcp::McpFix) {
    use factory_config::mcp::McpFix;
    if let Some(name) = project_name {
        if crate::projects::redirect_archived_project(name) {
            return;
        }
        core().update(|s| {
            if let Some(project) = s.factory.projects().iter().find(|p| p.name == name) {
                s.selected_project = Some(project.id);
            }
        });
    }
    match fix {
        McpFix::SetEnvVar(key) => {
            open_project_settings_tab(ProjectSettingsTab::Environment);
            project_settings().update(|s| {
                s.project_settings_feedback = Some(format!(
                    "Add {key} below (Add Variable) so MCP servers that need it can start."
                ));
            });
        }
        McpFix::EditProjectFile(_) => open_project_settings_tab(ProjectSettingsTab::McpServers),
        McpFix::ChangeProvider | McpFix::None => {}
    }
}

impl ProjectSettingsState {
    /// Keeps `error` as its server's last error from that agent.
    pub(crate) fn record_mcp_server_error(&mut self, project_name: &str, error: McpServerError) {
        let errors = self
            .mcp_server_errors
            .entry(project_name.to_owned())
            .or_default();
        errors.retain(|e| e.server != error.server || e.provider != error.provider);
        errors.push(error);
    }

    /// The project's last MCP server errors, newest first.
    pub(crate) fn mcp_server_errors_for(&self, project_name: &str) -> Vec<McpServerError> {
        let mut errors = self
            .mcp_server_errors
            .get(project_name)
            .cloned()
            .unwrap_or_default();
        errors.sort_by_key(|e| std::cmp::Reverse(e.at));
        errors
    }

    /// Clears Inbox items about servers that have since reached an agent, and the errors
    /// `provider` reported for them before.
    pub(crate) fn clear_ready_mcp_servers(
        &mut self,
        inbox: &mut Inbox,
        project_name: &str,
        provider: &AgentProviderId,
        servers: &[(String, factory_config::mcp::McpOrigin)],
    ) -> Vec<String> {
        if let Some(errors) = self.mcp_server_errors.get_mut(project_name) {
            errors.retain(|e| {
                e.provider != *provider || !servers.iter().any(|(name, _)| *name == e.server)
            });
        }
        let cleared = inbox.inbox.clear_mcp_problems(project_name, |p| {
            servers.iter().any(|(name, origin)| {
                p.server.as_deref() == Some(name) && p.origin == Some(*origin)
            })
        });
        if !cleared.is_empty() {
            inbox.sync_inbox_selection_and_drafts();
        }
        cleared
    }
}
