//! Chat saves and deletions, written to the database on a thread of their own in the order they
//! were asked for, so that saving a long transcript never holds up the UI.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError},
};

use factory_chat::ChatSession;
use factory_storage::ProjectDatabase;

use crate::in_flight::{Activity, work_in_flight};

/// What to write of a chat.
enum ChatWrite {
    Save(Box<ChatSession>),
    Delete,
}

/// A chat write waiting for the writer thread, with the database it goes to.
struct PendingWrite {
    db: Arc<Mutex<ProjectDatabase>>,
    chat_id: String,
    write: ChatWrite,
    /// Busy in the Bruk's work in flight until it has been written.
    _writing: Activity,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<PendingWrite>,
    /// The writer thread is writing one it took off `pending`.
    writing: bool,
    /// The writer thread is running.
    started: bool,
}

struct ChatSaves {
    queue: Mutex<Queue>,
    /// Signalled when a write is queued and when the writer has finished one.
    changed: Condvar,
}

fn chat_saves() -> &'static ChatSaves {
    static SAVES: OnceLock<ChatSaves> = OnceLock::new();
    SAVES.get_or_init(|| ChatSaves {
        queue: Mutex::new(Queue::default()),
        changed: Condvar::new(),
    })
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Saves `session` to `db`. A save of the same chat still waiting is replaced by this one. Until
/// it's written, it's busy in this Bruk's work in flight. Call it on the UI thread.
pub(crate) fn save(db: &Arc<Mutex<ProjectDatabase>>, session: ChatSession) {
    let chat_id = session.id.clone();
    enqueue(db, chat_id, ChatWrite::Save(Box::new(session)));
}

/// Deletes the chat `chat_id` from `db`. Saves of it still waiting are dropped. Until it's done,
/// it's busy in this Bruk's work in flight. Call it on the UI thread.
pub(crate) fn delete(db: &Arc<Mutex<ProjectDatabase>>, chat_id: &str) {
    enqueue(db, chat_id.to_owned(), ChatWrite::Delete);
}

fn enqueue(db: &Arc<Mutex<ProjectDatabase>>, chat_id: String, write: ChatWrite) {
    let saves = chat_saves();
    let mut queue = lock(&saves.queue);
    let same_chat =
        |pending: &PendingWrite| Arc::ptr_eq(&pending.db, db) && pending.chat_id == chat_id;
    match write {
        ChatWrite::Save(session) => {
            // Only the latest save of a chat counts, but it can't go before a deletion of it.
            if let Some(pending) = queue.pending.iter_mut().rev().find(|p| same_chat(p))
                && let ChatWrite::Save(waiting) = &mut pending.write
            {
                *waiting = session;
                return;
            }
            let writing = work_in_flight().start(format!("saving chat {chat_id}"));
            queue.pending.push_back(PendingWrite {
                db: Arc::clone(db),
                chat_id,
                write: ChatWrite::Save(session),
                _writing: writing,
            });
        }
        ChatWrite::Delete => {
            queue.pending.retain(|pending| !same_chat(pending));
            let writing = work_in_flight().start(format!("deleting chat {chat_id}"));
            queue.pending.push_back(PendingWrite {
                db: Arc::clone(db),
                chat_id,
                write: ChatWrite::Delete,
                _writing: writing,
            });
        }
    }
    if !queue.started {
        match std::thread::Builder::new()
            .name("bruk-chat-saves".to_owned())
            .spawn(write_chats)
        {
            Ok(_) => queue.started = true,
            Err(err) => {
                // Written here instead, as they were before there was a writer thread.
                log::error!(target: "bruk::storage", "chat_saves.thread_failed err={err}");
                let pending: Vec<PendingWrite> = queue.pending.drain(..).collect();
                drop(queue);
                pending.into_iter().for_each(write_one);
                return;
            }
        }
    }
    saves.changed.notify_all();
}

/// The writer thread: writes what's queued, oldest first, for as long as Bruk runs.
fn write_chats() {
    let saves = chat_saves();
    loop {
        let next = {
            let mut queue = lock(&saves.queue);
            loop {
                if let Some(next) = queue.pending.pop_front() {
                    queue.writing = true;
                    break next;
                }
                queue = saves
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let chat_id = next.chat_id.clone();
        if crate::jobs::catch_worker_panic(|| write_one(next)).is_err() {
            log::error!(target: "bruk::storage", "chat_saves.write_panicked chat_id={chat_id}");
        }
        lock(&saves.queue).writing = false;
        saves.changed.notify_all();
    }
}

fn write_one(pending: PendingWrite) {
    let chat_id = &pending.chat_id;
    let Ok(db) = pending.db.lock() else {
        log::error!(
            target: "bruk::storage",
            "db.chat_write_failed chat_id={chat_id} err=could not lock database"
        );
        return;
    };
    match &pending.write {
        ChatWrite::Save(session) => {
            if let Err(err) = db.save_chat_session(session) {
                log::error!(
                    target: "bruk::storage",
                    "db.save_chat_session_failed chat_id={chat_id} err={err}"
                );
            }
        }
        ChatWrite::Delete => {
            if let Err(err) = db.delete_chat_session(chat_id) {
                log::error!(
                    target: "bruk::storage",
                    "db.delete_chat_session_failed chat_id={chat_id} err={err}"
                );
            }
        }
    }
}

/// Waits until every chat save and deletion asked for so far has been written, by any Bruk in the
/// process: Bruk quitting waits for its own this way. Never call it holding a database's lock: the
/// writer needs it.
pub(crate) fn flush() {
    let saves = chat_saves();
    let mut queue = lock(&saves.queue);
    while !queue.pending.is_empty() || queue.writing {
        queue = saves
            .changed
            .wait(queue)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use factory_chat::ChatEntry;
    use factory_types::{AgentProviderId, ProjectSandboxMode};
    use tempfile::TempDir;

    use super::*;

    fn chat(db: &ProjectDatabase, id: &str, message: &str) -> ChatSession {
        let project = db.list_projects().unwrap().remove(0);
        let mut chat = ChatSession::new(
            id,
            project.id,
            project.name,
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::default(),
            1,
        );
        chat.push_user_message(message, 1);
        chat
    }

    fn database(temp: &TempDir) -> Arc<Mutex<ProjectDatabase>> {
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        db.register_project("api", &repo, "main", "").unwrap();
        Arc::new(Mutex::new(db))
    }

    fn messages(chat: &ChatSession) -> Vec<String> {
        chat.entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::User { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn saves_land_in_order_and_the_latest_save_of_a_chat_wins() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let account = work_in_flight();
        let temp = TempDir::new().unwrap();
        let db = database(&temp);
        let first = chat(&db.lock().unwrap(), "chat-1", "one");
        let mut second = first.clone();
        second.push_user_message("two", 2);
        let other = chat(&db.lock().unwrap(), "chat-2", "other");
        let held = db.lock().unwrap();
        save(&db, other);
        save(&db, first);
        save(&db, second);
        // Each chat's save is busy in the Bruk's work in flight until written; the save that
        // replaced one waiting is the same.
        assert_eq!(account.busy(), ["saving chat chat-2", "saving chat chat-1"]);
        drop(held);
        account
            .wait_until_idle(std::time::Duration::from_secs(10))
            .unwrap();
        flush();

        let saved = db.lock().unwrap().list_chat_sessions().unwrap();
        let by_id = |id: &str| saved.iter().find(|chat| chat.id == id).unwrap();
        assert_eq!(messages(by_id("chat-1")), ["one", "two"]);
        assert_eq!(messages(by_id("chat-2")), ["other"]);
    }

    #[test]
    fn a_deletion_drops_the_saves_before_it_and_is_not_undone_by_them() {
        let temp = TempDir::new().unwrap();
        let db = database(&temp);
        let kept = chat(&db.lock().unwrap(), "chat-1", "kept");
        save(&db, kept.clone());
        flush();
        save(&db, kept);
        delete(&db, "chat-1");
        flush();
        assert!(db.lock().unwrap().list_chat_sessions().unwrap().is_empty());

        // A chat saved again after its deletion was asked for is saved.
        save(&db, chat(&db.lock().unwrap(), "chat-1", "back"));
        flush();
        assert_eq!(db.lock().unwrap().list_chat_sessions().unwrap().len(), 1);
    }
}
