//! A wait refers to reports, never to new calls. Resolve it inside
//! the same parent's transcript and the same attempt, before the wait.
use super::*;
use factory_workflows::{StepTranscriptEntry as Entry, run_description::Location};

fn siblings<'a>(
    r: &'a WorkflowRunViewData,
    loc: &Location,
    mut parent: impl FnMut(String),
) -> Option<&'a [Entry]> {
    let (at, path) = loc.path.split_last()?;
    let mut entries = r.steps.get(loc.row)?.transcript.as_slice();
    for &i in path {
        let Entry::Subagent { run, .. } = entries.get(i)? else {
            return None;
        };
        parent(run.label());
        entries = &run.entries;
    }
    entries.get(..*at)
}

pub(in crate::run_page) fn owner(r: &WorkflowRunViewData, loc: &Location) -> String {
    let mut names = Vec::new();
    siblings(r, loc, |name| names.push(name));
    names.join(" › ")
}

pub(super) fn reports(
    r: &WorkflowRunViewData,
    loc: &Location,
    wait: &factory_types::SubagentWait,
) -> String {
    let mut lines = wait.lines();
    let attempt = loc
        .get(r)
        .and_then(Entry::record)
        .map(|m| m.attempt.as_str());
    let entries = siblings(r, loc, |_| {}).unwrap_or_default();
    for child in &wait.reported {
        let mut reports = entries.iter().filter_map(|e| {
            let Entry::Subagent { run, .. } = e else {
                return None;
            };
            (run.child_id == child.child_id
                && run.name == child.name
                && e.record().map(|m| m.attempt.as_str()) == attempt)
                .then_some(&run.report)
        });
        if let Some(report) = reports.next()
            && reports.next().is_none()
            && !report.is_empty()
        {
            lines.push(format!("{}\n{}", child.label(), report));
        }
    }
    lines.join("\n")
}

pub(in crate::run_page) fn links(
    r: &WorkflowRunViewData,
    d: &Description,
    visit: usize,
) -> Option<View> {
    let mut count = 0;
    let mut col = view()
        .test_id("wf-inspector-subagents")
        .gap(px(5.))
        .min_w(px(0.));
    for loc in d.entries.iter().filter(|loc| loc.visit == Some(visit)) {
        let Some(Entry::Subagent { run, .. }) = loc.get(r) else {
            continue;
        };
        count += 1;
        let key = loc.key.clone();
        let anchor = focus(format!("child-{key:?}").as_str());
        let parent = owner(r, loc);
        let title = format!("{} {} · {}", parent, run.label(), run.status_line())
            .trim()
            .to_owned();
        col = col.child(
            inspector::link(title, move || {
                nav::open(Screen::Activity(Activity::Entry(key.clone())))
            })
            .element_ref(&anchor)
            .test_id(&format!("wf-inspector-subagent-{}", run.child_id)),
        );
    }
    (count != 0).then(|| {
        view()
            .gap(px(5.))
            .min_w(px(0.))
            .child(inspector::label(format!("Subagents · {count}")))
            .child(col)
    })
}
