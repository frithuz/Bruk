//! Review a server without granting anything on discovery. The two sections
//! partition the tools, while the checkboxes control which ones are enabled.

use std::collections::{BTreeMap, BTreeSet};

use factory_config::mcp::{
    ChatMcpAgent, ChatToolEffect, McpServerDef, McpTransport, TrustedChatServer,
};
use factory_secrets::CancellationToken;
use factory_store::{self as store, ListedTool};
use factory_ui_kit::palette;
use nsh_core::prelude::*;

use super::banner_button;
use crate::controls::checkbox;
use ChatToolEffect::{Mutation, ReadOnly};

#[derive(Clone, Copy)]
struct Draft {
    groups: Signal<BTreeMap<String, ChatToolEffect>>,
    selected: Signal<BTreeSet<String>>,
    agents: Signal<Vec<ChatMcpAgent>>,
    /// (agent id, tool) pairs, always a subset of the enabled writes.
    writes: Signal<BTreeSet<(String, String)>>,
    pending: Signal<bool>,
    message: Signal<String>,
}

impl Draft {
    fn new(saved: Option<&TrustedChatServer>, server: &str, agents: Vec<ChatMcpAgent>) -> Self {
        let tools = saved.map(|s| s.tools().clone()).unwrap_or_default();
        let mut writes = BTreeSet::new();
        if let Some(saved) = saved {
            for agent in &agents {
                for tool in tools.keys() {
                    if saved.allows_agent_write(agent, server, tool) {
                        writes.insert((agent.canonical_id.clone(), tool.clone()));
                    }
                }
            }
        }
        Self {
            selected: signal(tools.keys().cloned().collect()),
            groups: signal(tools),
            agents: signal(agents),
            writes: signal(writes),
            pending: signal(false),
            message: signal(String::new()),
        }
    }

    /// Re-enabling a tool, even via Select all, never restores an exception.
    fn select(self, change: impl FnOnce(&mut BTreeSet<String>)) {
        self.selected.update(|selected| {
            change(selected);
            self.writes
                .update(|writes| writes.retain(|(_, tool)| selected.contains(tool)));
        });
    }

    fn loaded(self, result: Result<Vec<ListedTool>, String>) {
        self.pending.set(false);
        let tools = match result {
            Ok(tools) if tools.is_empty() => {
                self.message
                    .set("This server didn't list any tools.".into());
                return;
            }
            Ok(tools) => tools,
            Err(reason) => {
                self.message.set(reason);
                return;
            }
        };
        let known = self.groups.get_untracked();
        let groups: BTreeMap<_, _> = tools
            .into_iter()
            .map(|tool| {
                // A suggestion can never check a box or move an existing selection.
                let group = known.get(&tool.name).copied().unwrap_or(
                    if tool.read_only_hint == Some(true) {
                        ReadOnly
                    } else {
                        Mutation
                    },
                );
                (tool.name, group)
            })
            .collect();
        let removed = self
            .selected
            .with_untracked(|names| names.iter().any(|name| !groups.contains_key(name)));
        self.select(|names| names.retain(|name| groups.contains_key(name)));
        self.groups.set(groups);
        self.message.set(if removed {
            "Some previously selected tools are no longer listed. Saving will remove them.".into()
        } else {
            String::new()
        });
    }

    fn move_tool(self, name: &str, group: ChatToolEffect) {
        // In particular, changing a write to an automatic read requires opting in.
        self.select(|names| {
            names.remove(name);
        });
        self.groups.update(|groups| {
            groups.insert(name.to_owned(), group);
        });
    }

    fn save(self, project: &str, server: &McpServerDef) {
        let groups = self.groups.get_untracked();
        let selected = self.selected.get_untracked();
        if selected.is_empty() {
            return store::set_chat_mcp_trust(project, &server.name, None);
        }
        let (reads, changes): (Vec<_>, Vec<_>) = selected
            .iter()
            .map(String::as_str)
            .partition(|name| groups.get(*name) == Some(&ReadOnly));
        match TrustedChatServer::new(server, &reads, &changes) {
            Ok(mut trust) => {
                self.agents.with_untracked(|agents| {
                    for (id, tool) in self.writes.get_untracked() {
                        if let Some(agent) = agents.iter().find(|a| a.canonical_id == id) {
                            trust.allow_agent_write(agent, &server.name, &tool);
                        }
                    }
                });
                store::set_chat_mcp_trust(project, &server.name, Some(trust))
            }
            Err(message) => self.message.set(message),
        }
    }
}

pub(super) fn form(
    server: McpServerDef,
    project: String,
    saved: Option<&TrustedChatServer>,
    sample: Option<Vec<ListedTool>>,
) -> View {
    let draft = Draft::new(saved, &server.name, store::chat_mcp_agents(&project));
    let local = matches!(server.transport, McpTransport::Stdio { .. });
    let mut panel = view().gap(px(8.0)).mt(px(4.0));
    if let Some(sample) = sample {
        draft.loaded(Ok(sample));
    } else if let Err(reason) = TrustedChatServer::check_server(&server) {
        return panel.child(
            text(reason)
                .text_size(px(12.))
                .text_color(palette::pill_warning_text()),
        );
    } else {
        let note = if local {
            "Listing tools starts this command in the project folder with its configured environment. It can change files or contact services at startup. Only start it if you trust it."
        } else {
            "Bruk will contact this URL with the configured headers to list tools. Check the address and credentials before connecting."
        };
        panel = panel.child(text(note).text_size(px(12.)).text_color(if local {
            palette::pill_warning_text()
        } else {
            palette::text_secondary()
        }));
        let cancel = CancellationToken::new();
        let closing = cancel.clone();
        cleanup(move || closing.cancel());
        let target = server.clone();
        let name = project.clone();
        let label = if local {
            "Start and list tools"
        } else {
            "Connect and list tools"
        };
        panel = panel.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    banner_button(&format!("ps-mcp-list-{}", server.name), label, move || {
                        if draft.pending.get_untracked() {
                            return;
                        }
                        draft.pending.set(true);
                        draft.message.set(String::new());
                        store::list_chat_mcp_tools(&name, &target, cancel.clone(), move |result| {
                            draft.loaded(result)
                        });
                    })
                    .disabled(move || draft.pending.get()),
                )
                .child(
                    text(move || {
                        if draft.pending.get() {
                            "Loading tools…"
                        } else {
                            ""
                        }
                    })
                    .text_size(px(12.))
                    .text_color(palette::text_muted()),
                ),
        );
    }
    if saved.is_some_and(|s| s.agent_write_count() > draft.writes.with_untracked(BTreeSet::len)) {
        panel = panel.child(
            text("An agent changed or is unavailable. Its previous exceptions are inactive and will be removed when you save.")
                .text_size(px(12.)).text_color(palette::pill_warning_text()),
        );
    }
    let editing = saved.is_some();
    let save = if editing {
        "Save changes"
    } else if local {
        "Trust command and save"
    } else {
        "Trust server and save"
    };
    panel
        .child(when(
            move || !draft.message.get().is_empty(),
            move || {
                text(move || draft.message.get())
                    .text_size(px(12.))
                    .text_color(palette::pill_warning_text())
            },
        ))
        .child(when(
            move || draft.groups.with(|groups| !groups.is_empty()),
            move || {
                let target = server.clone();
                let project = project.clone();
                let name = server.name.clone();
                let save_button = banner_button(
                    &format!("ps-mcp-save-{}", server.name),
                    save,
                    move || draft.save(&project, &target),
                )
                .disabled(move || {
                    draft.pending.get() || (!editing && draft.selected.with(BTreeSet::is_empty))
                });
                view()
                    .gap(px(8.))
                    .child(
                        text("Verify the suggested groups before saving. Unchecked tools in the two lists below stay blocked.")
                            .text_size(px(12.))
                            .text_color(palette::text_secondary()),
                    )
                    .child(dynamic(move || {
                        let groups = draft.groups.get();
                        view()
                            .gap(px(10.))
                            .child(group(&name, ReadOnly, &groups, draft))
                            .child(group(&name, Mutation, &groups, draft))
                    }))
                    .child(agent_writes(server.name.clone(), draft))
                    .child(when(
                        move || editing && draft.selected.with(BTreeSet::is_empty),
                        || {
                            text("Saving with no tools selected will stop trusting this server.")
                                .text_size(px(12.))
                                .text_color(palette::pill_warning_text())
                        },
                    ))
                    .child(view().flex_row().child(save_button))
            },
        ))
}

fn group(
    server: &str,
    effect: ChatToolEffect,
    groups: &BTreeMap<String, ChatToolEffect>,
    draft: Draft,
) -> View {
    let (id, title, other, action) = match effect {
        ReadOnly => ("reads", "Read without asking", Mutation, "Move to changes"),
        Mutation => (
            "changes",
            "Ask before changes by default",
            ReadOnly,
            "Move to reads",
        ),
    };
    let names: Vec<String> = groups
        .iter()
        .filter(|(_, e)| **e == effect)
        .map(|(n, _)| n.clone())
        .collect();
    let mut header = view().flex_row().items_center().gap(px(8.)).child(
        text(title)
            .flex_1()
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    if !names.is_empty() {
        let members = names.clone();
        let total = names.len();
        let count = computed(move || {
            draft
                .selected
                .with(|set| members.iter().filter(|n| set.contains(*n)).count())
        });
        let all = move || count.get() == total;
        let toggle = names.clone();
        header = header
            .child(
                text(move || format!("{} of {total}", count.get()))
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            )
            .child(
                checkbox(all, move || {
                    let clear = count.get_untracked() == total;
                    draft.select(|selected| {
                        for name in &toggle {
                            if clear {
                                selected.remove(name);
                            } else {
                                selected.insert(name.clone());
                            }
                        }
                    });
                })
                .test_id(&format!("ps-mcp-{id}-all-{server}"))
                .accessibility_label(format!("Toggle all tools in {title}"))
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(move || if all() { "Deselect all" } else { "Select all" })
                        .text_size(px(12.))
                        .text_color(palette::text_primary()),
                ),
            );
    }
    let mut list = view()
        .gap(px(6.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(palette::subtle_surface_bg())
        .child(header);
    if names.is_empty() {
        return list.child(
            text("No tools in this group")
                .text_size(px(12.))
                .text_color(palette::text_muted()),
        );
    }
    for name in names {
        let key = name.clone();
        let checked = computed(move || draft.selected.with(|set| set.contains(&key)));
        let key = name.clone();
        let choice = checkbox(
            move || checked.get(),
            move || {
                draft.select(|set| {
                    if !set.insert(key.clone()) {
                        set.remove(&key);
                    }
                });
            },
        )
        .test_id(&format!("ps-mcp-{id}-{server}-{name}"))
        .accessibility_label(format!("{name} · {title}"))
        .flex_row()
        .flex_1()
        .min_w(px(0.))
        .items_center()
        .gap(px(8.))
        .child(
            text(name.clone())
                .app_class("font-mono")
                .text_size(px(12.))
                .text_color(palette::text_primary()),
        );
        list = list.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(choice)
                .child(banner_button(
                    &format!("ps-mcp-move-{server}-{name}"),
                    action,
                    move || draft.move_tool(&name, other),
                )),
        );
    }
    list
}

/// Keep automatic writes separate from the project-wide toggles. Only tools
/// explicitly named by this agent and enabled as changes are candidates.
fn agent_writes(server: String, draft: Draft) -> impl IntoElement {
    dynamic(move || {
        let groups = draft.groups.get();
        let selected = draft.selected.get();
        let changes: Vec<_> = selected
            .iter()
            .filter(|tool| groups.get(*tool) == Some(&Mutation))
            .collect();
        if changes.is_empty() {
            return view();
        }
        let mut section = view()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(palette::subtle_surface_bg())
            .child(
                text("Allow changes without asking")
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            );
        let agents = draft.agents.get_untracked();
        let eligible: Vec<_> = agents
            .iter()
            .filter_map(|agent| {
                let tools: Vec<_> = changes
                    .iter()
                    .copied()
                    .filter(|tool| agent.requests(&server, tool))
                    .collect();
                (!tools.is_empty()).then_some((agent, tools))
            })
            .collect();
        if eligible.is_empty() {
            return section.child(
                text(format!("To offer a tool here, name it in the agent’s tools.allow list, for example mcp__{server}__{}.", changes[0]))
                    .text_size(px(12.)).text_color(palette::text_secondary()));
        }
        section = section.child(
            text("When you select the agent in a read-only chat, it can use checked tools on any target the server account can access. All other enabled changes still ask, including calls by subagents.")
                .text_size(px(12.)).text_color(palette::text_secondary()));
        for (agent, tools) in eligible {
            section = section.child(
                text(format!("{} · {}", agent.name, agent.canonical_id))
                    .mt(px(4.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(12.))
                    .text_color(palette::text_primary()),
            );
            for tool in tools {
                let key = (agent.canonical_id.clone(), tool.clone());
                let toggle = key.clone();
                let checked = computed(move || draft.writes.with(|writes| writes.contains(&key)));
                section = section.child(
                    checkbox(
                        move || checked.get(),
                        move || {
                            draft.writes.update(|writes| {
                                if !writes.insert(toggle.clone()) {
                                    writes.remove(&toggle);
                                }
                            })
                        },
                    )
                    .test_id(&format!(
                        "ps-mcp-auto-{server}-{}-{tool}",
                        agent.canonical_id
                    ))
                    .accessibility_label(format!(
                        "Allow {} to use {tool} without asking",
                        agent.name
                    ))
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text(tool.clone())
                            .app_class("font-mono")
                            .text_size(px(12.))
                            .text_color(palette::text_primary()),
                    ),
                );
            }
        }
        section
    })
}
