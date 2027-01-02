//! Plain language over recorded visits and the saved configuration.
//! Build text and addresses together. A renderer need never locate an
//! occurrence by matching its title or a phrase in a paragraph.
#[cfg(test)]
mod state_tests;
mod states;
mod summary;

use super::{Description, Status, StepKey, View, Visit, VisitId, upcoming::Next};
use crate::{NodePath, RunExecutionState as State};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Try(VisitId),
    Future(NodePath),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub target: Target,
    pub title: String,
    pub status: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub text: String,
    pub link: Option<Link>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Paragraph {
    pub words: Vec<Words>,
}
impl Paragraph {
    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect()
    }
    fn say(&mut self, value: impl Into<String>) {
        let text = value.into();
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.words.last_mut().filter(|s| s.link.is_none()) {
            last.text.push_str(&text);
        } else {
            self.words.push(Words { text, link: None });
        }
    }
    fn sentence(&mut self) {
        if !self.words.is_empty() {
            self.say(" ");
        }
    }
    fn stop(&mut self) {
        if self
            .words
            .last()
            .is_some_and(|w| !w.text.trim_end().ends_with(['.', '!', '?', '…']))
        {
            self.say(".");
        }
    }
    fn step(&mut self, v: &Visit, words: impl Into<String>) {
        self.words.push(Words {
            text: words.into(),
            link: Some(Link {
                target: Target::Try(v.id.clone()),
                title: title(v),
                status: v.label().into(),
            }),
        })
    }
    fn next(&mut self, next: &Next, words: impl Into<String>) {
        self.words.push(Words {
            text: words.into(),
            link: Some(Link {
                target: Target::Future(next.path.clone()),
                title: next.title.clone(),
                status: if next.conditional() {
                    "Possible"
                } else {
                    "Upcoming"
                }
                .into(),
            }),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Story {
    pub past: Paragraph,
    pub expandable: bool,
    pub now: Paragraph,
    pub next: Paragraph,
    pub ended: bool,
    pub ended_ms: Option<i64>,
    pub past_range: Option<(i64, i64)>,
    pub since: Option<i64>,
    pub waits_for: Option<String>,
}
fn title(v: &Visit) -> String {
    if v.title.trim().is_empty() {
        format!("Step {}", v.row + 1)
    } else {
        v.title.clone()
    }
}

/// Fragments are supplied literally. Only join simple verb phrases to
/// our subject. A sentence, instruction, or heading can stand alone in
/// the inspector without being rewritten as something the worker said.
fn fragment(value: Option<&str>) -> Option<&str> {
    let s = value?.trim();
    let first = s.chars().next()?;
    (first.is_lowercase()
        && !s.contains(['\n', '\r', '!', '?', ';'])
        && !s.ends_with(['.', ':', ','])
        && !s.contains(". "))
    .then_some(s)
}
pub(super) fn doing(s: Option<&str>) -> Option<&str> {
    fragment(s).filter(|s| {
        s.split_whitespace().next().is_some_and(|w| {
            w.len() > 3
                && w.ends_with("ing")
                && !matches!(
                    w,
                    "nothing" | "something" | "thing" | "anything" | "everything"
                )
        })
    })
}
/// The editor can illustrate the exact running phrase before a run
/// supplies the actor. Use the same fallback as the live story.
pub fn doing_example(title: &str, phrase: &str) -> String {
    match doing(Some(phrase)) {
        Some(words) => format!("Claude is {words}."),
        None => format!("Claude is working on {}.", quoted(title)),
    }
}

fn done(s: Option<&str>) -> Option<&str> {
    fragment(s).filter(|s| {
        s.split_whitespace().next().is_some_and(|w| {
            w.len() > 3 && w.ends_with("ed")
                || matches!(
                    w,
                    "wrote"
                        | "ran"
                        | "read"
                        | "built"
                        | "made"
                        | "chose"
                        | "sent"
                        | "found"
                        | "got"
                        | "set"
                        | "took"
                        | "drew"
                        | "put"
                        | "saw"
                        | "kept"
                        | "gave"
                        | "began"
                        | "brought"
                )
        })
    })
}
fn present(s: Option<&str>) -> Option<&str> {
    fragment(s).filter(|s| {
        s.split_whitespace().next().is_some_and(|w| {
            matches!(
                w,
                "ask"
                    | "build"
                    | "capture"
                    | "check"
                    | "choose"
                    | "clarify"
                    | "collect"
                    | "compare"
                    | "draft"
                    | "explain"
                    | "install"
                    | "open"
                    | "plan"
                    | "post"
                    | "prepare"
                    | "read"
                    | "record"
                    | "reopen"
                    | "report"
                    | "review"
                    | "run"
                    | "save"
                    | "simplify"
                    | "test"
                    | "update"
                    | "wait"
                    | "write"
                    | "send"
                    | "make"
                    | "start"
                    | "create"
                    | "fix"
                    | "validate"
                    | "verify"
                    | "publish"
            )
        })
    })
}

fn another(v: &Visit) -> String {
    match v.ordinal {
        0 | 1 => String::new(),
        2 => " again".into(),
        3 => " for the third time".into(),
        n => format!(" on try {n}"),
    }
}
fn quoted(s: &str) -> String {
    format!("“{s}”")
}

fn overlap(a: &Visit, b: &Visit, r: &View) -> bool {
    if !a.parallel || !b.parallel {
        return false;
    }
    let (Some(a), Some(b)) = (a.record(r), b.record(r)) else {
        return false;
    };
    a.intervals.iter().filter(|i| i.wait.is_none()).any(|x| {
        b.intervals.iter().filter(|i| i.wait.is_none()).any(|y| {
            let end = |interval: &crate::run_facts::Interval| {
                interval.end.map_or(u64::MAX, |at| at.tick_ms)
            };
            x.start.segment == y.start.segment
                && x.start.tick_ms < end(y)
                && y.start.tick_ms < end(x)
        })
    })
}
fn completed(v: &Visit) -> bool {
    matches!(
        v.status,
        Status::Done | Status::Skipped | Status::Failed | Status::TimedOut | Status::Stopped
    )
}
impl Description {
    fn past(&self, r: &View, visits: &[&Visit]) -> Paragraph {
        let mut story = Paragraph::default();
        let mut last: Option<&Visit> = None;
        let mut joined = false;
        for &v in visits {
            let card = self.card(r, v);
            let title = title(v);
            let done = done(card.and_then(|c| c.story.done.as_deref()));
            let passed = v.status == Status::Done && !v.consequence.adverse;
            let owner = v.actor.as_deref();
            let parallel = last.is_some_and(|prev| overlap(prev, v, r));
            let pair = passed
                && done.is_some()
                && owner.is_some()
                && !parallel
                && !joined
                && last.is_some_and(|prev| {
                    prev.status == Status::Done
                        && !prev.consequence.adverse
                        && v.actor == prev.actor
                        && prev.consequence.choice.is_none()
                        && prev.returned_by.is_none()
                });

            let test = v.consequence.adverse
                && v.kind == "shell_command"
                && v.consequence
                    .exit_code
                    .is_some_and(|code| !matches!(code, 0 | 126 | 127))
                && v.consequence.route.as_deref().is_some_and(|words| {
                    words.starts_with("The tests fail ")
                        || words.starts_with("The tests still fail ")
                })
                && done == Some("ran the tests against the fix");
            let but = test
                && last.is_some_and(|p| p.status == Status::Done && !p.consequence.adverse)
                && !parallel;
            if pair {
                story.say(" and ")
            } else if but {
                story.say(", but ")
            } else if last.is_some() {
                story.stop();
                story.sentence();
                if parallel {
                    story.say("Meanwhile, ")
                }
            }
            if test {
                story.step(
                    v,
                    if but || parallel {
                        "the tests didn’t pass"
                    } else {
                        "The tests didn’t pass"
                    },
                );
            } else if !passed {
                story.step(v, quoted(&title));
                story.say(match v.status {
                    Status::Skipped => " was skipped",
                    Status::Stopped => " stopped",
                    Status::TimedOut => " timed out",
                    Status::Failed => " failed",
                    _ => " didn’t pass",
                });
                if let Some(code) = v.consequence.exit_code {
                    story.say(format!(" (exit {code})"));
                }
            } else if let Some(choice) = &v.consequence.choice {
                story.say("The choice for ");
                story.step(v, quoted(&title));
                story.say(format!(" was {}", quoted(choice)));
            } else if let (Some(name), Some(words)) = (owner, done) {
                if !pair {
                    story.say(format!("{name} "))
                }
                story.step(v, words);
                story.say(another(v));
            } else {
                story.say(owner.map_or_else(
                    || "Bruk recorded completion of ".to_owned(),
                    |who| format!("{who} finished "),
                ));
                story.step(v, quoted(&title));
                story.say(another(v));
            }

            if !passed && let Some(choice) = &v.consequence.choice {
                story.say(format!(" (choice {})", quoted(choice)));
            }
            if let Some(reason) = &v.returned_by {
                story.say(format!(" (retry reason — {reason})"));
            }
            if !test && let Some(route) = &v.consequence.route {
                story.say(format!(" — {route}"));
            }
            last = Some(v);
            joined = pair;
        }
        story.stop();
        story
    }
    fn now(
        &self,
        r: &View,
        visits: &[&Visit],
        now_ms: i64,
        live_hold: Option<&str>,
        note: impl Fn(&str) -> String,
    ) -> Paragraph {
        let mut p = Paragraph::default();
        if r.execution_state.is_terminal() {
            return states::ended(self, r);
        }
        let headline = self.headline(r);
        let idle = r.execution_state.is_held() || r.execution_state == State::Interrupted;
        if idle || r.facts.storage.is_some() {
            states::hold(r, &mut p, live_hold);
            if r.execution_state == State::Interrupted {
                return p;
            }
        }
        let mut linked = std::collections::HashSet::new();
        for req in &headline.requests {
            let draft = req.id.as_deref().map(&note).unwrap_or_default();
            states::request(&mut p, self, r, req, &draft);
            if let Some(v) = req.row.and_then(|i| self.at_row(i)) {
                linked.insert(&v.id);
            }
        }
        if idle {
            for step in &r.steps {
                if step
                    .gate_id
                    .as_ref()
                    .is_some_and(|id| r.facts.queued_reviews.contains_key(id))
                    && step.status == Status::NeedsApproval
                {
                    p.sentence();
                    p.say(format!("{} — saved for resume.", quoted(&step.title)));
                }
            }
            return p;
        }
        let mut previous = None;
        for &v in visits {
            if linked.contains(&v.id) {
                continue;
            }
            p.sentence();
            if previous.is_some_and(|prior| overlap(prior, v, r)) {
                p.say("Meanwhile, ");
            }
            let what = self
                .card(r, v)
                .and_then(|card| doing(card.story.doing.as_deref()));
            let owner = v.actor.as_deref();
            if let Some(who) = owner {
                p.say(format!(
                    "{who} {} ",
                    if who == "You" { "are" } else { "is" }
                ));
                if let Some(what) = what {
                    p.step(v, what)
                } else {
                    p.say("working on ");
                    p.step(v, quoted(&title(v)))
                }
            } else {
                p.step(v, quoted(&title(v)));
                p.say(" is running");
            }
            p.say(another(v));
            p.stop();
            if let Some(reason) = &v.returned_by
                && !self.visits.iter().any(|other| {
                    other
                        .consequence
                        .route
                        .as_ref()
                        .is_some_and(|route| reason.ends_with(route))
                })
            {
                p.say(format!(" Reason for this try — {reason}"));
                p.stop();
            }
            if let Some(ms) = elapsed(r, v, now_ms) {
                p.say(format!(" {} so far.", duration(ms)));
            }
            if let StepKey::Path(path) = &self.steps[v.step].key
                && let Some(left) = self
                    .upcoming
                    .loops
                    .iter()
                    .find(|l| l.to == *path || l.from == *path)
                    .and_then(|l| l.remaining)
            {
                p.say(match left {
                    0 => " No more tries remain.".into(),
                    1 => " One more try remains.".into(),
                    n => format!(" {n} more tries remain."),
                });
            }
            previous = Some(v);
        }
        if p.words.is_empty() {
            p.say(headline.text);
            p.stop();
        }
        p
    }

    fn future(&self, r: &View) -> Paragraph {
        let mut p = Paragraph::default();
        if r.execution_state.is_terminal() {
            return p;
        }
        let future = &self.upcoming;
        let mut shown = 0;
        // A necessary stop on the way to success can still be
        // bypassed on an early exit. Lead with that successful path
        // when we have one, keeping the bypass itself explicit.
        let primary = future
            .steps
            .iter()
            .any(|step| step.required && step.src != "bruk.gate");
        let mut tests = false;
        for next in &future.steps {
            if next.src == "bruk.fail" {
                continue;
            }
            let gate = next.src == "bruk.gate";
            if !gate && (shown >= 3 || (primary && !next.required && next.lanes.is_empty())) {
                continue;
            }
            p.sentence();
            let decision = match next.conditions.as_slice() {
                [one] if !gate => fragment(one.strip_prefix("You ")),
                _ => None,
            };
            if gate {
                p.say(if next.conditional() {
                    "You may need to decide at "
                } else {
                    "You’ll decide at "
                });
                p.next(next, quoted(&next.title));
            } else {
                if let Some(action) = decision {
                    p.say(format!("If you {action}, the workflow can "));
                } else if next.conditional() {
                    p.say("The workflow may ");
                } else if tests {
                    p.say("If the tests pass, the workflow will ");
                } else if shown > 0 {
                    p.say("Then it can ");
                } else {
                    p.say("The workflow will ");
                }
                if let Some(words) = present(next.phrase.as_deref()) {
                    p.next(next, words);
                    if self
                        .step(&StepKey::Path(next.path.clone()))
                        .is_some_and(|s| s.tries > 0)
                    {
                        p.say(" again")
                    }
                } else {
                    p.say("run ");
                    p.next(next, quoted(&next.title));
                }
            }
            if let Some(join) = &next.after_join {
                p.say(format!(" ({join})"))
            }
            if decision.is_none() && !next.conditions.is_empty() {
                p.say(format!(" — {}", next.conditions.join(" or ")))
            }
            p.stop();
            if gate {
                break;
            }
            tests = next.required
                && next.lanes.is_empty()
                && future
                    .choices
                    .iter()
                    .any(|c| c.from == next.path && c.condition == "The tests pass");
            shown += 1;
        }
        for rule in &future.choices {
            if rule.exits.contains(&126)
                && rule.exits.contains(&127)
                && !p.text().contains(&rule.condition)
            {
                p.sentence();
                p.say(format!(
                    "Another possible outcome is {}",
                    quoted(&rule.condition)
                ));
                p.stop();
            }
        }
        p
    }

    pub fn story(&self, view: &View, now_ms: i64) -> Story {
        self.story_with_history(view, now_ms, false)
    }

    pub fn story_with_history(&self, view: &View, now_ms: i64, expanded: bool) -> Story {
        self.story_with_notes(view, now_ms, expanded, |_| String::new())
    }

    pub fn story_with_notes(
        &self,
        view: &View,
        now_ms: i64,
        expanded: bool,
        note: impl Fn(&str) -> String,
    ) -> Story {
        self.story_with_context(view, now_ms, expanded, None, note)
    }

    /// The live banner knows which action is available after an account
    /// change. A saved run without that context keeps its recorded reason.
    pub fn story_with_context(
        &self,
        view: &View,
        now_ms: i64,
        expanded: bool,
        live_hold: Option<&str>,
        note: impl Fn(&str) -> String,
    ) -> Story {
        let past = self
            .visits
            .iter()
            .filter(|v| completed(v))
            .collect::<Vec<_>>();
        let current = self
            .visits
            .iter()
            .filter(|v| v.status == Status::Running)
            .collect::<Vec<_>>();
        let start = past.iter().filter_map(|v| v.record(view)?.started_ms).min();
        let end = past.iter().filter_map(|v| v.record(view)?.ended_ms).max();
        let since = current
            .iter()
            .filter_map(|v| v.record(view)?.intervals.last().map(|i| i.start.unix_ms))
            .min();
        let idle = view.execution_state.is_held() || view.execution_state == State::Interrupted;
        let ended = view.execution_state.is_terminal();
        let summary = self.summarize_history(view, &past);
        Story {
            expandable: summary.is_some(),
            past: summary
                .filter(|_| !expanded)
                .unwrap_or_else(|| self.past(view, &past)),
            ended,
            ended_ms: view.facts.ended_ms.filter(|_| ended),
            now: self.now(view, &current, now_ms, live_hold, note),
            next: if idle || ended {
                Paragraph::default()
            } else {
                self.future(view)
            },
            past_range: start.zip(end).filter(|(start, end)| start <= end),
            since: since.filter(|_| !idle && !ended),
            waits_for: match current.as_slice() {
                [v] => Some(format!("After {}", quoted(&title(v)))),
                _ => None,
            },
        }
    }
}

fn elapsed(r: &View, v: &Visit, now: i64) -> Option<u64> {
    let record = v.record(r)?;
    let start = record
        .intervals
        .last()
        .filter(|i| i.wait.is_none() && i.end.is_none())?
        .start;
    let current = u64::try_from(now.checked_sub(start.unix_ms)?).ok()?;
    record.active_ms?.checked_add(current)
}

pub fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0 => "Less than a second".into(),
        1 => "1 second".into(),
        2..60 => format!("{seconds} seconds"),
        60..120 => "1 minute".into(),
        120..3600 => format!("{} minutes", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, (seconds / 60) % 60),
    }
}
