//! A project's MCP servers, the errors agents had starting them, and the fixes the Inbox offers.

use crate::jobs::{flatten_worker_result, run_in_background};
use crate::secrets::secrets;
use factory_config::{
    ProjectSettingsTab,
    mcp::{
        ChatMcpAgent, ChatMcpTrust, McpServerDef, McpTransport, ProjectMcpConfig, ProjectMcpFile,
        ProjectMcpState, TrustedChatServer, load_project_mcp, parse_mcp_json,
    },
};
pub use factory_modules::mcp_discovery::ListedTool;
use factory_secrets::CancellationToken;
use factory_types::AgentProviderId;
use nsh_core::prelude::*;

use crate::inbox::Inbox;
use crate::project_settings::{ProjectSettingsState, open_project_settings_tab, project_settings};
use crate::shell::set_status_message;
use crate::state::{Core, core};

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
    pub project: String,
    pub chat_trust: ChatMcpTrust,
    /// The project's MCP file or Demo Mode's in-memory example.
    pub state: ProjectMcpState,
    /// Where that file is, when there is one.
    pub path: Option<std::path::PathBuf>,
    /// The last error each agent reported for its servers, newest first.
    pub errors: Vec<McpServerError>,
}

impl ProjectMcpView {
    /// Demo entries never contact a service or start a command.
    pub fn sample_tools(&self, server: &str) -> Option<Vec<ListedTool>> {
        if self.path.is_some() || self.state.file().is_none() {
            return None;
        }
        let tools: &[(&str, Option<bool>)] = match server {
            "issues" => &[
                ("get_issue", Some(true)),
                ("list_issues", Some(true)),
                ("search_issues", Some(true)),
                ("create_issue", Some(false)),
                ("update_issue", Some(false)),
                ("add_comment", None),
            ],
            "project-docs" => &[
                ("search_docs", Some(true)),
                ("open_page", Some(true)),
                ("publish_page", Some(false)),
            ],
            _ => &[],
        };
        Some(
            tools
                .iter()
                .map(|(name, hint)| ListedTool {
                    name: (*name).to_owned(),
                    read_only_hint: *hint,
                })
                .collect(),
        )
    }

    /// Use the initially selected project (api-gateway on a fresh install). Keep any
    /// registered project's own MCP file, including a file that needs fixing.
    pub(crate) fn for_demo(core: &Core) -> Option<Self> {
        if !core.demo_mode {
            return None;
        }
        let project = core.factory.projects().first()?;
        if !core.using_sample_projects
            && ProjectMcpFile::LOOKUP_ORDER
                .iter()
                .any(|file| project.root_path.join(file.relative_path()).is_file())
        {
            return None;
        }
        let (servers, invalid) = parse_mcp_json(
            r#"{
            "mcpServers": {
                "issues": {
                    "url": "https://issues.example/mcp",
                    "headers": {"Authorization": "Bearer ${ISSUES_TOKEN}"}
                },
                "project-docs": {
                    "command": "/opt/bruk-demo/bin/docs-mcp",
                    "args": ["--folder", "docs"],
                    "env": {"LOG_LEVEL": "${LOG_LEVEL}"}
                }
            }
        }"#,
        )
        .expect("valid sample MCP configuration");
        let issues = servers
            .iter()
            .find(|s| s.name == "issues")
            .expect("sample issue tracker");
        let trusted = TrustedChatServer::new(
            issues,
            &["get_issue", "list_issues"],
            &["create_issue", "update_issue"],
        )
        .expect("valid sample tool names");
        Some(Self {
            project: project.name.clone(),
            chat_trust: ChatMcpTrust::from([(issues.name.clone(), trusted)]),
            state: ProjectMcpState::Loaded(ProjectMcpConfig {
                file: ProjectMcpFile::AgentsMcpConfig,
                servers,
                invalid,
            }),
            ..Self::default()
        })
    }
}

impl ProjectSettingsState {
    /// Both the MCP servers and Environment tabs show the same definitions.
    pub(crate) fn mcp_view(&self, core: &Core) -> ProjectMcpView {
        let name = core.selected_project_name();
        if let Some(sample) = &self.demo_mcp
            && sample.project == name
        {
            return sample.clone();
        }
        let Some(root) = core.project_root_by_name(&name) else {
            return ProjectMcpView::default();
        };
        let state = if core.using_sample_projects {
            ProjectMcpState::Absent
        } else {
            load_project_mcp(&root)
        };
        ProjectMcpView {
            path: state.file().map(|file| root.join(file.relative_path())),
            state,
            errors: self.mcp_server_errors_for(&name),
            chat_trust: self
                .project_settings
                .get(&name)
                .map(|s| s.chat_mcp_trust.clone())
                .unwrap_or_default(),
            project: name,
        }
    }
}

/// Resolve the same agents that the chat picker offers. Snapshot them when
/// opening the review so saving never grants access to a later definition.
pub fn chat_mcp_agents(project: &str) -> Vec<ChatMcpAgent> {
    if project_settings().with_untracked(|settings| {
        settings
            .demo_mcp
            .as_ref()
            .is_some_and(|demo| demo.project == project)
    }) {
        return vec![ChatMcpAgent {
            canonical_id: "project/planning".into(),
            name: "Planning".into(),
            definition: "sample-planning".into(),
            servers: vec!["issues".into()],
            tools: factory_module_api::agent::ToolPolicy::new(
                ["mcp__issues__create_issue", "mcp__issues__update_issue"],
                Vec::<String>::new(),
            ),
        }];
    }
    crate::workflows_overview::workflows().with_untracked(|state| {
        let Some(catalog) = state.catalogs.get(project) else {
            return Vec::new();
        };
        catalog
            .effective_agents()
            .into_iter()
            .filter_map(|def| catalog.resolve_agent(&def.canonical_id()).ok())
            .filter_map(|agent| catalog.chat_mcp_agent(&agent))
            .collect()
    })
}

pub fn project_mcp_view() -> ProjectMcpView {
    core().with(|core| project_settings().with(|settings| settings.mcp_view(core)))
}

/// Ask only the reviewed endpoint for its tools. Keep credentials on the worker and
/// invalidate the answer when the review closes or switches projects.
pub fn list_chat_mcp_tools(
    project: &str,
    server: &McpServerDef,
    cancel: CancellationToken,
    done: impl FnOnce(Result<Vec<ListedTool>, String>) + 'static,
) {
    let context = core().with_untracked(|core| {
        let id = core.project_id_by_name(project)?;
        if core.selected_project_name() != project {
            return None;
        }
        let root = core.project_root_by_name(project)?;
        let (vars, path) = project_settings().with_untracked(|state| {
            let settings = state.project_settings.get(project);
            (
                core.agent_env(settings),
                core.path_lookup
                    .command_path(settings.is_none_or(|s| s.inherit_host_path)),
            )
        });
        Some((id, root, vars, path))
    });
    let Some((id, root, vars, path)) = context else {
        return done(Err(
            "Open this project's settings outside Demo Mode to connect to it.".into(),
        ));
    };
    let resolver = secrets().with_untracked(|s| s.secret_resolver.clone());
    let server = server.clone();
    let worker = cancel.clone();
    run_in_background(
        "listing MCP tools",
        move || {
            TrustedChatServer::check_server(&server)?;
            if !load_project_mcp(&root)
                .config()
                .is_some_and(|config| config.servers.contains(&server))
            {
                return Err(
                    "The server definition changed. Reopen MCP servers to review it.".to_owned(),
                );
            }
            let names = server.env_references();
            let resolved = resolver.resolve_for_mcp(id, &names, &worker);
            if !resolved.failures.is_empty() {
                return Err(
                    "Couldn't read the server's credentials. Check Project Settings › Environment."
                        .to_owned(),
                );
            }
            let mut env = factory_modules::SessionEnvironment::from_resolved(&resolved);
            for (key, value) in vars {
                if names.iter().any(|n| n.eq_ignore_ascii_case(&key))
                    && key != factory_types::SSH_AUTH_SOCK_ENV
                    && !env.stripped().contains(&key)
                    && !env.secret_names().any(|n| n.eq_ignore_ascii_case(&key))
                {
                    env = env.with_plain_var(key, value);
                }
            }
            let env = env.agent_env();
            for name in names {
                if !server.has_fallback(&name)
                    && !env
                        .iter()
                        .any(|(key, value)| key.eq_ignore_ascii_case(&name) && !value.is_empty())
                {
                    return Err(format!(
                        "Set {name} in Project Settings › Environment before loading tools."
                    ));
                }
            }
            let path = matches!(server.transport, McpTransport::Stdio { .. })
                .then(|| path.resolve().login_shell)
                .flatten();
            let config = server.for_session(&env);
            let tools =
                factory_modules::mcp_discovery::list_tools(&config.transport, &root, path, &worker)
                    .map_err(str::to_owned)?;
            let redactor = resolved.build_redactor();
            if tools.iter().any(|t| redactor.redact(&t.name) != t.name) {
                return Err("The server returned a tool name containing a secret.".to_owned());
            }
            Ok(tools)
        },
        move |answer| {
            if !cancel.is_cancelled() {
                done(flatten_worker_result(answer));
            }
        },
    );
}

/// Save the exact definition the user reviewed, never a re-read of a changed file.
pub fn set_chat_mcp_trust(project: &str, name: &str, trust: Option<TrustedChatServer>) {
    core().with_untracked(|core| {
        if core.selected_project_name() != project {
            return;
        }
        project_settings().update(|settings| {
            let servers = match &mut settings.demo_mcp {
                Some(sample) if sample.project == project => &mut sample.chat_trust,
                _ => &mut settings.ensure_project_settings_mut(core).chat_mcp_trust,
            };
            if let Some(trust) = trust {
                servers.insert(name.to_owned(), trust);
            } else {
                servers.remove(name);
            }
            settings.project_settings_error = None;
            settings.persist_active_project_settings(core);
        });
    });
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
