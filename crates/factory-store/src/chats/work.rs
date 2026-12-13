//! A chat turn in its Bruk's work in flight (BRUK-254), from its start until its end has been saved
//! and applied: busy until it has started, while it stops, while a question a person answered
//! waits for the agent to take it, and from its end until that has been applied; parked while its
//! agent works, which is outside the app. What the agent sends meanwhile is busy on its way to the
//! window ([`crate::jobs::forward_to_ui`]).

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use factory_chat::ChatEvent;

use crate::in_flight::{Activity, work_in_flight};

/// What a chat's running turn is doing, as its Bruk's work in flight sees it.
pub(crate) struct TurnWork {
    /// The chat, as a wait that runs out names it: `chat 'Hello'`.
    name: String,
    /// Until the turn's work is done ([`TurnWork::done`]).
    activity: Mutex<Option<Activity>>,
    state: Mutex<TurnState>,
}

#[derive(Default)]
struct TurnState {
    started: bool,
    stopping: bool,
    /// Questions a person answered, by prompt id, that the agent hasn't said it took yet.
    answered: BTreeSet<String>,
    /// Its end has landed: it's being saved and applied.
    ending: bool,
}

impl TurnState {
    fn doing(&self) -> (bool, &'static str) {
        if self.ending {
            (true, "saving its end")
        } else if self.stopping {
            (true, "stopping")
        } else if !self.answered.is_empty() {
            (true, "going on after a question was answered")
        } else if self.started {
            (false, "waiting on its agent")
        } else {
            (true, "starting")
        }
    }

    fn landed(&mut self, event: &ChatEvent) {
        match event {
            ChatEvent::TurnStarted => self.started = true,
            ChatEvent::PermissionSettled { prompt_id, .. } => {
                self.answered.remove(prompt_id);
            }
            ChatEvent::TurnFinished { .. } => self.ending = true,
            _ => {}
        }
    }
}

impl TurnWork {
    /// A turn of chat `name` (`chat 'Hello'`) starting, busy. Call it on the UI thread.
    pub(crate) fn start(name: String) -> Self {
        let state = TurnState::default();
        let (busy, doing) = state.doing();
        let activity = work_in_flight().start(format!("{name}: {doing}"));
        activity.set(busy);
        Self {
            name,
            activity: Mutex::new(Some(activity)),
            state: Mutex::new(state),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TurnState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut TurnState)) {
        let mut state = self.lock();
        change(&mut state);
        let (busy, doing) = state.doing();
        if let Some(activity) = self
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            activity.set_with_label(busy, format!("{}: {doing}", self.name));
        }
    }

    /// Events of the turn have landed, about to be applied.
    pub(crate) fn landed(&self, events: &[ChatEvent]) {
        self.change(|state| events.iter().for_each(|event| state.landed(event)));
    }

    /// A person stopped it: it's busy until its end has been applied.
    pub(crate) fn stopping(&self) {
        self.change(|state| state.stopping = true);
    }

    /// A person answered question `prompt_id`, which the agent took: it's busy until the agent
    /// says so.
    pub(crate) fn question_answered(&self, prompt_id: &str) {
        self.change(|state| {
            state.answered.insert(prompt_id.to_owned());
        });
    }

    /// The turn's work is done: its end has been applied, or what applied its events has gone.
    pub(crate) fn done(&self) {
        let activity = self
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(activity);
    }
}

/// Has a turn's work done ([`TurnWork::done`]) once dropped.
pub(crate) struct TurnWorkDone(pub(crate) std::sync::Arc<TurnWork>);

impl Drop for TurnWorkDone {
    fn drop(&mut self) {
        self.0.done();
    }
}

#[cfg(test)]
mod tests {
    use factory_chat::ChatSessionStatus;
    use factory_modules::PromptSettled;

    use super::*;

    fn finished() -> ChatEvent {
        ChatEvent::TurnFinished {
            status: ChatSessionStatus::Idle,
            error: None,
        }
    }

    #[test]
    fn a_turn_is_busy_until_it_starts_parked_while_its_agent_works_and_busy_from_its_end() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let account = work_in_flight();
        let turn = TurnWork::start("chat 'Hello'".to_owned());
        assert_eq!(account.busy(), ["chat 'Hello': starting"]);
        turn.landed(&[ChatEvent::TurnStarted]);
        assert!(account.is_idle());
        turn.question_answered("q-1");
        assert_eq!(
            account.busy(),
            ["chat 'Hello': going on after a question was answered"]
        );
        turn.landed(&[ChatEvent::PermissionSettled {
            prompt_id: "q-1".to_owned(),
            how: PromptSettled::Allowed,
        }]);
        assert!(account.is_idle());
        turn.landed(&[finished()]);
        assert_eq!(account.busy(), ["chat 'Hello': saving its end"]);
        turn.done();
        assert!(account.is_idle());
    }

    #[test]
    fn a_stopped_turn_is_busy_until_its_end_has_been_applied() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let account = work_in_flight();
        let turn = std::sync::Arc::new(TurnWork::start("chat 'Hello'".to_owned()));
        turn.landed(&[ChatEvent::TurnStarted]);
        turn.stopping();
        assert_eq!(account.busy(), ["chat 'Hello': stopping"]);
        drop(TurnWorkDone(std::sync::Arc::clone(&turn)));
        assert!(account.is_idle());
    }
}
