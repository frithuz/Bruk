use super::*;
use factory_workflows::{
    StepTranscriptEntry as Entry,
    output::{State, Stream},
    transcript::EntryId,
};
use nsh_base::{
    text_view,
    text_view::{MarkdownOptions, TextViewLinks},
};
use nsh_core::element::{ClipboardWrite, set_clipboard_text};
use store::tool_output::{
    self,
    reader::{self, CopyText},
};

mod pages;

fn explanation(state: State) -> String {
    match state {
        State::Complete => String::new(),
        State::Empty => "Completed with no output.".into(),
        State::Incomplete => "Incomplete output. Only part of the result was recorded.".into(),
        State::Expired { days } => format!("Output expired after {days} days."),
        State::Removed { at } => format!(
            "Output removed by the operator{}.",
            chrono::DateTime::from_timestamp(at, 0)
                .map(|t| t
                    .with_timezone(&chrono::Local)
                    .format(" on %b %-d, %Y")
                    .to_string())
                .unwrap_or_default()
        ),
        State::Unavailable => "Full output was never recorded.".into(),
        State::Unreadable => "Couldn’t read the saved output.".into(),
    }
}

async fn write(value: CopyText, notice: Signal<String>) {
    let status = if set_clipboard_text(value.text).await == ClipboardWrite::Failed {
        "Couldn’t copy to the clipboard."
    } else if value.partial {
        "Copied partial output."
    } else {
        "Copied."
    };
    notice.set(status.to_owned());
}

fn message(log: Log, value: String, markdown: bool) -> AnyElement {
    let notice = signal(String::new());
    let copy = Arc::new(value.clone());
    let mut col = view()
        .min_w(px(0.))
        .child(
            inspector::link("Copy", move || {
                let text = copy.clone();
                spawn(async move {
                    if let Some(value) = reader::copy_message(text).await {
                        write(value, notice).await;
                    } else {
                        notice.set("Couldn’t copy this message.".to_owned());
                    }
                });
            })
            .test_id("rp-copy-message")
            .element_ref(&log.keep_visible(element_ref())),
        )
        .child(text(move || notice.get()).text_color(palette::text_secondary()));
    col = if markdown {
        col.child(
            text_view()
                .markdown(Some(SharedString::from(value)))
                .options(|| MarkdownOptions {
                    math: false,
                    html: false,
                    ..Default::default()
                })
                .selectable(true)
                .links(TextViewLinks::Open),
        )
    } else {
        col.child(inspector::body(value).selectable(true))
    };
    col.into_element()
}

pub(super) fn details(log: Log, i: Address, key: Memo<Option<EntryKey>>) -> AnyElement {
    let page = log.page;
    let run = page.id.get_untracked();
    let changed = computed(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                let e = d.entries.get(i.get()?)?.get(r)?;
                (!matches!(e, Entry::ToolCall { .. })).then(|| {
                    (
                        e.record().map(|m| m.updated),
                        if let Entry::Subagent { run, .. } = e {
                            Some(run.status)
                        } else {
                            None
                        },
                    )
                })
            })
        })
    });
    let kind = dynamic(move || {
        let _ = key.get();
        let _ = changed.get();
        page.description.with_untracked(|d| {
            page.run.with_untracked(|r| {
                let loc = d.entries.get(i.get_untracked()?)?;
                let e = loc.get(r)?;
                let shell = r
                    .steps
                    .get(loc.row)
                    .is_some_and(|s| s.step_kind == "shell_command");
                Some(match e {
                    Entry::ToolCall { .. } => tool(log, i, &run, e.id(), shell),
                    Entry::AgentTurn {
                        body,
                        attempt_banner,
                        ..
                    } => {
                        let mut col = view().min_w(px(0.));
                        if let Some(b) = attempt_banner {
                            col = col
                                .child(inspector::label(b.summary.clone()))
                                .child(inspector::body(b.details.clone()).selectable(true));
                        }
                        col.child(message(log, body.clone(), true)).into_element()
                    }
                    Entry::Notice { message: s, .. }
                    | Entry::Failure { message: s, .. }
                    | Entry::UserSteering { message: s, .. } => message(log, s.clone(), false),
                    Entry::McpProblem { problem, .. } => {
                        factory_ui_common::mcp::mcp_problem_banner(
                            problem.clone(),
                            Some(r.project_name.clone()),
                        )
                        .into_element()
                    }
                    Entry::SecretProblem { problem, .. } => {
                        factory_ui_common::secrets::secret_problem_banner(
                            problem.clone(),
                            Some(r.project_name.clone()),
                        )
                        .into_element()
                    }
                    Entry::Subagent { run, .. } => {
                        message(log, format!("{}\n{}", run.task, run.report), false)
                    }
                    Entry::SubagentWait { wait, .. } => {
                        message(log, children::reports(r, loc, wait), false)
                    }
                })
            })
        })
    });
    view()
        .test_id("rp-open-entry")
        .min_w(px(0.))
        .mx(px(16.))
        .p(px(10.))
        .gap(px(6.))
        .bg(palette::card_inset_bg())
        .rounded(px(7.))
        .child(kind)
        .into_element()
}

fn preview(page: Page, i: Address) -> impl IntoElement {
    dynamic(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                let Entry::ToolCall {
                    target,
                    output_lines,
                    ..
                } = d.entries.get(i.get()?)?.get(r)?
                else {
                    return None;
                };
                let mut lines = vec![reader::plain_text(target)];
                for line in output_lines {
                    lines.push(reader::plain_text(
                        &[
                            line.badge.as_deref().unwrap_or_default(),
                            &line.text,
                            line.muted_suffix.as_deref().unwrap_or_default(),
                        ]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" "),
                    ));
                }
                Some(
                    view()
                        .min_w(px(0.))
                        .test_id("rp-preview")
                        .gap(px(4.))
                        .child(inspector::label("Saved preview"))
                        .child(factory_ui_kit::long_text::wrapping_mono_block(
                            0.,
                            [inspector::body(lines.join("\n")).selectable(true)],
                        )),
                )
            })
        })
    })
}

fn tools(page: Page, i: Address) -> impl IntoElement {
    let info = computed(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                let entry = d.entries.get(i.get()?)?.get(r)?;
                let record = entry.record()?;
                let mut facts = Vec::new();
                if let Some(code) = record.exit_code {
                    facts.push(format!("Exit code {code}"));
                }
                if let (Some(start), Some(end)) = (record.started_ms, record.ended_ms)
                    && let Some(ms) = end.checked_sub(start).and_then(|ms| u64::try_from(ms).ok())
                {
                    facts.push(format!("Took {}", inspector::duration(ms)));
                }
                Some(facts.join(" · "))
            })
        })
    });
    when(
        move || info.with(|s| s.as_ref().is_some_and(|s| !s.is_empty())),
        move || {
            text(move || info.get().unwrap_or_default())
                .text_size(px(13.))
                .text_color(palette::text_secondary())
        },
    )
}

fn tool(log: Log, i: Address, run: &str, id: Option<EntryId>, command: bool) -> AnyElement {
    let page = log.page;
    let col = view().min_w(px(0.)).gap(px(6.)).child(tools(page, i));
    let Some(id) = id else {
        return col
            .child(inspector::body(explanation(State::Unavailable)))
            .child(preview(page, i))
            .into_element();
    };
    let result = pages::ResultView::new(log, id);
    let update = computed(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                let e = d.entries.get(i.get()?)?.get(r)?;
                Some((
                    e.record()?.updated,
                    e.running(),
                    r.facts.storage_resumed.contains(&id),
                    r.execution_state.is_terminal(),
                ))
            })
        })
    });
    effect(move || {
        let _ = tool_output::revision();
        let _ = update.get();
        result.reset();
    });
    let notice = signal(String::new());
    let run = run.to_owned();
    let copy = move |command: bool| {
        let run = run.to_owned();
        let title = if command { "Copy command" } else { "Copy" };
        inspector::link(title, move || {
            notice.set("Copying…".to_owned());
            let run = run.clone();
            let start = tool_output::revision();
            spawn(async move {
                let value = reader::copy(run, id, command).await;
                if start != tool_output::revision() {
                    notice.set("Output changed. Copy again.".to_owned());
                    return;
                }
                match value {
                    Ok(value) => write(value, notice).await,
                    Err(state) => notice.set(format!("Couldn’t copy. {}", explanation(state))),
                }
            });
        })
        .element_ref(&log.keep_visible(element_ref()))
        .test_id(if command {
            "rp-copy-command"
        } else {
            "rp-copy-output"
        })
    };
    let mut actions = view()
        .flex_row()
        .flex_wrap()
        .gap(px(10.))
        .min_w(px(0.))
        .child(copy(false));
    if command {
        actions = actions.child(when(move || result.has_target.get(), move || copy(true)));
    }
    col.child(
        actions
            .child(when(
                move || result.busy.get(),
                move || inspector::body("Loading output").test_id("rp-loading-output"),
            ))
            .child(when(
                move || result.state.get() == Some(State::Unreadable),
                move || {
                    inspector::link("Retry reading", move || result.reset())
                        .test_id("rp-read-again")
                        .element_ref(&log.keep_visible(element_ref()))
                },
            ))
            .child(
                text(move || notice.get())
                    .text_size(px(13.))
                    .shrink_and_wrap()
                    .text_color(palette::text_secondary()),
            ),
    )
    .child(when(
        move || result.state.get().is_some_and(|s| s != State::Complete),
        move || {
            text(move || result.state.get().map(explanation).unwrap_or_default())
                .shrink_and_wrap()
                .text_size(px(13.))
                .text_color(palette::text_primary())
        },
    ))
    .child(result.content(command))
    .child(when(
        move || !matches!(result.state.get(), Some(State::Complete | State::Empty)),
        move || preview(page, i),
    ))
    .into_element()
}
