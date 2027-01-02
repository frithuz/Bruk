//! Share reading state with the inspector and Inbox. Publish a change
//! only after SQLite accepts it. Never write demo marks to a real run.
use super::{Target, with_request};
use crate::{artifacts::database, jobs::run_in_background, shell::set_status_message};
use factory_types::ProjectId;
use factory_workflows::run_description::{
    Description,
    change::{Bookmark, BookmarkStatus, Change},
};
use nsh_core::{element::untracked, prelude::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

type Key = (ProjectId, String, bool);

#[derive(Default, Clone)]
struct Marks {
    loaded: Option<Vec<Bookmark>>,
    saving: BTreeSet<(String, String)>,
    failed: bool,
}

#[derive(Default, Clone)]
struct Cache(BTreeMap<Key, Marks>);

pub(crate) fn reset() {
    global::<Cache>().set(Cache::default());
}
pub(crate) fn forget(run: &str) {
    global::<Cache>().update(|c| c.0.retain(|(_, id, _), _| id != run));
}

impl Target {
    /// A gate's manifest is frozen when it opens. It is safe to
    /// read once, without subscribing to later checkout changes.
    pub fn original(&self) -> Option<Change> {
        untracked(|| {
            with_request(&self.gate, |view, t| {
                if self != &t {
                    return None;
                }
                let snapshot = view.facts.changes.gates.get(&self.gate)?;
                Some(Description::from_view(view).change(view, snapshot))
            })
            .flatten()
        })
    }
}

#[derive(Clone, Copy)]
pub struct Bookmarks(Stored<Key>);

impl Bookmarks {
    pub fn open(project: ProjectId, run: &str) -> Self {
        let demo = untracked(crate::demo_mode);
        let key = (project, run.to_owned(), demo);
        let cache = global::<Cache>();
        let book = Self(stored(key.clone()));
        if cache.with_untracked(|c| c.0.get(&key).is_some_and(|s| !s.failed)) {
            return book;
        }
        let db = untracked(database);
        cache.update(|c| {
            c.0.insert(
                key.clone(),
                Marks {
                    loaded: demo.then(Vec::new),
                    failed: !demo && db.is_none(),
                    ..Default::default()
                },
            );
        });
        if let Some(db) = db {
            let worker = db.clone();
            let id = run.to_owned();
            run_in_background(
                "Reading Seen marks",
                move || worker.lock().ok()?.review_bookmarks(project, &id).ok(),
                move |result| {
                    if !database().is_some_and(|now| Arc::ptr_eq(&db, &now)) {
                        return;
                    }
                    global::<Cache>().update(|c| {
                        if let Some(s) = c.0.get_mut(&key) {
                            s.loaded = result.ok().flatten();
                            s.failed = s.loaded.is_none();
                        }
                    });
                },
            );
        }
        book
    }

    pub fn failed(self) -> bool {
        self.0
            .with(|key| global::<Cache>().with(|c| c.0.get(key).is_none_or(|m| m.failed)))
    }

    pub fn status(self, mark: &Bookmark) -> Option<BookmarkStatus> {
        self.0.with(|key| {
            global::<Cache>().with(|c| Some(mark.status(c.0.get(key)?.loaded.as_deref()?)))
        })
    }

    pub fn count(self, marks: &[Bookmark]) -> Option<usize> {
        self.0.with(|key| {
            global::<Cache>().with(|c| {
                let saved = c.0.get(key)?.loaded.as_deref()?;
                Some(
                    marks
                        .iter()
                        .filter(|m| m.status(saved) == BookmarkStatus::Seen)
                        .count(),
                )
            })
        })
    }

    pub fn set(self, mark: Bookmark, seen: bool) {
        let key = self.0.get();
        let section = (mark.context.clone(), mark.section.clone());
        let mut start = false;
        global::<Cache>().update(|c| {
            if let Some(s) = c.0.get_mut(&key) {
                start = s.loaded.is_some() && s.saving.insert(section.clone());
            }
        });
        if !start {
            return;
        }
        let update = mark.clone();
        let finish = move |key: Key, success: bool| {
            global::<Cache>().update(|c| {
                let Some(s) = c.0.get_mut(&key) else { return };
                s.saving.remove(&section);
                if success && let Some(saved) = s.loaded.as_mut() {
                    saved.retain(|m| m.context != mark.context || m.section != mark.section);
                    if seen {
                        saved.push(mark);
                    }
                }
            });
            if !success {
                set_status_message("Couldn’t save the Seen mark. Check storage and try again.");
            }
        };
        if key.2 {
            finish(key, true);
            return;
        }
        let Some(db) = database() else {
            finish(key, false);
            return;
        };
        let worker = db.clone();
        let (project, id, _) = key.clone();

        run_in_background(
            "Saving Seen mark",
            move || {
                worker
                    .lock()
                    .ok()?
                    .set_review_bookmark(project, &id, &update, seen)
                    .ok()
            },
            move |result| {
                if database().is_some_and(|now| Arc::ptr_eq(&db, &now)) {
                    finish(key, matches!(result, Ok(Some(true))));
                }
            },
        );
    }
}
