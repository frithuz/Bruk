//! MCP server UI shared by Project Settings › MCP servers, chats, workflow runs and the Inbox:
//! the servers in the project's MCP file (read-only), and the banner shown when a server
//! doesn't reach an agent.

use std::rc::Rc;

mod review;

use crate::controls::button;
use factory_config::display_with_tilde;
use factory_config::mcp::{McpProblem, McpServerDef, ProjectMcpFile, ProjectMcpState};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;

use factory_store::{self as store, McpServerError};
use factory_ui_kit::{icons, long_text::TextInRow, palette};

// --- Problem banner ---------------------------------------------------------------------

/// A button an MCP problem banner shows before its fix's: Start Without It, Start Without All of
/// Them, Leave It Out.
#[derive(Clone)]
pub struct McpBannerAction {
    pub label: &'static str,
    pub test_id: &'static str,
    pub on_press: Rc<dyn Fn()>,
}

/// A banner for an MCP server that didn't reach the agent: what went wrong and a button that
/// takes the user to the fix. Red when it stopped the step or turn, amber otherwise.
pub fn mcp_problem_banner(problem: McpProblem, project_name: Option<String>) -> View {
    mcp_problem_banner_with(problem, project_name, Vec::new())
}

/// [`mcp_problem_banner`] with `actions` before the fix.
pub fn mcp_problem_banner_with(
    problem: McpProblem,
    project_name: Option<String>,
    actions: Vec<McpBannerAction>,
) -> View {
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
    for action in actions {
        let on_press = action.on_press;
        row = row.child(banner_button(action.test_id, action.label, move || {
            on_press()
        }));
    }
    if let Some(label) = problem.fix.button_label() {
        let fix = problem.fix.clone();
        row = row.child(banner_button("mcp-problem-fix", label, move || {
            store::apply_mcp_fix(project_name.as_deref(), &fix)
        }));
    }
    row
}

fn banner_button(
    test_id: &str,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_press)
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
        )
}

// --- Project Settings › MCP servers -------------------------------------------------------

/// The MCP servers tab: the servers in the project's MCP file, as the file defines them. Bruk
/// doesn't change the file; the Open button hands it to the user's editor.
pub fn project_mcp_tab() -> impl IntoElement {
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(move || {
                let mcp = store::project_mcp_view();
                let description = if mcp.path.is_none() && mcp.state.file().is_some() {
                    "Choose Review tools to try the read-only chat settings. These sample servers only appear in Demo Mode. Changes reset when you leave Demo Mode."
                } else {
                    "Servers agents get in workflow steps and chats, from the repository's MCP file. Edit the file to change them. Each step and chat reads the file from its own working directory, so a branch's changes apply on that branch."
                };
                let mut column = view().gap(px(18.0)).child(heading("MCP servers", description));
                if let ProjectMcpState::Invalid {
                    file,
                    message,
                    line,
                } = &mcp.state
                {
                    column = column.child(invalid_file_banner(*file, message, *line));
                }
                column.child(project_file_card(&mcp))
            })),
    )
}

/// A red banner for an MCP file that doesn't parse: which file, which line, and what's wrong.
fn invalid_file_banner(file: ProjectMcpFile, message: &str, line: Option<usize>) -> View {
    let heading = match line {
        Some(line) => format!("{}, line {line}", file.relative_path()),
        None => file.relative_path().to_owned(),
    };
    view()
        .test_id("ps-mcp-file-error")
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::pill_error_border())
        .bg(palette::pill_error_bg())
        .child(icons::alert_circle(palette::pill_error_text()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(heading)
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                )
                .child(
                    text(format!(
                        "The file {message}. Fix it in the repository; until then none of its servers load."
                    ))
                    .selectable(true)
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
                ),
        )
}

fn project_file_card(mcp: &store::ProjectMcpView) -> View {
    let mut header = view()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text("Project servers")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(file_caption(mcp))
                        .test_id("ps-mcp-file-path")
                        .selectable(true)
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        );
    if mcp.path.is_some() {
        header = header.child(small_button(
            "ps-mcp-open-file",
            "Open",
            "Open the MCP file",
            store::open_project_mcp_file,
        ));
    }
    let mut card = card().child(header);

    match &mcp.state {
        ProjectMcpState::Absent => {
            card = card.child(divider()).child(note_row(
                "This project doesn't track any MCP servers. Add .agents/mcp_config.json (or .mcp.json) to the repository to give every developer's agents the same servers.",
            ));
        }
        // The banner above says what's wrong.
        ProjectMcpState::Invalid { .. } => {}
        ProjectMcpState::Loaded(config) => {
            if config.servers.is_empty() && config.invalid.is_empty() {
                card = card
                    .child(divider())
                    .child(note_row("The file declares no servers."));
            }
            for server in &config.servers {
                let errors: Vec<&McpServerError> = mcp
                    .errors
                    .iter()
                    .filter(|e| e.server == server.name)
                    .collect();
                card = card
                    .child(divider())
                    .child(server_row(server, &errors, mcp));
            }
            for entry in &config.invalid {
                card = card.child(divider()).child(problem_row(&format!(
                    "'{}' can't be used: {}",
                    entry.name, entry.reason
                )));
            }
        }
    }
    for name in mcp.chat_trust.keys() {
        if !mcp.state.config().is_some_and(|config| {
            config
                .servers
                .iter()
                .any(|s| &s.name == name && !s.disabled)
        }) {
            card = card.child(divider()).child(
                view()
                    .flex_row()
                    .items_center()
                    .px(px(16.0))
                    .py(px(8.0))
                    .gap(px(8.0))
                    .child(
                        text(format!(
                            "{name} has saved trust but is missing or disabled here."
                        ))
                        .text_size(px(12.0)),
                    )
                    .child(revoke_trust(&mcp.project, name)),
            );
        }
    }
    card
}

/// Where the file is (the home folder written as `~`), or that there isn't one.
fn file_caption(mcp: &store::ProjectMcpView) -> String {
    match &mcp.path {
        Some(path) => display_with_tilde(path),
        None if mcp.state.file().is_some() => "Demo Mode · Sample configuration".to_owned(),
        None => "No .agents/mcp_config.json or .mcp.json".to_owned(),
    }
}

/// One server as the file defines it: its name, how it's reached, its env variables or headers
/// (values only where they're written with `${VAR}`), whether it's disabled, and the last error
/// each agent reported for it.
fn server_row(
    server: &McpServerDef,
    errors: &[&McpServerError],
    mcp: &store::ProjectMcpView,
) -> View {
    // A long name is cut with an ellipsis beside its transport and Disabled, which stay whole.
    let mut title = view()
        .test_id(&format!("ps-mcp-server-title-{}", server.name))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            text(server.name.clone())
                .test_id(&format!("ps-mcp-server-name-{}", server.name))
                .shrink_and_truncate()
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
            text(server.transport.kind_label())
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(palette::text_muted()),
        );
    if server.disabled {
        title = title.child(
            text("Disabled")
                .test_id("ps-mcp-server-disabled")
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(palette::subtle_surface_bg())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        );
    }
    let mut details = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(3.0))
        .child(title)
        .child(
            text(server.transport.summary())
                .selectable(true)
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        );
    let values = server.transport.named_values();
    if !values.is_empty() {
        let label = server.transport.named_values_label();
        let separator = if label == "headers" { ": " } else { "=" };
        let mut lines = view().flex_1().min_w(px(0.0)).gap(px(1.0));
        for (name, value) in values {
            lines = lines.child(
                text(format!(
                    "{name}{separator}{}",
                    value.unwrap_or(HIDDEN_VALUE)
                ))
                .selectable(true)
                .app_class("font-mono")
                .text_size(px(11.0))
                .text_color(palette::text_secondary()),
            );
        }
        details = details.child(
            view()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    text(label)
                        .w(px(52.0))
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                )
                .child(lines),
        );
    }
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
    if !server.disabled {
        details = details.child(chat_trust(server, mcp));
    }
    for error in errors {
        details = details.child(server_error(error));
    }
    view()
        .test_id(&format!("ps-mcp-server-row-{}", server.name))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(9.0))
        .child(details)
}

fn revoke_trust(project: &str, name: &str) -> impl IntoElement + use<> {
    let project = project.to_owned();
    let name = name.to_owned();
    banner_button(
        &format!("ps-mcp-revoke-{name}"),
        "Stop trusting",
        move || store::set_chat_mcp_trust(&project, &name, None),
    )
}

fn chat_trust(server: &McpServerDef, mcp: &store::ProjectMcpView) -> View {
    let saved = mcp.chat_trust.get(&server.name);
    let current = saved.filter(|t| t.matches(server));
    let status = match (current, saved) {
        (Some(_), _) => "Trusted for read-only chats",
        (None, Some(_)) => "Server changed. Review again for read-only chats.",
        _ => "Off in read-only chats",
    };
    let editing = signal(false);
    let mut row = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            text(status)
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        )
        .child(banner_button(
            &format!("ps-mcp-review-{}", server.name),
            "Review tools",
            move || editing.set(!editing.get_untracked()),
        ));
    if saved.is_some() {
        row = row.child(revoke_trust(&mcp.project, &server.name));
    }
    let server = server.clone();
    let project = mcp.project.clone();
    let current = current.cloned();
    let sample = mcp.sample_tools(&server.name);
    let mut settings = view().mt(px(4.0)).gap(px(6.0)).child(row);
    if let Some(trust) = &current
        && trust.agent_write_count() > 0
    {
        settings = settings.child(
            text(format!(
                "Saved agent exceptions · {}",
                trust.agent_write_count()
            ))
            .text_size(px(11.5))
            .text_color(palette::text_secondary()),
        );
    }
    settings.child(when(
        move || editing.get(),
        move || {
            review::form(
                server.clone(),
                project.clone(),
                current.as_ref(),
                sample.clone(),
            )
        },
    ))
}

/// How a value written out in the file (not with `${VAR}`) shows: it may be a token.
const HIDDEN_VALUE: &str = "•••";

/// The last time an agent failed to start the server, and why.
fn server_error(error: &McpServerError) -> View {
    view()
        .test_id("ps-mcp-server-error")
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .mt(px(3.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(palette::pill_error_bg())
        .child(icons::alert_circle(palette::pill_error_text()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.0))
                .child(
                    text(format!(
                        "{} couldn't start it · {}",
                        store::agent_label(&error.provider),
                        ago(error.at)
                    ))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::pill_error_text()),
                )
                .child(
                    text(format!(
                        "{} ({})",
                        sentence_case(&error.reason),
                        error.context
                    ))
                    .selectable(true)
                    .text_size(px(11.5))
                    .text_color(palette::text_primary()),
                ),
        )
}

/// "just now", "5 min ago", "3 h ago", "2 d ago" since a unix timestamp.
fn ago(at: i64) -> String {
    ago_at(at, current_unix_seconds())
}

/// [`ago`] as of `now`, a unix timestamp.
fn ago_at(at: i64, now: i64) -> String {
    let elapsed = now.saturating_sub(at).max(0);
    match elapsed {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", elapsed / 60),
        3600..86_400 => format!("{} h ago", elapsed / 3600),
        _ => format!("{} d ago", elapsed / 86_400),
    }
}

fn sentence_case(fragment: &str) -> String {
    let mut chars = fragment.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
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

fn small_button(
    test_id: &'static str,
    label: &'static str,
    accessibility_label: &'static str,
    on_press: fn(),
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(accessibility_label)
        .on_press(on_press)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ago_counts_whole_units_since_then() {
        let now = 1_700_000_000;
        for (elapsed, label) in [
            (0, "just now"),
            (59, "just now"),
            (60, "1 min ago"),
            (3_599, "59 min ago"),
            (3_600, "1 h ago"),
            (86_399, "23 h ago"),
            (86_400, "1 d ago"),
            (3 * 86_400, "3 d ago"),
            // A clock set back before then.
            (-60, "just now"),
        ] {
            assert_eq!(ago_at(now - elapsed, now), label, "{elapsed}");
        }
        // Times as far apart as there are don't overflow.
        assert_eq!(
            ago_at(i64::MIN, i64::MAX),
            format!("{} d ago", i64::MAX / 86_400)
        );
        assert_eq!(ago_at(i64::MAX, i64::MIN), "just now");
    }
}
