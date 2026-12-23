//! The Context panel of the agent editor: about how many tokens the agent's instructions have, and
//! which bases, files and skills they're from. The numbers are Bruk's own estimate of what it puts
//! together before anything is sent. Chats shows what a provider reported instead.

use factory_store::{
    self as store,
    agent_editor::{self as model, AgentEstimate, EstimateStatus, OpenAgent},
};
use factory_ui_common::{
    context::{
        self, ContextControl, ContextIds, Usage, UsageRow, compact_tokens, grouped_tokens, note,
        share_of, usage_summary, usage_table,
    },
    controls::{button, number_input},
    settings_form::secondary_button,
};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::instructions::{InstructionProblem, InstructionSource};
use nsh_core::prelude::*;

use super::read;

const IDS: ContextIds = ContextIds {
    button: "agent-context-btn",
    meter: "agent-context-meter",
    panel: "agent-context-panel",
    close: "agent-context-close",
};

/// The kinds of sources, in the order their text comes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Own,
    Bases,
    Files,
    Skills,
    Repository,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Own,
        Self::Bases,
        Self::Files,
        Self::Skills,
        Self::Repository,
    ];

    fn slug(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Bases => "bases",
            Self::Files => "files",
            Self::Skills => "skills",
            Self::Repository => "repository",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Own => "This agent",
            Self::Bases => "Base agents",
            Self::Files => "Included files",
            Self::Skills => "Skills",
            Self::Repository => "Repository's skill list",
        }
    }

    fn icon(self) -> icons::ContextSlice {
        match self {
            Self::Own => icons::ContextSlice::Prompt,
            Self::Bases => icons::ContextSlice::Agents,
            Self::Files => icons::ContextSlice::Memory,
            Self::Skills => icons::ContextSlice::Skills,
            Self::Repository => icons::ContextSlice::Other,
        }
    }

    fn of(source: &InstructionSource, own: &str) -> Self {
        match source {
            InstructionSource::Agent { canonical_id, .. } if canonical_id == own => Self::Own,
            InstructionSource::Agent { .. } => Self::Bases,
            InstructionSource::File { .. } => Self::Files,
            InstructionSource::Skill { .. } => Self::Skills,
            InstructionSource::RepositorySkills => Self::Repository,
        }
    }
}

/// One source in the details.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    name: String,
    /// More about it: its id, or which agent includes it.
    detail: String,
    tokens: usize,
    /// Its part of the preview. A source without one says why in `problem` or `detail`.
    part: Option<usize>,
    problem: Option<String>,
}

/// The sources of one kind, the largest first. Those that are missing come last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Group {
    kind: Kind,
    tokens: usize,
    rows: Vec<Row>,
}

pub(super) fn source_name(source: &InstructionSource) -> String {
    match source {
        InstructionSource::Agent { name, .. } | InstructionSource::Skill { name, .. } => {
            name.clone()
        }
        InstructionSource::File { path, .. } => path.clone(),
        InstructionSource::RepositorySkills => "Names and descriptions".to_owned(),
    }
}

fn groups(estimate: &AgentEstimate) -> Vec<Group> {
    let own = &estimate.agent.canonical_id;
    let detail = |source: &InstructionSource| match source {
        InstructionSource::Agent { canonical_id, .. }
        | InstructionSource::Skill { canonical_id, .. } => canonical_id.clone(),
        InstructionSource::File { agent, .. } if agent == own => String::new(),
        InstructionSource::File { agent, .. } => {
            format!("Included by {}", model::agent_name(agent))
        }
        InstructionSource::RepositorySkills => {
            "The agent reads a skill's text when it needs it".to_owned()
        }
    };
    let mut all: Vec<Group> = Kind::ALL
        .map(|kind| Group {
            kind,
            tokens: 0,
            rows: Vec::new(),
        })
        .into();
    let mut add = |kind: Kind, row: Row| {
        if let Some(group) = all.iter_mut().find(|group| group.kind == kind) {
            group.tokens += row.tokens;
            group.rows.push(row);
        }
    };
    for part in &estimate.parts {
        let row = Row {
            name: source_name(&part.source),
            detail: detail(&part.source),
            tokens: part.tokens,
            part: Some(part.index),
            problem: None,
        };
        add(Kind::of(&part.source, own), row);
    }
    for source in &estimate.empty {
        let kind = Kind::of(source, own);
        if kind == Kind::Own {
            continue;
        }
        let row = Row {
            name: source_name(source),
            detail: "Has no text, so it adds nothing".to_owned(),
            tokens: 0,
            part: None,
            problem: None,
        };
        add(kind, row);
    }
    let missing = |name: String, why: String| Row {
        name,
        detail: String::new(),
        tokens: 0,
        part: None,
        problem: Some(why),
    };
    for problem in &estimate.problems {
        match problem {
            InstructionProblem::Base(err) => add(
                Kind::Bases,
                missing("Missing base".to_owned(), format!("{err}.")),
            ),
            InstructionProblem::UnknownSkill(skill) => add(
                Kind::Skills,
                missing(
                    skill.clone(),
                    "Missing: it isn't in this project's catalog.".to_owned(),
                ),
            ),
            InstructionProblem::File { path, error, .. } => add(
                Kind::Files,
                missing(path.clone(), format!("Not included: {error}.")),
            ),
        }
    }
    for warning in &estimate.warnings {
        add(
            Kind::Repository,
            missing("Left out of the list".to_owned(), warning.clone()),
        );
    }
    for group in &mut all {
        group
            .rows
            .sort_by_key(|row| (row.problem.is_some(), std::cmp::Reverse(row.tokens)));
    }
    all.retain(|group| !group.rows.is_empty());
    all
}

/// What isn't in the count, and why.
fn uncounted(estimate: &AgentEstimate) -> Vec<(&'static str, String)> {
    let agent = &estimate.agent;
    let mut all = Vec::new();
    if !agent.subagents.is_empty() {
        let names: Vec<String> = agent
            .subagents
            .iter()
            .map(|reference| model::agent_name(reference))
            .collect();
        all.push((
            "Subagents",
            format!(
                "{} get their own instructions when they're started.",
                names.join(", ")
            ),
        ));
    }
    let provider = store::agent_label(&model::agent_provider());
    all.push(if agent.include_repo_instructions {
        (
            "Repository instructions",
            format!(
                "{provider} reads files such as AGENTS.md and CLAUDE.md itself, so Bruk doesn't \
                 know their size."
            ),
        )
    } else {
        (
            "Repository instructions",
            "Turned off for this agent, so files such as AGENTS.md and CLAUDE.md are left out."
                .to_owned(),
        )
    });
    all.push((
        "Added by the provider",
        format!(
            "{provider}'s own system prompt, and the descriptions of its tools and of MCP servers."
        ),
    ));
    all
}

fn usage(open: &OpenAgent, budget: Option<u32>) -> Usage {
    Usage {
        name: "Instruction budget".to_owned(),
        used: open.estimate().map_or(0, |estimate| estimate.total()) as u64,
        limit: budget.map(u64::from),
    }
}

/// The control in the header, which has the estimate on it with the panel closed too.
pub(super) fn control(focus: ElementRef) -> impl IntoElement {
    let control = || {
        model::with_agent_editor(|open| {
            let budget = store::agent_editor::instruction_budget();
            let usage = usage(open, budget);
            let counted = open.estimate().is_some();
            let status = open.status();
            let updating = status == EstimateStatus::Updating;
            let failed = matches!(status, EstimateStatus::Failed(_));
            let text = match (counted && !failed, usage.limit) {
                (false, _) => "Context".to_owned(),
                (true, None) => format!("≈ {}", compact_tokens(usage.used)),
                (true, Some(limit)) => format!(
                    "≈ {} / {}",
                    compact_tokens(usage.used),
                    compact_tokens(limit)
                ),
            };
            let mut label = "Context".to_owned();
            if failed {
                label.push_str(", the estimate failed");
            } else if counted {
                let of = match usage.limit {
                    Some(_) => format!("{} of the budget", usage.total_label()),
                    None => usage.total_label(),
                };
                label.push_str(&format!(", about {of}"));
                if updating {
                    label.push_str(", updating");
                }
            }
            ContextControl {
                gauge: usage.limit.is_some() && counted && !failed,
                usage,
                text,
                label,
            }
        })
        .unwrap_or_else(|| ContextControl {
            usage: Usage {
                name: "Instruction budget".to_owned(),
                used: 0,
                limit: None,
            },
            text: "Context".to_owned(),
            label: "Context".to_owned(),
            gauge: false,
        })
    };
    context::context_button(
        IDS,
        control,
        || model::with_agent_editor(|open| open.context_open).unwrap_or_default(),
        toggle,
        Some(focus),
    )
}

fn toggle() {
    model::update_agent_view(|open| open.context_open = !open.context_open);
}

pub(super) fn panel(stacked: Signal<bool>, focus: ElementRef) -> impl IntoElement {
    let body = view()
        .gap(px(14.0))
        .child(status_line())
        .child(dynamic(summary))
        .child(budget_field())
        .child(dynamic(breakdown))
        .child(
            view().flex_row().flex_wrap().gap(px(8.0)).child(
                secondary_button("Refresh".to_owned(), model::refresh_agent_estimate)
                    .test_id("agent-context-refresh")
                    .accessibility_label("Read the project's agents, skills and files again"),
            ),
        );
    context::context_panel(
        stacked,
        IDS,
        "Context",
        "Hide Context",
        toggle,
        Some(focus),
        body,
    )
}

fn status_line() -> impl IntoElement {
    let status = read(|open| Some(open.status()));
    dynamic(move || {
        let (words, wrong) = match status.get()? {
            EstimateStatus::Ready => return None,
            EstimateStatus::Updating => ("Updating…".to_owned(), false),
            EstimateStatus::Empty => (
                "This agent has no instructions yet, and gets none from a base, file or skill."
                    .to_owned(),
                false,
            ),
            EstimateStatus::Partial => (
                "Incomplete. Something this agent names is missing, and isn't counted.".to_owned(),
                true,
            ),
            EstimateStatus::Failed(reason) => (
                format!("Bruk couldn't count the tokens: {reason}. You can still edit and save."),
                true,
            ),
        };
        Some(
            text(words)
                .test_id("agent-context-status")
                .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                .shrink_and_wrap()
                .selectable(true)
                .text_size(px(12.0))
                .text_color(if wrong {
                    palette::warning_text()
                } else {
                    palette::text_subdued()
                }),
        )
    })
}

fn summary() -> Option<View> {
    let budget = model::instruction_budget();
    let usage =
        model::with_agent_editor(|open| open.estimate().is_some().then(|| usage(open, budget)))??;
    let detail = match usage.limit {
        Some(limit) => format!(
            "{} of the instruction budget",
            match share_of(usage.used, limit) {
                share if share.is_empty() => "0%".to_owned(),
                share => share,
            }
        ),
        None => String::new(),
    };
    let mut all = view().gap(px(8.0)).child(usage_summary(
        "agent-context-total",
        usage.limit.map(|_| "agent-context-budget-meter"),
        &usage,
        &detail,
    ));
    if let Some(limit) = usage.limit
        && usage.used > limit
    {
        all = all.child(
            text(format!(
                "Over the instruction budget by about {} tokens. You can still save.",
                grouped_tokens(usage.used - limit)
            ))
            .test_id("agent-budget-warning")
            .role(AccessibilityRole::Alert)
            .shrink_and_wrap()
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::warning_text()),
        );
    }
    Some(
        all.child(
            note(
                "Estimated here with o200k_base, for the instructions Bruk starts this agent with. \
                 The model and provider can count differently, and messages and tools add more \
                 later.",
            )
            .test_id("agent-context-method")
            .shrink_and_wrap(),
        ),
    )
}

fn budget_field() -> impl IntoElement {
    let budget = computed(model::instruction_budget);
    view()
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text("Instruction budget")
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    number_input("Instruction budget in tokens")
                        .test_id("agent-context-budget")
                        .min(0.0)
                        .max(f64::from(u32::MAX))
                        .step(500.0)
                        .placeholder("None")
                        .value(move || budget.get().map(f64::from))
                        .on_change(|next: &Option<f64>| {
                            model::set_instruction_budget(
                                next.map(|tokens| tokens.round() as u32),
                            );
                        }),
                ),
        )
        .child(
            note("In tokens, for every agent of this project. It only warns, and isn't a model's limit.")
                .shrink_and_wrap(),
        )
}

fn breakdown() -> Option<View> {
    let estimate = model::with_agent_editor(|open| open.estimate().cloned())??;
    let total = estimate.total() as u64;
    let groups = groups(&estimate);
    let mut all = view().gap(px(14.0));
    if total > 0 {
        let mut rows: Vec<UsageRow> = groups
            .iter()
            .map(|group| UsageRow {
                id: group.kind.slug().to_owned(),
                icon: Some((
                    group.kind.icon(),
                    palette::context_slice_color(group.kind.icon()),
                )),
                name: group.kind.name().to_owned(),
                tokens: compact_tokens(group.tokens as u64),
                share: share_of(group.tokens as u64, total),
                total: false,
            })
            .collect();
        rows.push(UsageRow {
            id: "total".to_owned(),
            icon: None,
            name: "Total".to_owned(),
            tokens: compact_tokens(total),
            share: "100%".to_owned(),
            total: true,
        });
        all = all.child(usage_table(
            "agent-context-table",
            "Estimated instructions by source",
            "Source",
            52.0,
            rows,
        ));
    }
    for group in groups {
        all = all.child(group_details(group, total));
    }
    let mut left_out = view()
        .test_id("agent-context-uncounted")
        .gap(px(8.0))
        .child(
            text("Not counted")
                .role(AccessibilityRole::Header)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    for (name, why) in uncounted(&estimate) {
        left_out = left_out.child(
            view()
                .gap(px(1.0))
                .child(
                    text(name)
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                )
                .child(note(why).shrink_and_wrap()),
        );
    }
    Some(all.child(left_out))
}

/// Which kinds of sources people closed, for as long as Bruk is open.
#[derive(Clone, Default, PartialEq)]
struct Closed(Vec<&'static str>);

fn group_details(group: Group, total: u64) -> impl IntoElement {
    let slug = group.kind.slug();
    let open = computed(move || global::<Closed>().with(|closed| !closed.0.contains(&slug)));
    let name = format!("{} · {}", group.kind.name(), group.rows.len());
    let rows = group.rows;
    view()
        .test_id(&format!("agent-context-{slug}"))
        .gap(px(4.0))
        .child(
            button()
                .test_id(&format!("agent-context-{slug}-toggle"))
                .accessibility_label(name.clone())
                .expanded(move || Some(open.get()))
                .on_press(move || {
                    global::<Closed>().update(|closed| {
                        if closed.0.contains(&slug) {
                            closed.0.retain(|other| *other != slug);
                        } else {
                            closed.0.push(slug);
                        }
                    });
                })
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(dynamic(move || {
                    if open.get() {
                        icons::chevron_down(palette::text_muted())
                    } else {
                        icons::chevron_right(palette::text_muted())
                    }
                }))
                .child(
                    text(name)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(when(
            move || open.get(),
            move || {
                let mut list = view().gap(px(2.0));
                for (index, row) in rows.iter().enumerate() {
                    list = list.child(source_row(slug, index, row.clone(), total));
                }
                list
            },
        ))
}

fn source_row(slug: &str, index: usize, row: Row, total: u64) -> AnyElement {
    let Row {
        name,
        detail,
        tokens,
        part,
        problem,
    } = row;
    let id = format!("agent-source-{slug}-{index}");
    let mut words = view().flex_1().min_w(px(0.0)).gap(px(1.0)).child(
        text(name.clone())
            .shrink_and_wrap()
            .text_size(px(12.0))
            .text_color(palette::text_primary()),
    );
    if !detail.is_empty() {
        words = words.child(note(detail).shrink_and_wrap());
    }
    if let Some(problem) = &problem {
        words = words.child(
            text(problem.clone())
                .shrink_and_wrap()
                .text_size(px(11.5))
                .text_color(palette::warning_text()),
        );
    }
    let count = grouped_tokens(tokens as u64);
    let share = share_of(tokens as u64, total);
    let Some(part) = part else {
        return view()
            .test_id(&id)
            .flex_row()
            .px(px(7.0))
            .py(px(4.0))
            .child(words)
            .into_element();
    };
    let selected = read(move |open| open.preview_open && open.shown_part == Some(part));
    button()
        .test_id(&id)
        .accessibility_label(format!(
            "{name}, {count} tokens, {share}. Show it in the preview"
        ))
        .on_press(move || {
            model::update_agent_view(|open| {
                open.preview_open = true;
                open.shown_part = Some(part);
            });
        })
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(7.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(move || {
            if selected.get() {
                palette::card_selected_bg()
            } else {
                palette::transparent()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(words)
        .child(
            view()
                .flex_shrink_0()
                .items_end()
                .child(
                    text(count)
                        .tabular_nums()
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(share)
                        .tabular_nums()
                        .text_size(px(11.0))
                        .text_color(palette::text_subdued()),
                ),
        )
        .into_element()
}
