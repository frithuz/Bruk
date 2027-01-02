//! One speaker for the run, independent of which pane is mounted.
//! Never subscribe to a clock, the transcript or a changing count.
use super::*;
use factory_workflows::{
    RunExecutionState as State, RunStepStatus as Status,
    output::StoragePause,
    run_description::{VisitId, headline::RequestKind},
};
use nsh_core::element::{announce_for_accessibility, desktop::window_state};
use std::time::Duration;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Request(
        RequestKind,
        Option<usize>,
        Option<String>,
        factory_workflows::NodePath,
    ),
    Run(State),
    Storage(StoragePause),
    Step(VisitId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    key: Key,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    run: String,
    progress: Option<String>,
    urgent: Vec<Notice>,
}

impl Snapshot {
    fn read(run: String, data: &WorkflowRunViewData, d: &Description) -> Self {
        let state = data.execution_state;
        let headline = d.headline(data);
        let mut urgent = Vec::new();
        let storage = data.facts.storage.filter(|_| !state.is_terminal());
        if let Some(pause) = storage {
            urgent.push(Notice {
                key: Key::Storage(pause),
                text: format!("Storage pause. {}", pause.message()),
            });
        }
        let needs_help = matches!(state, State::NeedsApproval | State::WaitingForSetup);
        let held = state.is_held() || matches!(state, State::Interrupted | State::Failed);
        if (held && (state != State::Paused || storage.is_none()))
            || (needs_help && headline.requests.is_empty())
        {
            // A hold can occur alongside a review. The individual
            // requests below already name each action.
            let text = d.state_headline(data);
            urgent.push(Notice {
                key: Key::Run(state),
                text,
            });
        }
        let progress = if held || storage.is_some() || needs_help || !headline.requests.is_empty() {
            None
        } else {
            Some(headline.text)
        };
        for request in headline.requests {
            let mut text = request.text;
            if let Some(row) = request.row
                && let Some(step) = data.steps.get(row)
            {
                text.push_str(&format!(". Step {}. {}", row + 1, step.title));
                if let Some(v) = d.at_row(row)
                    && v.ordinal > 1
                {
                    text.push_str(&format!(". Try {}", v.ordinal));
                }
            }
            urgent.push(Notice {
                key: Key::Request(request.kind, request.row, request.id, request.path),
                text,
            });
        }
        for v in &d.visits {
            if v.status == Status::Failed || (v.status == Status::Done && v.consequence.adverse) {
                urgent.push(Notice {
                    key: Key::Step(v.id.clone()),
                    text: format!("Step {}. {}. {}", v.row + 1, v.title, v.label()),
                });
            }
        }
        Self {
            run,
            progress,
            urgent,
        }
    }
}

/// A single pending utterance can contain several *different* requests.
/// Replacing it with the latest headline would lose earlier questions.
/// Only routine progress is replaceable.
#[derive(Default)]
struct Queue {
    last: Option<Snapshot>,
    urgent: Vec<Notice>,
    progress: Option<String>,
}

impl Queue {
    fn observe(&mut self, current: Snapshot, foreground: bool) {
        let previous = self.last.replace(current);
        let current = self.last.as_ref().unwrap();
        let Some(previous) = previous.filter(|p| p.run == current.run) else {
            // Opening history or switching runs is not a live update.
            self.urgent.clear();
            self.progress = None;
            return;
        };
        for alert in &current.urgent {
            if !previous
                .urgent
                .iter()
                .chain(&self.urgent)
                .any(|n| n.key == alert.key)
            {
                self.urgent.push(alert.clone());
            }
        }
        if !foreground {
            // On return, announce only new requests that still apply.
            // Never repeat a request already delivered before switching.
            self.urgent
                .retain(|n| current.urgent.iter().any(|u| n.key == u.key));
            self.progress = None;
        } else if previous.progress != current.progress {
            self.progress.clone_from(&current.progress);
        }
    }

    fn take_alert(&mut self) -> String {
        let count = self.urgent.len();
        self.urgent
            .drain(..)
            .enumerate()
            .map(|(i, a)| {
                if count > 1 {
                    format!("{} of {count}. {}", i + 1, a.text)
                } else {
                    a.text
                }
            })
            .collect::<Vec<_>>()
            .join(". ")
    }
}

pub(super) fn speaker(page: Page) -> impl IntoElement {
    let snapshot = computed(move || {
        page.run.with(|r| {
            page.description
                .with(|d| Snapshot::read(page.id.get(), r, d))
        })
    });
    let foreground = computed(|| window_state().is_none_or(|w| w.focused && !w.minimized));
    let queue = stored(Queue::default());
    let urgent = signal(false);
    let polite = signal(false);
    let saying = signal((0u64, String::new()));
    effect(move || {
        let active = foreground.get();
        let current = snapshot.get();
        queue.with(|q| {
            if !active || q.last.as_ref().is_some_and(|old| old.run != current.run) {
                saying.update(|(_, words)| words.clear());
            }
            q.observe(current, active);
            urgent.set(active && !q.urgent.is_empty());
            polite.set(active && q.progress.is_some());
        });
    });
    // Start the timers at the first change. A steady stream of
    // replacements never postpones delivery, including at a join.
    effect(move || {
        if urgent.get() {
            spawn(async move {
                timer(Duration::from_millis(140)).await;
                // Two occurrences can have exactly the same words.
                saying.update(|(revision, words)| {
                    *revision = revision.wrapping_add(1);
                    *words = queue.with(Queue::take_alert);
                });
                urgent.set(false);
            });
        }
    });
    effect(move || {
        if polite.get() {
            spawn(async move {
                timer(Duration::from_millis(800)).await;
                if let Some(words) = queue.with(|q| q.progress.take()) {
                    announce_for_accessibility(words);
                }
                polite.set(false);
            });
        }
    });
    effect(move || {
        if !saying.with(|(_, words)| words.is_empty()) {
            spawn(async move {
                timer(Duration::from_secs(2)).await;
                saying.update(|(_, words)| words.clear());
            });
        }
    });
    // Mount a single native alert for the burst. Its label has no
    // ticking children or default focus, and is removed after posting.
    dynamic(move || {
        let (revision, words) = saying.get();
        (!words.is_empty()).then(|| {
            view()
                .key(revision.to_string())
                .test_id("rp-alert")
                .absolute()
                .w(px(1.))
                .h(px(1.))
                .pointer_events(nsh_core::PointerEvents::None)
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .label(words)
        })
    })
}
