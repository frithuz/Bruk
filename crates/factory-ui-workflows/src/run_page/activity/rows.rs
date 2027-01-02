//! Index only addresses. Message bodies and output previews stay in
//! the run. A gap in the old record is an ordering boundary.
use super::*;
use factory_workflows::transcript::Order;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::run_page) enum Row {
    Heading(usize),
    Unassigned(usize),
    Entry(usize),
    Files(String),
    Future,
    Next(usize),
}

use nav::ActivityRow as Identity;
impl Row {
    pub(super) fn key(&self, d: &Description) -> Option<Identity> {
        Some(match self {
            Row::Heading(i) => Identity::Visit(d.visits.get(*i)?.id.clone()),
            Row::Unassigned(i) => Identity::Unknown(*i),
            Row::Entry(i) => Identity::Entry(d.entries.get(*i)?.key.clone()),
            Row::Files(a) => Identity::Files(a.clone()),
            Row::Future => Identity::Future,
            Row::Next(i) => Identity::Next(d.upcoming.steps.get(*i)?.path.clone()),
        })
    }
}
struct Group {
    header: Row,
    entries: Vec<(Option<Order>, usize)>,
    files: Vec<Row>,
}

impl Group {
    fn new(header: Row) -> Self {
        Self {
            header,
            entries: vec![],
            files: vec![],
        }
    }
    fn first(&self) -> Option<Order> {
        self.entries.first()?.0
    }
}

fn recorded_spans<T>(rows: &mut [T], at: impl Fn(&T) -> Option<Order>) {
    for span in rows.split_mut(|r| at(r).is_none()) {
        span.sort_by_key(&at);
    }
}

pub(super) fn build(
    view: &WorkflowRunViewData,
    d: &Description,
    files: &[(usize, String)],
    filters: &nav::Filters,
) -> Vec<Row> {
    let mut groups = (0..d.visits.len())
        .map(|i| Group::new(Row::Heading(i)))
        .collect::<Vec<_>>();
    let mut unassigned = BTreeMap::new();
    let mut group = |row: usize, visit: Option<usize>| {
        visit.unwrap_or_else(|| {
            *unassigned.entry(row).or_insert_with(|| {
                let i = groups.len();
                groups.push(Group::new(Row::Unassigned(row)));
                i
            })
        })
    };
    let entries = d
        .entries
        .iter()
        .map(|loc| group(loc.row, loc.visit))
        .collect::<Vec<_>>();
    let file_rows = files
        .iter()
        .map(|(row, attempt)| {
            let visit = d.visits.iter().position(|v| match &v.id {
                VisitId::Attempt(id) => id == attempt,
                VisitId::Row(n) => n == row,
            });
            (group(*row, visit), Row::Files(attempt.clone()))
        })
        .collect::<Vec<_>>();
    for (i, g) in entries.into_iter().enumerate() {
        let order = d.entries[i].initial;
        groups[g].entries.push((order, i));
    }
    for (g, row) in file_rows {
        groups[g].files.push(row);
    }
    for group in &mut groups {
        recorded_spans(&mut group.entries, |e| e.0);
    }
    recorded_spans(&mut groups, Group::first);
    let mut rows = Vec::with_capacity(groups.len() + d.entries.len() + files.len());
    let query = filters.query.trim().to_lowercase();
    let filtered = filters != &nav::Filters::default();
    for mut group in groups {
        if filtered {
            group
                .entries
                .retain(|&(_, i)| find::matches(filters, view, d, &d.entries[i], &query));
            if group.entries.is_empty() {
                continue;
            }
            group.files.clear();
        }
        rows.push(group.header);
        rows.extend(group.entries.into_iter().map(|(_, i)| Row::Entry(i)));
        rows.extend(group.files);
    }
    if !filtered {
        // A failure target ends a route without dispatching a step.
        // As in Story and Timeline, show only work that can run.
        let mut future = d
            .upcoming
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.src != "bruk.fail")
            .map(|(i, _)| Row::Next(i))
            .peekable();
        if future.peek().is_some() {
            rows.push(Row::Future);
            rows.extend(future);
        }
    }
    rows
}
