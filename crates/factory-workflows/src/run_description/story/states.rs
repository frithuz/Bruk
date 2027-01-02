//! Wording when a person has work to do or a segment has ended.
use super::*;
use crate::{
    StepTranscriptEntry as Entry,
    run_description::{
        EntryKey,
        headline::{Request, RequestKind},
        review,
    },
};

pub(super) fn request(p: &mut Paragraph, d: &Description, r: &View, req: &Request, note: &str) {
    p.sentence();
    p.say(req.text.clone());
    if let Some(v) = req.row.and_then(|row| d.at_row(row)) {
        p.say(if req.kind == RequestKind::Review {
            " for "
        } else {
            " at "
        });
        p.step(v, quoted(&title(v)));
    }
    p.stop();
    if req.kind == RequestKind::Review
        && let Some(row) = req.row
    {
        for option in review::options(r, row, note) {
            p.say(format!(" {} — {}", option.label, option.explanation));
            p.stop();
        }
    }
}

impl View {
    /// Older preflight errors were kept in the saved run summary.
    pub fn run_diagnostic(&self) -> Option<&str> {
        if self.execution_state != State::Failed {
            return None;
        }
        self.facts
            .run_error
            .as_deref()
            .or_else(|| {
                self.subtitle
                    .strip_prefix(&format!("Failed '{}': ", self.workflow_name))
            })
            .filter(|s| !s.trim().is_empty())
    }
}

fn detail(d: &Description, r: &View) -> Option<String> {
    let evidence = d.failure_evidence(r);
    if let Some(key) = evidence.diagnostic
        && let Some(Entry::Failure { message, .. }) =
            d.entries.iter().find(|e| e.key == key)?.get(r)
    {
        return Some(message.trim().to_string());
    }
    r.run_diagnostic().map(String::from)
}

fn shorten(text: &str) -> String {
    let mut lines = text.lines();
    let excerpt = lines.by_ref().take(3).collect::<Vec<_>>().join(" ");
    let mut short = excerpt.chars().take(280).collect::<String>();
    if lines.next().is_some() || short.len() < excerpt.len() {
        short.truncate(short.trim_end().len());
        short.push('…');
    }
    short
}

fn failure(d: &Description, r: &View, p: &mut Paragraph) {
    p.say("The run didn’t finish");
    if let Some(v) = d
        .at_row(r.active_step_index)
        .filter(|v| v.status == Status::Failed || v.consequence.adverse || v.failure.is_some())
    {
        p.say(" at ");
        p.step(v, quoted(&title(v)));
        if v.ordinal > 1 {
            p.say(format!(" on try {}", v.ordinal));
        }
    }
    p.stop();
    let evidence = d.failure_evidence(r);
    if let Some(text) = detail(d, r).filter(|s| !s.is_empty()) {
        p.say(" ");
        p.say(shorten(&text));
        p.stop();
    } else if let Some(exit) = d
        .at_row(r.active_step_index)
        .and_then(|v| v.consequence.exit_code)
        .filter(|&x| x != 0)
    {
        p.say(format!(" The command exited with status {exit}."));
    } else {
        p.say(" No error message was recorded.");
    }
    if let Some(EntryKey::Recorded(id)) = evidence.call
        && r.facts.partial_output.contains(&id)
    {
        p.say(" The recorded output is incomplete.");
    }
}

pub(super) fn ended(d: &Description, r: &View) -> Paragraph {
    let mut p = Paragraph::default();
    match r.execution_state {
        State::Stopped => {
            p.say("This run was stopped.");
        }
        State::Failed => failure(d, r, &mut p),
        State::Succeeded => {
            p.say(d.headline(r).text);
            p.stop();
            if !r.facts.pull_requests.is_empty() {
                p.say(if r.facts.pull_requests.len() == 1 {
                    " The run reported a pull request."
                } else {
                    " The run reported pull requests."
                });
            } else if let Some(s) = &r.facts.changes.latest
                && s.coverage == crate::changes::Coverage::Complete
                && !s.files.is_empty()
            {
                p.say(match s.files.len() {
                    1 => " The final change includes one file.".to_string(),
                    n => format!(" The final change includes {n} files."),
                });
            }
        }
        _ => {}
    }
    p
}

pub(super) fn hold(r: &View, p: &mut Paragraph, live_hold: Option<&str>) {
    let state = r.execution_state;
    if let Some(pause) = r.facts.storage
        && state != State::Interrupted
    {
        p.say(if state == State::Paused {
            "Paused for storage. "
        } else {
            "Pausing for storage. "
        });
        p.say(pause.message());
        return;
    }
    if state == State::Paused {
        p.say("This run is paused. Choose Resume to continue.");
        return;
    }
    if state.is_held()
        && let Some(message) = live_hold
    {
        p.say(shorten(message));
        p.stop();
        return;
    }
    let reason = r.subtitle.trim();
    if !reason.is_empty()
        && reason != "No runs recorded for this workflow yet"
        && !reason.starts_with("Starting run #")
    {
        p.say(shorten(reason));
        p.stop();
        if state == State::Interrupted && reason.contains("Recover Run") {
            return;
        }
        p.say(" ");
    } else {
        p.say(if state == State::Interrupted {
            "The run was interrupted. "
        } else {
            "The run is on hold. "
        });
        p.say("No reason was recorded. ");
    }
    p.say(match state {
        State::Interrupted => "Use Recover Run to check what happened before continuing.",
        State::TimedOut => "Use Retry Step to try this step again.",
        State::NeedsSignIn => "Check sign-in and agent setup before continuing.",
        State::MergeConflict => "Resolve the conflicting files, then choose Resume.",
        State::SettingsChanged => "Keep or undo the settings changes to continue.",
        _ => "Check the hold above for the available ways to continue.",
    });
}
