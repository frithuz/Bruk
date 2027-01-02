//! Only the elapsed-time leaf ticks. A stable accessible name labels
//! the whole action, even for a command too wide to show in one line.
use super::*;
use chrono::{DateTime, Local};
use factory_types::current_unix_millis;
use factory_workflows::{
    RunStepStatus as Status, StepTranscriptEntry as Entry,
    output::Failure,
    run_description::{EntryKey, Location},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    label: String,
    target: String,
    result: String,
    since: Option<i64>,
    to: Activity,
}

impl Line {
    fn new(r: &WorkflowRunViewData, d: &Description) -> Option<Self> {
        if let Some(pause) = r.facts.storage.filter(|_| !r.execution_state.is_terminal()) {
            return Some(Self {
                label: match pause.reason {
                    Failure::DiskFull => "The disk is full",
                    Failure::Unavailable => "Couldn’t save tool output",
                    Failure::Lost => "Tool output is incomplete",
                }
                .into(),
                target: format!("Step {}", pause.step + 1),
                result: String::new(),
                since: None,
                to: Activity::Entry(EntryKey::Recorded(pause.entry)),
            });
        }
        let mut running = 0;
        let mut current = None;
        let mut last = None;
        let mut last_order = None;
        let live = matches!(
            r.execution_state,
            RunExecutionState::Running
                | RunExecutionState::NeedsApproval
                | RunExecutionState::Pausing
                | RunExecutionState::WaitingForSetup
        );
        for loc in &d.entries {
            let Some(entry @ Entry::ToolCall { .. }) = loc.get(r) else {
                continue;
            };
            if entry.running() {
                if live {
                    running += 1;
                    current = Some((loc, entry));
                }
            } else {
                let order = entry.record().map(|m| m.updated);
                if last.is_none() || order >= last_order {
                    last_order = order;
                    last = Some((loc, entry));
                }
            }
        }
        if running > 1 {
            return Some(Self {
                label: format!("{running} tool calls running"),
                target: String::new(),
                result: String::new(),
                since: None,
                to: Activity::Running,
            });
        }
        if let Some((loc, entry)) = current {
            return Self::call(loc, entry, true);
        }
        if live {
            for (i, visit) in d.visits.iter().enumerate() {
                if visit.kind != "agent_task" || visit.status != Status::Running || visit.calls > 0
                {
                    continue;
                }
                let who = visit
                    .record(r)
                    .map(|rec| rec.agent_name.as_str())
                    .or_else(|| r.steps.get(visit.row).map(|s| s.agent.agent_name.as_str()))
                    .filter(|name| !name.is_empty())
                    .or(visit.actor.as_deref())
                    .unwrap_or("the agent");
                let activity = d
                    .entries
                    .iter()
                    .filter(|loc| loc.visit == Some(i))
                    .filter_map(|loc| loc.get(r)?.record())
                    .max_by_key(|m| m.updated)
                    .and_then(|m| DateTime::from_timestamp_millis(m.recorded_ms))
                    .map(|time| {
                        format!(
                            "Last activity {}",
                            time.with_timezone(&Local).format("%H:%M:%S")
                        )
                    })
                    .unwrap_or_default();
                return Some(Self {
                    label: format!("Waiting for {who}"),
                    target: String::new(),
                    result: activity,
                    since: None,
                    to: Activity::Visit(visit.id.clone()),
                });
            }
        }
        let (loc, entry) = last?;
        Self::call(loc, entry, false)
    }
    fn call(loc: &Location, entry: &Entry, running: bool) -> Option<Self> {
        let Entry::ToolCall {
            target,
            verb,
            status_text,
            ..
        } = entry
        else {
            return None;
        };
        let record = entry.record();
        let result = if running {
            String::new()
        } else {
            record
                .and_then(|m| m.exit_code)
                .map(|code| format!("exit {code}"))
                .unwrap_or_else(|| status_text.clone())
        };
        Some(Self {
            label: if running {
                "Running now"
            } else {
                "Last tool call"
            }
            .into(),
            target: if target.is_empty() {
                verb.clone()
            } else {
                target.clone()
            },
            result,
            since: record.filter(|_| running).and_then(|m| m.started_ms),
            to: Activity::Entry(loc.key.clone()),
        })
    }
    fn name(&self) -> String {
        [&self.label, &self.target, &self.result]
            .into_iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The timer is scoped to this text leaf and only exists while there
/// is an actual start time. The parent button supplies a stable name.
pub(super) fn elapsed(since: i64) -> impl IntoElement {
    let now = signal(current_unix_millis());
    spawn(async move {
        loop {
            timer(std::time::Duration::from_secs(1)).await;
            now.set(current_unix_millis());
        }
    });
    view().accessibility_elements_hidden(true).child(
        text(move || {
            let Some(ms) = now.get().checked_sub(since).filter(|ms| *ms >= 0) else {
                return String::new();
            };
            match ms / 1000 {
                1 => "1 second so far".into(),
                n if n < 60 => format!("{n} seconds so far"),
                _ => format!("{} so far", inspector::duration(ms as u64)),
            }
        })
        .test_id("rp-elapsed")
        .text_size(px(12.))
        .text_color(palette::text_muted()),
    )
}

pub(super) fn line(page: Page) -> impl IntoElement {
    let line = computed(move || {
        page.run
            .with(|r| page.description.with(|d| Line::new(r, d)))
    });
    let since = computed(move || line.with(|l| l.as_ref().and_then(|l| l.since)));
    when(
        move || matches!(page.screen.get(), Screen::Main(_)) && line.with(Option::is_some),
        move || {
            button()
                .test_id("rp-current-call")
                .element_ref(&focus("current-call"))
                .min_w(px(0.))
                .max_w(relative(1.))
                .self_start()
                .accessibility_label(move || {
                    line.with(|l| l.as_ref().map(|l| SharedString::from(l.name())))
                })
                .on_press(move || {
                    if let Some(l) = line.get_untracked() {
                        nav::open(Screen::Activity(l.to));
                    }
                })
                .rounded(px(6.))
                .py(px(6.))
                .px(px(4.))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    view()
                        .min_w(px(0.))
                        .accessibility_elements_hidden(true)
                        .flex_row()
                        .items_center()
                        .gap(px(7.))
                        .child(icons::clock_progress(14., palette::accent_text()))
                        .child(
                            text(move || {
                                line.with(|l| {
                                    l.as_ref().map(|l| l.label.clone()).unwrap_or_default()
                                })
                            })
                            .test_id("rp-running")
                            .shrink_and_wrap()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::accent_text()),
                        )
                        .child(
                            text(move || {
                                line.with(|l| {
                                    l.as_ref().map(|l| l.target.clone()).unwrap_or_default()
                                })
                            })
                            .test_id("rp-call-command")
                            .app_class("font-mono")
                            .shrink_and_truncate_middle()
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                        )
                        .child(
                            text(move || {
                                line.with(|l| {
                                    l.as_ref().map(|l| l.result.clone()).unwrap_or_default()
                                })
                            })
                            .shrink_and_wrap()
                            .text_size(px(12.5))
                            .text_color(palette::text_secondary()),
                        )
                        .child(dynamic(move || {
                            since.get().map(|ms| elapsed(ms).into_element())
                        })),
                )
        },
    )
}
