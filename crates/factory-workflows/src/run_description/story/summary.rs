//! Collapse stretches of history without turning adverse outcomes
//! into successes. The expanded form always uses the original visits.
use super::*;
use crate::{StepTranscriptEntry as Entry, run_facts::WaitingFor};
use std::collections::HashSet;

impl Paragraph {
    fn append(&mut self, p: Paragraph) {
        if !p.words.is_empty() {
            self.sentence();
            self.words.extend(p.words);
        }
    }
}

fn detail(view: &View, v: &Visit) -> Option<String> {
    if (v.consequence.sent_back || v.consequence.adverse)
        && let Some(route) = &v.consequence.route
    {
        return Some(route.clone());
    }
    if matches!(v.status, Status::Failed | Status::TimedOut) {
        let error = view
            .steps
            .get(v.row)?
            .transcript
            .iter()
            .rev()
            .find_map(|e| {
                if let Entry::Failure { message, .. } = e
                    && match &v.id {
                        VisitId::Row(_) => true,
                        VisitId::Attempt(id) => e.record().is_some_and(|r| &r.attempt == id),
                    }
                {
                    Some(message.as_str())
                } else {
                    None
                }
            });
        let mut reason = format!("{} {}", title(v), v.label().to_lowercase());
        if let Some(message) = error {
            let mut chars = message.trim().chars();
            reason.push_str(" — ");
            reason.extend(chars.by_ref().take(140));
            if chars.next().is_some() {
                reason.push('…');
            }
        } else if let Some(code) = v.consequence.exit_code {
            reason.push_str(&format!(" (exit {code})"));
        }
        return Some(reason);
    }
    v.returned_by.clone().or_else(|| {
        v.consequence
            .choice
            .as_ref()
            .map(|s| format!("{} — {}", title(v), quoted(s)))
    })
}

#[derive(Default)]
struct Counts {
    done: usize,
    failed: usize,
    skipped: usize,
    stopped: usize,
    choices: usize,
    returns: usize,
    questions: usize,
}
impl Counts {
    fn from(view: &View, group: &[&Visit]) -> Self {
        let mut c = Self::default();
        for &v in group {
            match v.status {
                Status::Skipped => c.skipped += 1,
                Status::Stopped => c.stopped += 1,
                Status::Done if !v.consequence.adverse => c.done += 1,
                _ => c.failed += 1,
            }
            c.choices += usize::from(v.consequence.choice.is_some());
            c.returns += usize::from(v.consequence.sent_back);
            if let Some(t) = v.record(view) {
                c.questions += t
                    .intervals
                    .iter()
                    .filter(|i| i.wait == Some(WaitingFor::Questions))
                    .count();
            }
        }
        c
    }
    fn text(&self) -> String {
        let mut parts = vec![];
        for (n, singular, plural) in [
            (self.done, "completed", "completed"),
            (self.failed, "failed", "failed"),
            (self.skipped, "skipped", "skipped"),
            (self.stopped, "stopped", "stopped"),
            (self.returns, "sent work back", "sent work back"),
            (self.choices, "decision", "decisions"),
            (self.questions, "round of questions", "rounds of questions"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { singular } else { plural }));
            }
        }
        parts.join(", ")
    }
}

fn tally(p: &mut Paragraph, view: &View, group: &[&Visit]) {
    p.say(Counts::from(view, group).text());
    if let Some(reason) = group.iter().rev().find_map(|v| detail(view, v)) {
        p.say(format!(" — {reason}"));
    }
}

fn repeated(p: &mut Paragraph, view: &View, group: &[&Visit]) {
    let v = group.last().expect("a group of repeated visits");
    p.sentence();
    p.step(v, quoted(&title(v)));
    if v.status == Status::Done && !v.consequence.adverse {
        p.say(
            if v.consequence.route.as_deref() == Some("The tests pass") {
                " passed"
            } else {
                " finished"
            },
        );
        p.say(match v.ordinal {
            2 => " on the second try".into(),
            3 => " on the third try".into(),
            n => format!(" on try {n}"),
        });
    } else {
        p.say(format!(" — {} on try {}", v.label(), v.ordinal));
    }
    p.say(" (");
    tally(p, view, group);
    p.say(").");
}

impl Description {
    /// Use the same counts and last significant outcome as a folded
    /// paragraph. A return to a part can add to more than one visit.
    pub fn part_history(&self, view: &View, name: &str) -> Option<String> {
        let past = self
            .visits
            .iter()
            .filter(|v| self.steps[v.step].part.as_deref() == Some(name) && completed(v))
            .collect::<Vec<_>>();
        if past.is_empty() {
            return None;
        }
        let mut p = Paragraph::default();
        tally(&mut p, view, &past);
        p.stop();
        Some(p.text())
    }

    pub(super) fn summarize_history(&self, view: &View, past: &[&Visit]) -> Option<Paragraph> {
        let part = |v: &Visit| self.steps[v.step].part.as_deref();
        let active: HashSet<_> = self
            .visits
            .iter()
            .filter(|v| !completed(v) && v.status != Status::Queued)
            .filter_map(part)
            .collect();
        // A decision can bypass several whole branches at once.
        // They are alternatives, sometimes in parts not yet reached.
        // Don't present those parts as finished or call a skip a try.
        let is_bypass = |v: &&Visit| {
            v.status == Status::Skipped
                && view
                    .steps
                    .get(v.row)
                    .is_some_and(|row| row.skipped_by.is_some())
        };
        let skipped = past.iter().filter(|v| is_bypass(v)).count();
        let work = past
            .iter()
            .copied()
            .filter(|v| !is_bypass(v))
            .collect::<Vec<_>>();
        let mut p = Paragraph::default();
        let mut changed = skipped > 0;
        for group in work.chunk_by(|a, b| part(a) == part(b)) {
            let name = part(group[0]);
            let last = *group.last()?;
            if let Some(name) = name
                && !active.contains(name)
                && (view.execution_state.is_terminal() || self.visits.last() != Some(last))
            {
                changed = true;
                p.sentence();
                p.say(format!("{name} — "));
                tally(&mut p, view, group);
                p.stop();
                continue;
            }
            let mut rest = group;
            if group.len() > 6 {
                changed = true;
                let (earlier, recent) = group.split_at(group.len() - 4);
                p.sentence();
                p.say(
                    name.map_or_else(|| "Earlier — ".to_owned(), |n| format!("Earlier in {n} — ")),
                );
                tally(&mut p, view, earlier);
                p.stop();
                rest = recent;
            }
            // A repair can sit between two checks. Summarize each
            // repeated step at its last occurrence in this window.
            // The window is bounded to six visits.
            let mut single = Vec::new();
            for &v in rest {
                let repeats = rest
                    .iter()
                    .copied()
                    .filter(|other| {
                        other.step == v.step
                            && v.status != Status::Skipped
                            && other.status != Status::Skipped
                    })
                    .collect::<Vec<_>>();
                if repeats.len() <= 1 {
                    single.push(v);
                    continue;
                }
                changed = true;
                p.append(self.past(view, &single));
                single.clear();
                if repeats.last() == Some(&v) {
                    repeated(&mut p, view, &repeats);
                }
            }
            if changed || rest.len() != past.len() {
                p.append(self.past(view, &single));
            }
        }
        if skipped > 0 {
            p.sentence();
            let times = if skipped == 1 {
                "1 skip".into()
            } else {
                format!("{skipped} skips")
            };
            p.say(format!("Other routes — {times}."));
        }
        changed.then_some(p)
    }
}
