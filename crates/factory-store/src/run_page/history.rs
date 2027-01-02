//! Read one short history window when Timeline is on screen. The
//! worker has no reactive state. Results only reach the same profile,
//! run and revision that asked for them.
use super::{Main, Screen, run_views, runner_registry};
use crate::{jobs::spawn_blocking_task, runs::view::RunViews};
pub use factory_storage::storage::durations::{History, RUN_WINDOW, Range};
use factory_storage::{ProjectDatabase, storage::durations::Key};
use factory_types::ProjectId;
use factory_workflows::run_facts::TryRecord;
use nsh_core::prelude::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default, Clone)]
struct Cache {
    revision: u64,
    values: BTreeMap<Key, Arc<History>>,
}

pub(crate) fn invalidate() {
    global::<Cache>().update(|cache| {
        cache.revision = cache.revision.wrapping_add(1);
        cache.values.clear();
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    revision: u64,
    project: ProjectId,
    id: String,
    demo: bool,
}

impl Request {
    fn cached(&self, cache: &Cache) -> Option<Arc<History>> {
        // A run has a single immutable workflow id in this profile.
        if self.revision != cache.revision {
            return None;
        }
        cache.values.iter().find_map(|(key, value)| {
            (key.excluded == self.id && key.project == self.project).then(|| value.clone())
        })
    }

    fn publish(&self, current: Option<&Request>, key: Key, history: History) {
        if current == Some(self) && key.project == self.project && key.excluded == self.id {
            global::<Cache>().update(|c| {
                if c.revision == self.revision {
                    c.values.insert(key, Arc::new(history));
                }
            });
        }
    }

    fn demo_window(&self, views: &RunViews) -> Option<(Key, Vec<Vec<TryRecord>>)> {
        let workflow = &views
            .demo_runs
            .iter()
            .find(|r| r.project_id == self.project && r.id == self.id)?
            .workflow_id;
        if workflow.is_empty() {
            return None;
        }
        let mut recent = views
            .demo_runs
            .iter()
            .filter(|r| {
                r.project_id == self.project
                    && &r.workflow_id == workflow
                    && r.id != self.id
                    && r.status.is_terminal()
                    && r.finished_at.is_some()
            })
            .collect::<Vec<_>>();
        recent.sort_by_key(|r| std::cmp::Reverse((r.finished_at, r.run_number, &r.id)));
        let tries = recent
            .into_iter()
            .take(RUN_WINDOW)
            .map(|r| {
                let key = (r.project_name.clone(), r.workflow_name.clone());
                views
                    .live_view(&key, &r.id)
                    .map(|v| v.facts.tries.clone())
                    .unwrap_or_default()
            })
            .collect();
        Some((
            Key {
                project: self.project,
                workflow: workflow.clone(),
                excluded: self.id.clone(),
            },
            tries,
        ))
    }

    fn saved(&self, db: &Arc<Mutex<ProjectDatabase>>) -> Option<(Key, History)> {
        let mut workflow = None;
        let mut live = Vec::new();
        {
            let registry = runner_registry().lock().ok()?;
            for (id, run) in &registry.active_runs {
                if run.record.project_id == self.project && run.record.started_in(Some(db)) {
                    if id == &self.id {
                        workflow = Some(run.record.workflow_id.clone());
                    }
                    live.push(id.clone());
                }
            }
        }
        let db = db.lock().ok()?;
        let key = db.duration_key(&self.id).ok()?.or_else(|| {
            Some(Key {
                project: self.project,
                workflow: workflow?,
                excluded: self.id.clone(),
            })
        })?;
        if key.project != self.project {
            return None;
        }
        let history = db.past_durations(&key, &live).ok()?;
        Some((key, history))
    }
}

pub fn watch(id: Memo<String>, screen: Memo<Screen>) -> Memo<Arc<History>> {
    let cache = global::<Cache>();
    let request = computed(move || {
        if screen.get() != Screen::Main(Main::Timeline) {
            return None;
        }
        Some(Request {
            revision: cache.with(|c| c.revision),
            project: crate::selected_project_id()?,
            id: id.get(),
            demo: crate::demo_mode(),
        })
    });
    effect(move || {
        let Some(query) = request.get() else { return };
        if cache.with_untracked(|c| query.cached(c)).is_some() {
            return;
        }
        let work = if query.demo {
            let Some((key, tries)) = run_views().with_untracked(|v| query.demo_window(v)) else {
                return;
            };
            spawn_blocking_task(move || Some((key, History::from_runs(tries))))
        } else {
            let Some(db) = crate::artifacts::database() else {
                return;
            };
            let origin = query.clone();
            spawn_blocking_task(move || origin.saved(&db))
        };
        spawn(async move {
            if let Ok(Some((key, history))) = work.await {
                let active = request.get_untracked();
                query.publish(active.as_ref(), key, history);
            }
        });
    });
    computed(move || {
        request
            .with(|q| q.as_ref().and_then(|q| cache.with(|c| q.cached(c))))
            .unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::element::Runtime;

    #[test]
    fn late_replies_cannot_repopulate_after_switch_delete_retry_or_reset() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let key = Key {
            project: 1,
            workflow: "fix-issue".into(),
            excluded: "run".into(),
        };
        let reader = global::<Cache>();
        let q = Request {
            revision: 0,
            project: 1,
            id: "run".into(),
            demo: false,
        };
        for current in [
            None,
            Some(Request {
                project: 2,
                ..q.clone()
            }),
            Some(Request {
                id: "other".into(),
                ..q.clone()
            }),
            Some(Request {
                demo: true,
                ..q.clone()
            }),
        ] {
            q.publish(current.as_ref(), key.clone(), History::default());
            assert!(reader.with_untracked(|c| q.cached(c)).is_none());
        }
        q.publish(Some(&q), key.clone(), History::default());
        let hit = reader.with_untracked(|c| q.cached(c)).unwrap();
        assert!(Arc::ptr_eq(
            &hit,
            &reader.with_untracked(|c| q.cached(c)).unwrap()
        ));
        invalidate();
        q.publish(Some(&q), key.clone(), History::default());
        assert!(reader.with_untracked(|c| c.values.is_empty()));
        let again = Request { revision: 1, ..q };
        again.publish(Some(&again), key.clone(), History::default());
        assert!(reader.with_untracked(|c| c.values.contains_key(&key)));
        super::super::forget("run");
        assert!(reader.with_untracked(|c| c.values.is_empty()));
        let after = Request {
            revision: 2,
            ..again
        };
        after.publish(Some(&after), key.clone(), History::default());
        super::super::reset();
        after.publish(Some(&after), key, History::default());
        assert!(reader.with_untracked(|c| c.values.is_empty()));
    }
}
