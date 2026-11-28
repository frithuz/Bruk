//! MCP server UI shared by Project Settings › MCP servers, chats, workflow runs and the Inbox:
//! the servers in the project's MCP file, and the banner shown when a server doesn't reach an
//! agent.

use factory_config::mcp::{McpProblem, McpServerDef, ProjectMcpFile, ProjectMcpState};
use nsh_base::button;
use nsh_core::prelude::*;

use factory_store::{self as store, self};
use factory_ui_kit::{icons, palette};

// --- Problem banner ---------------------------------------------------------------------

/// A banner for an MCP server that didn't reach the agent: what went wrong and a button that
/// takes the user to the fix. Red when it stopped the step or turn, amber otherwise.
pub fn mcp_problem_banner(problem: McpProblem, project_name: Option<String>) -> View {
    let blocking = problem.blocking;
    let (bg, border, fg) = if blocking {
        (
            palette::pill_error_bg(),
            palette::pill_error_border(),
            palette::pill_error_text(),
        )
    } else {
        (
            palette::pill_warning_bg(),
            palette::pill_warning_border(),
            palette::pill_warning_text(),
        )
    };
    let heading = if blocking {
        "MCP server missing — stopped"
    } else {
        "MCP server missing"
    };
    let mut row = view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(icons::alert_circle(fg))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(heading)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg),
                )
                .child(
                    text(problem.title())
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    if let Some(label) = problem.fix.button_label() {
        let fix = problem.fix.clone();
        row = row.child(
            button()
                .test_id("mcp-problem-fix")
                .accessibility_label(label)
                .on_press(move || store::apply_mcp_fix(project_name.as_deref(), &fix))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text(label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );
    }
    row
}

// --- Project Settings › MCP servers -------------------------------------------------------

/// The MCP servers tab: the servers in the project's MCP file.
pub fn project_mcp_tab() -> impl IntoElement {
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(move || {
                let state = store::project_mcp_state();
                view()
                    .gap(px(18.0))
                    .child(heading(
                        "MCP servers",
                        "Servers agents get in workflow steps and chats, from the repository's MCP file. Each step and chat reads the file from its own working directory, so a branch's changes apply on that branch.",
                    ))
                    .child(project_file_card(&state))
            })),
    )
}

fn project_file_card(state: &ProjectMcpState) -> View {
    let mut card = card().child(
        view()
            .px(px(16.0))
            .py(px(10.0))
            .gap(px(2.0))
            .child(
                text("Project servers")
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            )
            .child(
                text(file_caption(state))
                    .app_class("font-mono")
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            ),
    );

    match state {
        ProjectMcpState::Absent => {
            card = card.child(divider()).child(note_row(
                "This project doesn't track any MCP servers. Add .agents/mcp_config.json (or .mcp.json) to the repository to give every developer's agents the same servers.",
            ));
        }
        ProjectMcpState::Invalid { message, .. } => {
            card = card.child(divider()).child(problem_row(&format!(
                "The file {message}. Fix it in the repository; until then none of its servers load."
            )));
        }
        ProjectMcpState::Loaded(config) => {
            if config.file == ProjectMcpFile::RootMcpJson {
                card = card.child(divider()).child(note_row(
                    "Antigravity only reads .agents/mcp_config.json; move the servers there to use them with every provider.",
                ));
            }
            if config.servers.is_empty() && config.invalid.is_empty() {
                card = card
                    .child(divider())
                    .child(note_row("The file declares no servers."));
            }
            for server in &config.servers {
                card = card.child(divider()).child(server_row(server));
            }
            for entry in &config.invalid {
                card = card.child(divider()).child(problem_row(&format!(
                    "'{}' can't be used: {}",
                    entry.name, entry.reason
                )));
            }
        }
    }
    card
}

fn file_caption(state: &ProjectMcpState) -> String {
    match state.file() {
        Some(ProjectMcpFile::AgentsMcpConfig) => ".agents/mcp_config.json".to_owned(),
        Some(ProjectMcpFile::RootMcpJson) => {
            ".mcp.json (no .agents/mcp_config.json in the repository)".to_owned()
        }
        None => "No .agents/mcp_config.json or .mcp.json".to_owned(),
    }
}

fn server_row(server: &McpServerDef) -> View {
    let mut details = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(2.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(server.name.clone())
                        .app_class("font-mono")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if server.disabled {
                            palette::text_muted()
                        } else {
                            palette::text_primary()
                        }),
                )
                .child(
                    text(if server.disabled {
                        format!("{} · off", server.transport.kind_label())
                    } else {
                        server.transport.kind_label().to_owned()
                    })
                    .text_size(px(10.5))
                    .text_color(palette::text_muted()),
                ),
        )
        .child(
            text(server.transport.summary())
                .app_class("font-mono")
                .truncate()
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        );
    let refs = server.env_references();
    if !refs.is_empty() {
        details = details.child(
            text(format!("Needs {}", refs.join(", ")))
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
        let app_inherited: Vec<&str> = refs
            .iter()
            .filter(|r| store::var_resolves_to_inherited_app_secret(r))
            .map(String::as_str)
            .collect();
        if !app_inherited.is_empty() {
            details = details.child(
                text(format!(
                    "Receives inherited app secret(s): {}",
                    app_inherited.join(", ")
                ))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::pill_warning_text()),
            );
        }
    }
    view()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(9.0))
        .child(details)
}

// --- Shared pieces -------------------------------------------------------------------------

fn heading(title: &'static str, subtitle: &'static str) -> impl IntoElement {
    view()
        .gap(px(3.0))
        .child(
            text(title)
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

fn card() -> View {
    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
}

fn divider() -> impl IntoElement {
    view().h(px(1.0)).w_full().bg(palette::divider_color())
}

fn note_row(message: &str) -> impl IntoElement {
    view().px(px(16.0)).py(px(10.0)).child(
        text(message.to_owned())
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
    )
}

fn problem_row(message: &str) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .bg(palette::pill_warning_bg())
        .child(icons::alert_circle(palette::pill_warning_text()))
        .child(
            text(message.to_owned())
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
}
