//! Historical, active work per try. Windowing must precede eligibility:
//! a step that disappeared ten runs ago gets no extra older samples.
use super::*;
use factory_workflows::{
    NodePath, RunStepStatus,
    run_facts::{TryRecord, WaitingFor},
};

pub const RUN_WINDOW: usize = 12;
pub const MIN_RUNS: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Key {
    pub project: ProjectId,
    pub workflow: String,
    pub excluded: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub shortest_ms: u64,
    pub longest_ms: u64,
    pub runs: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History(BTreeMap<NodePath, BTreeMap<String, Range>>);

/// Verify both ends of every interval. Active time is already the sum
/// of measured work, so subtracting an operator wait again would bias
/// the range. A hold may span processes, active work never can.
fn measured(t: &TryRecord) -> Option<u64> {
    if t.path.is_empty()
        || t.kind.trim().is_empty()
        || t.interrupted
        || !matches!(t.outcome, Some(RunStepStatus::Done | RunStepStatus::Failed))
    {
        return None;
    }
    let mut at = t.intervals.first()?.start;
    if t.started_ms? != at.unix_ms {
        return None;
    }
    let mut first_wait = None;
    let mut active = 0u64;
    let mut work = false;
    for interval in &t.intervals {
        let end = interval.end?;
        if at != interval.start
            || (at.segment == end.segment && at.tick_ms > end.tick_ms)
            || interval.wait == Some(WaitingFor::Recovery)
        {
            return None;
        }
        if interval.wait.is_some() {
            first_wait.get_or_insert(at.unix_ms);
        } else {
            if at.segment != end.segment {
                return None;
            }
            active = active.checked_add(end.tick_ms.checked_sub(at.tick_ms)?)?;
            work = true;
        }
        at = end;
    }
    (work && t.first_wait_ms == first_wait && t.ended_ms? == at.unix_ms && t.active_ms? == active)
        .then_some(active)
}

impl History {
    pub fn get(&self, path: &NodePath, kind: &str) -> Option<Range> {
        self.0.get(path)?.get(kind).copied()
    }

    /// One element per distinct finished run, in descending finish order.
    pub fn from_runs(runs: impl IntoIterator<Item = Vec<TryRecord>>) -> Self {
        let mut history = Self::default();
        for tries in runs.into_iter().take(RUN_WINDOW) {
            let mut seen = BTreeSet::new();
            for t in tries {
                let Some(ms) = measured(&t) else { continue };
                let first = seen.insert((t.path.clone(), t.kind.clone()));
                let entry = history
                    .0
                    .entry(t.path)
                    .or_default()
                    .entry(t.kind)
                    .or_insert(Range {
                        shortest_ms: ms,
                        longest_ms: ms,
                        runs: 0,
                    });
                entry.shortest_ms = entry.shortest_ms.min(ms);
                entry.longest_ms = entry.longest_ms.max(ms);
                entry.runs += usize::from(first);
            }
        }
        history.0.retain(|_, kinds| {
            kinds.retain(|_, range| range.runs >= MIN_RUNS);
            !kinds.is_empty()
        });
        history
    }
}

impl ProjectDatabase {
    /// Never derive this identity from a display name or current catalog.
    pub fn duration_key(&self, id: &str) -> Result<Option<Key>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT project_id,workflow_id FROM workflow_runs
            WHERE id=?1 AND workflow_id<>''",
                [id],
                |r| {
                    Ok(Key {
                        project: r.get::<_, i64>(0)? as ProjectId,
                        workflow: r.get(1)?,
                        excluded: id.to_owned(),
                    })
                },
            )
            .optional()?)
    }

    /// Also exclude retries whose saved failed record may still be
    /// visible until the worker commits a new journal revision.
    pub fn past_durations(&self, key: &Key, live: &[String]) -> Result<History, StorageError> {
        if key.workflow.is_empty() {
            return Ok(History::default());
        }
        let mut query = self.conn.prepare(
            "WITH recent AS MATERIALIZED (
                SELECT r.id FROM workflow_runs r JOIN ended_runs e ON e.id=r.id
                WHERE r.project_id=?1 AND r.workflow_id=?2 AND r.id<>?3
                  AND r.id NOT IN (SELECT value FROM json_each(?4)) AND r.finished_at IS NOT NULL
                ORDER BY r.finished_at DESC,r.run_number DESC,r.id DESC LIMIT ?5
             )
             SELECT CASE WHEN json_valid(r.view_json) THEN json_extract(r.view_json,'$.facts.tries') END
             FROM recent JOIN workflow_runs r ON r.id=recent.id"
        )?;
        let rows = query.query_map(
            params![
                key.project as i64,
                key.workflow,
                key.excluded,
                serde_json::to_string(live)?,
                RUN_WINDOW as i64
            ],
            |r| r.get::<_, Option<String>>(0),
        )?;
        let mut window = Vec::with_capacity(RUN_WINDOW);
        for row in rows {
            window.push(
                row?.and_then(|json| serde_json::from_str(&json).ok())
                    .unwrap_or_default(),
            );
        }
        Ok(History::from_runs(window))
    }
}

#[cfg(test)]
mod tests;
