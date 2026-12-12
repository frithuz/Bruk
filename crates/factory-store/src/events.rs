//! What each Bruk says it applied (BRUK-255): an [`AppEvent`] for each change that lands on its UI
//! thread, published during that change to every subscriber. UI tests wait on them
//! ([`EventFeed::wait_for`]) for the thing itself, rather than for text that shows before the work
//! it stands for is done, or for a row in the database; logging can follow them too.
//!
//! An event is the store's account of what it applied, not the runner's: what a run reported is its
//! `RunnerEvent`s and the history saved of them (BRUK-165).
//!
//! Each event is published on the UI thread during the change it names, so a subscriber off that
//! thread that has it needs only the engine to finish what it was running (a headless test's
//! settle) for the window to show the change. Subscribers are called there, in the middle of the
//! change, so one only keeps or passes on what it is given: it never reads or writes the app's
//! state.
//!
//! Each Bruk keeps its own subscribers with the rest of its state ([`app_events`]), as it keeps its
//! work in flight: tests open several apps side by side in one process, each hearing only its own.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use factory_chat::ChatSessionStatus;
use factory_config::AgentModuleCheck;
use factory_types::{AgentProviderId, WorkKey};
use factory_workflows::RunExecutionState;
use nsh_core::prelude::*;

/// A change a Bruk applied, published on its UI thread as the change lands ([`app_events`]).
#[derive(Clone, Debug, PartialEq)]
pub enum AppEvent {
    /// The store saved run `run_id`, number `number` of its workflow, as `status`: the status
    /// [`RunExecutionState::after`] left its view in. A run's record is saved as its end lands, as
    /// Stop Run ends it while it's held, and as Bruk quits during it.
    RunSaved {
        run_id: String,
        number: u32,
        status: RunExecutionState,
    },
    /// The module host for the Bruk folder started, with its modules loaded.
    ModuleHostStarted,
    /// Bruk keeps the names modules give their agents, and the views that show them draw them again
    /// (BRUK-251): once the module host has started, and again as a module is turned on or off.
    AgentsNamed,
    /// A check of `agent` through its module landed, and found `status`. Preferences keeps it as
    /// the agent's last check, unless a sign-out a step or chat found stands (BRUK-157).
    AgentCheckLanded {
        agent: AgentProviderId,
        status: AgentModuleCheck,
    },
    /// Work item `work_key` of project `project` gained `label` (`added`) or lost it, through the
    /// project's issue source, whose call has returned.
    IssueLabelChanged {
        project: String,
        work_key: WorkKey,
        label: String,
        added: bool,
    },
    /// A turn of chat `chat_id` ended, leaving the chat `status`, and its end has been applied.
    ChatTurnEnded {
        chat_id: String,
        status: ChatSessionStatus,
    },
    /// Bruk's settings, Preferences, were saved in its database.
    SettingsSaved,
    /// The module view `view` (`<module id>/<view id>`) holds what its module drew last: a
    /// document, or why it couldn't draw one.
    ModuleViewDrawn { view: String },
}

/// A subscriber: called with each event, on the UI thread, as it lands.
type Subscriber = Arc<dyn Fn(&AppEvent) + Send + Sync>;

/// One Bruk's subscribers to its events ([`app_events`]). Clones share them.
#[derive(Clone, Default)]
pub struct AppEvents(Arc<Mutex<Subscribers>>);

#[derive(Default)]
struct Subscribers {
    next_id: u64,
    /// By id, which is the order they subscribed in.
    by_id: BTreeMap<u64, Subscriber>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AppEvents {
    /// Calls `subscriber` with each event published from now on, on the UI thread during the
    /// change it names, until the [`Subscription`] is dropped. It only keeps or passes on what it
    /// is given: it never reads or writes the app's state.
    pub fn subscribe(
        &self,
        subscriber: impl Fn(&AppEvent) + Send + Sync + 'static,
    ) -> Subscription {
        let mut subscribers = lock(&self.0);
        let id = subscribers.next_id;
        subscribers.next_id += 1;
        subscribers.by_id.insert(id, Arc::new(subscriber));
        Subscription {
            subscribers: Arc::downgrade(&self.0),
            id,
        }
    }

    /// Keeps each event published from now on, for waits on them off the UI thread
    /// ([`EventFeed::wait_for`]), for as long as the feed or a clone of it is held.
    pub fn feed(&self) -> EventFeed {
        let heard = Arc::new(Heard::default());
        let keeping = Arc::clone(&heard);
        let subscription = self.subscribe(move |event| keeping.keep(event.clone()));
        EventFeed(Arc::new(Feed {
            heard,
            _subscription: subscription,
        }))
    }

    /// Calls each subscriber with `event`, in the order they subscribed.
    pub(crate) fn publish(&self, event: &AppEvent) {
        // Called without the lock, so a subscriber may subscribe or let go.
        let subscribers: Vec<Subscriber> = lock(&self.0).by_id.values().cloned().collect();
        for subscriber in subscribers {
            subscriber(event);
        }
    }
}

/// A subscriber's hold on a Bruk's events ([`AppEvents::subscribe`]): it hears them until this is
/// dropped.
#[must_use = "the subscriber hears events only until this is dropped"]
pub struct Subscription {
    subscribers: Weak<Mutex<Subscribers>>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(subscribers) = self.subscribers.upgrade() {
            lock(&subscribers).by_id.remove(&self.id);
        }
    }
}

/// The events a Bruk published since this was made ([`AppEvents::feed`]), kept for waits on them
/// off the UI thread: a UI test's. Clones share them.
#[derive(Clone)]
pub struct EventFeed(Arc<Feed>);

struct Feed {
    heard: Arc<Heard>,
    _subscription: Subscription,
}

#[derive(Default)]
struct Heard {
    events: Mutex<Vec<Kept>>,
    /// Signalled as each event comes, so a wait looks again.
    came: Condvar,
}

struct Kept {
    event: AppEvent,
    /// A wait took it ([`EventFeed::wait_for`]).
    taken: bool,
}

impl Heard {
    fn keep(&self, event: AppEvent) {
        lock(&self.events).push(Kept {
            event,
            taken: false,
        });
        self.came.notify_all();
    }
}

impl EventFeed {
    /// Waits for an event `matches` takes, for `timeout` at most, and gives it: the first that no
    /// earlier wait took, one that came before this wait counting. It takes it, so the next wait for
    /// the same event waits for another. Gives what came instead once its time is up. Call it off
    /// the UI thread, where events are published.
    pub fn wait_for(
        &self,
        timeout: Duration,
        mut matches: impl FnMut(&AppEvent) -> bool,
    ) -> Result<AppEvent, NoEvent> {
        let deadline = Instant::now() + timeout;
        let heard = &self.0.heard;
        let mut events = lock(&heard.events);
        let mut looked = 0;
        loop {
            if let Some(kept) = events[looked..]
                .iter_mut()
                .find(|kept| !kept.taken && matches(&kept.event))
            {
                kept.taken = true;
                return Ok(kept.event.clone());
            }
            looked = events.len();
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(NoEvent {
                    after: timeout,
                    heard: events
                        .iter()
                        .map(|kept| (kept.event.clone(), kept.taken))
                        .collect(),
                });
            }
            events = heard
                .came
                .wait_timeout(events, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Every event heard so far, in the order they came, whether a wait took it or not.
    pub fn heard(&self) -> Vec<AppEvent> {
        lock(&self.0.heard.events)
            .iter()
            .map(|kept| kept.event.clone())
            .collect()
    }
}

/// What a wait for an event found once its time was up: no event it waited for.
#[derive(Clone, Debug, PartialEq)]
pub struct NoEvent {
    /// How long it waited.
    pub after: Duration,
    /// Every event the feed heard, in the order they came, and whether an earlier wait took it.
    pub heard: Vec<(AppEvent, bool)>,
}

impl fmt::Display for NoEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "The event waited for never came in {} ms.",
            self.after.as_millis()
        )?;
        if self.heard.is_empty() {
            return f.write_str(" Bruk published none.");
        }
        f.write_str(" Bruk published:")?;
        for (event, taken) in &self.heard {
            write!(f, "\n- {event:?}")?;
            if *taken {
                f.write_str(" (an earlier wait took it)")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for NoEvent {}

/// Where a Bruk keeps its subscribers, with the rest of its state.
#[derive(Clone, Default)]
struct BrukEvents(AppEvents);

/// This Bruk's events, to subscribe to. Call it on the UI thread. Outside an engine, each call
/// gives subscribers of their own, which hear nothing.
pub fn app_events() -> AppEvents {
    try_global::<BrukEvents>().map_or_else(AppEvents::default, |bruk| {
        bruk.with_untracked(|bruk| bruk.0.clone())
    })
}

/// Says `event` to this Bruk's subscribers. Call it on the UI thread, during the change `event`
/// names.
pub(crate) fn publish(event: AppEvent) {
    app_events().publish(&event);
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    const PAUSE: Duration = Duration::from_millis(100);
    const LIMIT: Duration = Duration::from_secs(5);

    fn saved(number: u32, status: RunExecutionState) -> AppEvent {
        AppEvent::RunSaved {
            run_id: format!("run-{number}"),
            number,
            status,
        }
    }

    #[test]
    fn each_subscriber_hears_each_event_until_it_lets_go() {
        let events = AppEvents::default();
        let (first, second) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        );
        let hearing = |heard: &Arc<Mutex<Vec<AppEvent>>>| {
            let heard = Arc::clone(heard);
            move |event: &AppEvent| lock(&heard).push(event.clone())
        };
        let first_holds = events.subscribe(hearing(&first));
        let second_holds = events.subscribe(hearing(&second));
        events.publish(&AppEvent::ModuleHostStarted);
        drop(first_holds);
        events.publish(&AppEvent::AgentsNamed);
        assert_eq!(*lock(&first), [AppEvent::ModuleHostStarted]);
        assert_eq!(
            *lock(&second),
            [AppEvent::ModuleHostStarted, AppEvent::AgentsNamed]
        );
        drop(second_holds);
        assert!(lock(&events.0).by_id.is_empty());
    }

    #[test]
    fn a_wait_takes_an_event_that_came_already_or_comes_while_it_waits() {
        let events = AppEvents::default();
        let feed = events.feed();
        events.publish(&saved(1, RunExecutionState::Stopped));
        events.publish(&AppEvent::SettingsSaved);
        let stopped = |event: &AppEvent| {
            matches!(
                event,
                AppEvent::RunSaved {
                    status: RunExecutionState::Stopped,
                    ..
                }
            )
        };
        // One that came before the wait counts.
        assert_eq!(
            feed.wait_for(Duration::ZERO, stopped),
            Ok(saved(1, RunExecutionState::Stopped))
        );
        // Taken, it doesn't count again: the next wait waits for another, published meanwhile.
        let publisher = thread::spawn(move || {
            thread::park_timeout(PAUSE);
            events.publish(&saved(2, RunExecutionState::Stopped));
            events
        });
        assert_eq!(
            feed.wait_for(LIMIT, stopped),
            Ok(saved(2, RunExecutionState::Stopped))
        );
        drop(publisher.join().unwrap());
        assert_eq!(
            feed.heard(),
            [
                saved(1, RunExecutionState::Stopped),
                AppEvent::SettingsSaved,
                saved(2, RunExecutionState::Stopped),
            ]
        );
    }

    #[test]
    fn a_wait_that_runs_out_says_what_came_instead() {
        let events = AppEvents::default();
        let feed = events.feed();
        let none = feed.wait_for(Duration::ZERO, |_| true).unwrap_err();
        assert_eq!(
            none.to_string(),
            "The event waited for never came in 0 ms. Bruk published none."
        );
        events.publish(&AppEvent::ModuleHostStarted);
        events.publish(&saved(3, RunExecutionState::Succeeded));
        feed.wait_for(Duration::ZERO, |event| {
            event == &AppEvent::ModuleHostStarted
        })
        .unwrap();
        let none = feed
            .wait_for(PAUSE, |event| event == &AppEvent::AgentsNamed)
            .unwrap_err();
        assert_eq!(
            none.heard,
            [
                (AppEvent::ModuleHostStarted, true),
                (saved(3, RunExecutionState::Succeeded), false),
            ]
        );
        assert_eq!(
            none.to_string(),
            "The event waited for never came in 100 ms. Bruk published:\n\
             - ModuleHostStarted (an earlier wait took it)\n\
             - RunSaved { run_id: \"run-3\", number: 3, status: Succeeded }"
        );
    }

    /// A feed hears only what was published once it was made, and lets go once dropped.
    #[test]
    fn a_feed_keeps_what_comes_while_it_is_held() {
        let events = AppEvents::default();
        events.publish(&AppEvent::SettingsSaved);
        let feed = events.feed();
        let clone = feed.clone();
        events.publish(&AppEvent::AgentsNamed);
        assert_eq!(clone.heard(), [AppEvent::AgentsNamed]);
        drop((feed, clone));
        assert!(lock(&events.0).by_id.is_empty());
    }

    /// Each Bruk keeps its own subscribers: tests side by side hear only their own app's events.
    #[test]
    fn each_bruk_hears_only_its_own_events() {
        let (ours, theirs) = (
            nsh_core::element::Runtime::default(),
            nsh_core::element::Runtime::default(),
        );
        let our_feed = {
            let _entered = ours.enter();
            app_events().feed()
        };
        {
            let _entered = theirs.enter();
            publish(AppEvent::SettingsSaved);
        }
        {
            let _entered = ours.enter();
            publish(AppEvent::AgentsNamed);
        }
        assert_eq!(our_feed.heard(), [AppEvent::AgentsNamed]);
        // Outside an engine there's no Bruk to hear.
        publish(AppEvent::ModuleHostStarted);
        assert_eq!(our_feed.heard(), [AppEvent::AgentsNamed]);
    }
}

/// Each event, published by the change it names.
#[cfg(test)]
mod published {
    use std::sync::Arc;

    use factory_chat::{ChatEvent, ChatSession, ChatSessionStatus};
    use factory_module_api::views::ViewDocument;
    use factory_storage::ProjectDatabase;
    use factory_types::{AgentProviderId, ProjectSandboxMode};
    use factory_workflows::RunExecutionState;
    use nsh_core::element::Runtime;
    use tempfile::TempDir;

    use super::*;
    use crate::state::update_app_state;
    use crate::tests::{ended_fix_run, state_for};

    /// A Bruk on a database of its own in `temp`, its state in place, and a feed of its events.
    fn bruk(temp: &TempDir) -> (Runtime, EventFeed) {
        let runtime = Runtime::default();
        let feed = {
            let _entered = runtime.enter();
            let state = state_for(&temp.path().join("factory.db"));
            update_app_state(|s| s.set(state));
            app_events().feed()
        };
        (runtime, feed)
    }

    #[test]
    fn a_run_saved_says_so_once_its_record_is_in_the_database() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        let db = ProjectDatabase::open(temp.path().join("factory.db")).unwrap();
        let project = db
            .register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        let run = ended_fix_run("run-7", &project, 7, RunExecutionState::Stopped, 1_000);
        crate::runs::save_run_record(&db, &run).unwrap();
        assert_eq!(
            feed.heard(),
            [AppEvent::RunSaved {
                run_id: "run-7".to_owned(),
                number: 7,
                status: RunExecutionState::Stopped,
            }]
        );
        let saved = db.get_workflow_run_by_id("run-7").unwrap().unwrap();
        assert_eq!(saved.status, RunExecutionState::Stopped);
    }

    /// Starts a module host with no modules in this Bruk's slot.
    fn host_started(temp: &TempDir) {
        let slot = crate::host::module_host_slot();
        let start = slot.begin_start();
        let host = factory_modules::ModuleHost::start(
            factory_modules::ModuleHostConfig::new(temp.path().join("modules")),
            Vec::new(),
        );
        slot.started(start, Arc::new(host));
    }

    #[test]
    fn the_host_starting_says_so_and_then_that_its_agents_are_named() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        host_started(&temp);
        crate::agent_pages::modules_started();
        assert_eq!(
            feed.heard(),
            [AppEvent::ModuleHostStarted, AppEvent::AgentsNamed]
        );
    }

    /// A module turned on or off names its agents again; while the host starts, there's nothing to
    /// name them from.
    #[test]
    fn agents_are_named_again_as_a_module_is_turned_on_or_off() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        crate::agent_pages::refresh_module_agents();
        assert_eq!(feed.heard(), []);
        host_started(&temp);
        crate::agent_pages::refresh_module_agents();
        assert_eq!(feed.heard(), [AppEvent::AgentsNamed]);
    }

    #[test]
    fn an_issue_label_changed_says_so_once_its_source_answered() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        use crate::work_queue::source::working_label_updated;
        use factory_types::{ProjectSourceId, WorkKind};
        let repo = ProjectSourceId::new("team:repo");
        let issue = WorkKey::new(repo.clone(), WorkKind::Issue, 42);
        let pr = WorkKey::new(repo, WorkKind::PullRequest, 42);
        let plan = WorkKey::new(ProjectSourceId::new("marketing"), WorkKind::Issue, 42);
        working_label_updated("web", issue.clone(), "#42", true, Ok(()));
        working_label_updated("web", pr.clone(), "#42", false, Ok(()));
        working_label_updated("web", plan.clone(), "MKT-42", true, Ok(()));
        // A change the source refused changed nothing: the status line says why.
        working_label_updated(
            "web",
            issue.clone(),
            "#42",
            true,
            Err("gh: not found".to_owned()),
        );
        let changed = |work_key, added| AppEvent::IssueLabelChanged {
            project: "web".to_owned(),
            work_key,
            label: factory_github::AGENT_WORKING_LABEL.to_owned(),
            added,
        };
        assert_eq!(
            feed.heard(),
            [
                changed(issue, true),
                changed(pr, false),
                changed(plan, true)
            ]
        );
        assert_eq!(
            crate::shell::shell().with_untracked(|shell| shell.status_message.clone()),
            Some("Could not add 'agent-working' label on #42: gh: not found".to_owned())
        );
    }

    #[test]
    fn a_chat_turn_ended_says_how_it_left_the_chat() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        let chat = |id: &str, finished: Option<ChatSessionStatus>| {
            let mut chat = ChatSession::new(
                id,
                1,
                "web",
                AgentProviderId::from_static("claude"),
                None,
                None,
                ProjectSandboxMode::default(),
                0,
            );
            chat.push_user_message("Hello", 1);
            chat.apply_event(&ChatEvent::TurnStarted, 1);
            if let Some(status) = finished {
                chat.apply_event(
                    &ChatEvent::TurnFinished {
                        status,
                        error: None,
                    },
                    2,
                );
            }
            chat
        };
        update_app_state(|s| {
            for (id, finished) in [
                ("replied", Some(ChatSessionStatus::Idle)),
                ("cut-off", None),
            ] {
                s.chats
                    .chat_sessions
                    .insert(id.to_owned(), chat(id, finished));
            }
        });
        crate::chats::turns::turn_over("replied", Some(ChatSessionStatus::Idle));
        // A turn whose thread ended without reporting back leaves its chat failed.
        crate::chats::turns::turn_over("cut-off", None);
        // A chat deleted while it replied ends as its turn said.
        crate::chats::turns::turn_over("deleted", Some(ChatSessionStatus::Stopped));
        let ended = |id: &str, status| AppEvent::ChatTurnEnded {
            chat_id: id.to_owned(),
            status,
        };
        assert_eq!(
            feed.heard(),
            [
                ended("replied", ChatSessionStatus::Idle),
                ended("cut-off", ChatSessionStatus::Failed),
                ended("deleted", ChatSessionStatus::Stopped),
            ]
        );
    }

    #[test]
    fn settings_saved_says_so_only_once_they_are_in_the_database() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        let persist = || {
            update_app_state(|s| s.core.persist_preferences(s.prefs_window, s.secrets));
        };
        persist();
        assert_eq!(feed.heard(), [AppEvent::SettingsSaved]);
        // With no database, nothing is saved.
        update_app_state(|s| s.core.db = None);
        persist();
        assert_eq!(feed.heard(), [AppEvent::SettingsSaved]);
    }

    #[test]
    fn a_module_view_drawn_says_so_unless_a_newer_drawing_was_asked_for() {
        let temp = TempDir::new().unwrap();
        let (runtime, feed) = bruk(&temp);
        let _entered = runtime.enter();
        crate::module_views::view_drawn::<String>(
            "acme.insights/coverage".to_owned(),
            0,
            Ok(Ok(ViewDocument::new())),
        );
        assert!(
            crate::module_views::module_view("acme.insights", "coverage")
                .document
                .is_some()
        );
        // An answer for a drawing a newer one overtook is left for that one.
        crate::module_views::view_drawn(
            "acme.insights/coverage".to_owned(),
            3,
            Ok(Err("the module failed")),
        );
        // A drawing that failed is drawn too: the view says why.
        crate::module_views::view_drawn(
            "acme.insights/cost".to_owned(),
            0,
            Ok(Err("the module failed")),
        );
        assert_eq!(
            crate::module_views::module_view("acme.insights", "cost").error,
            Some("the module failed".to_owned())
        );
        let drawn = |view: &str| AppEvent::ModuleViewDrawn {
            view: view.to_owned(),
        };
        assert_eq!(
            feed.heard(),
            [drawn("acme.insights/coverage"), drawn("acme.insights/cost")]
        );
    }
}
