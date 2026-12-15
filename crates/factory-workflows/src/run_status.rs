//! A run's status, and the one function that changes it (BRUK-166).
//!
//! [`RunExecutionState::after`] takes the state a run is in and what happened to it, and gives
//! the state it goes to, or refuses a change that makes no sense, such as a run that succeeded
//! starting a step. The runner, the fold of a run's events into its view, the store and the run
//! view's own controls change a run's status only through it, by way of
//! [`RunExecutionState::change`], which logs each change and each change it refuses.

use std::fmt;

use thiserror::Error;

use crate::workflow_run::RunExecutionState;

/// What a held run waits for: one for each held [`RunExecutionState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunHold {
    Operator,
    /// An agent or model a step ahead uses can't be reached, or a read-only step moved its
    /// checkout ([`RunExecutionState::Frozen`]).
    Frozen,
    /// The agent of a step ahead needs signing in again ([`RunExecutionState::NeedsSignIn`]).
    NeedsSignIn,
    /// An agent step's agent sent nothing for the step timeout ([`RunExecutionState::TimedOut`]).
    TimedOut,
    /// An earlier step changed the agents' settings ([`RunExecutionState::SettingsChanged`]).
    SettingsChanged,
    /// A parallel block's lanes' changes conflict ([`RunExecutionState::MergeConflict`]).
    MergeConflict,
}

impl RunHold {
    /// The state of a run held this way.
    pub fn state(self) -> RunExecutionState {
        match self {
            Self::Operator => RunExecutionState::Paused,
            Self::Frozen => RunExecutionState::Frozen,
            Self::NeedsSignIn => RunExecutionState::NeedsSignIn,
            Self::TimedOut => RunExecutionState::TimedOut,
            Self::SettingsChanged => RunExecutionState::SettingsChanged,
            Self::MergeConflict => RunExecutionState::MergeConflict,
        }
    }

    /// How a run in `state` is held, or `None` when `state` isn't a held one.
    pub fn of(state: RunExecutionState) -> Option<Self> {
        match state {
            RunExecutionState::Paused => Some(Self::Operator),
            RunExecutionState::Pausing | RunExecutionState::Resuming => None,
            RunExecutionState::Frozen => Some(Self::Frozen),
            RunExecutionState::NeedsSignIn => Some(Self::NeedsSignIn),
            RunExecutionState::TimedOut => Some(Self::TimedOut),
            RunExecutionState::SettingsChanged => Some(Self::SettingsChanged),
            RunExecutionState::MergeConflict => Some(Self::MergeConflict),
            RunExecutionState::Interrupted
            | RunExecutionState::Running
            | RunExecutionState::WaitingForSetup
            | RunExecutionState::NeedsApproval
            | RunExecutionState::Succeeded
            | RunExecutionState::Failed
            | RunExecutionState::Stopped => None,
        }
    }
}

/// What happened to a run, as far as its status goes: what [`RunExecutionState::after`] takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatusEvent {
    /// The worker exited without committing a terminal outcome.
    Interrupted,
    /// The operator confirmed recovery after verification.
    Recovered,
    /// Its runner started it at its first step.
    Started,
    /// It goes on from where it was held: Resume or Retry Step, then its runner.
    Resumed,
    /// It failed at a step that can run again, and Retry Step runs that step again (BRUK-250),
    /// then its runner goes on from there.
    Retried,
    /// One of its steps started.
    StepStarted,
    PauseRequested,
    ResumeRequested,
    /// Waiting for a decision before opening a session.
    SetupRequested,
    /// The operator settled the session setup question.
    Unpaused,
    /// A step waits for someone's approval.
    ApprovalRequested,
    /// Someone approved the review gate in the run view of a run no runner runs (Demo Mode's),
    /// which completes it.
    Approved,
    /// It stopped before a step, or at one, held as the hold says; or what holds it changed.
    Held(RunHold),
    /// Its runner finished every step.
    Succeeded,
    /// Its runner ended it on a step's failure.
    Failed,
    /// Stop Run, Bruk quitting during it, or a held run stopped; or its runner ended on any of
    /// them.
    Stopped,
}

impl RunStatusEvent {
    /// What happened to a run whose runner ended leaving it `state`
    /// (`RunnerEvent::RunFinished`): it succeeded, failed, stopped or was held. `None` for a
    /// state no run ends in, such as running or waiting for approval.
    pub fn ended_as(state: RunExecutionState) -> Option<Self> {
        match state {
            RunExecutionState::Succeeded => Some(Self::Succeeded),
            RunExecutionState::Failed => Some(Self::Failed),
            RunExecutionState::Stopped => Some(Self::Stopped),
            RunExecutionState::Interrupted => Some(Self::Interrupted),
            held => RunHold::of(held).map(Self::Held),
        }
    }
}

/// A change of a run's status that makes no sense, which [`RunExecutionState::after`] refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a run that is {from:?} can't change on {event:?}")]
pub struct RunStatusRefused {
    pub from: RunExecutionState,
    pub event: RunStatusEvent,
}

impl RunExecutionState {
    /// The state a run in this state goes to when `event` happens, or why it can't: the one
    /// function that changes a run's status.
    ///
    /// - A run that succeeded or failed is over: nothing changes it, except Retry Step running
    ///   again the step a run failed at, when that step can run again (BRUK-250).
    /// - During a pause or resume, step events can update the individual
    ///   rows but only the runner can acknowledge a new run state.
    /// - A stopped run takes only the end its runner reports, as the run view stops a run at once
    ///   and its runner may have ended otherwise before it saw the stop. It takes its runner
    ///   starting it too, as a view with no run yet shows stopped.
    /// - A held run goes on (Resume, Retry Step), starts from its first step when it was held
    ///   before it started, is stopped, or is held another way when what holds it changes.
    pub fn after(self, event: RunStatusEvent) -> Result<Self, RunStatusRefused> {
        use RunExecutionState as State;
        use RunStatusEvent as Event;
        let live = matches!(
            self,
            State::Running | State::WaitingForSetup | State::NeedsApproval
        );
        let going = matches!(self, State::Running | State::WaitingForSetup);
        let active = live || matches!(self, State::Pausing | State::Resuming);
        let next = match event {
            Event::PauseRequested if live || self == State::Resuming => Some(State::Pausing),
            Event::ResumeRequested if self == State::Paused => Some(State::Resuming),
            Event::Interrupted if active || self == State::Interrupted => Some(State::Interrupted),
            Event::Recovered if self == State::Interrupted => Some(State::Running),
            Event::Started
                if going || matches!(self, State::Stopped | State::Resuming) || self.is_held() =>
            {
                Some(State::Running)
            }
            Event::Resumed if going || self == State::Resuming || self.is_held() => {
                Some(State::Running)
            }
            Event::Retried if going || self == State::Failed => Some(State::Running),
            Event::StepStarted if live => Some(State::Running),
            Event::SetupRequested if going => Some(State::WaitingForSetup),
            Event::Unpaused if going => Some(State::Running),
            Event::ApprovalRequested if live => Some(State::NeedsApproval),
            Event::Approved if live => Some(State::Succeeded),
            Event::Held(hold) if active || self == State::Stopped || self.is_held() => {
                Some(hold.state())
            }
            Event::Succeeded if active || self == State::Stopped => Some(State::Succeeded),
            Event::Failed if active || self == State::Stopped => Some(State::Failed),
            Event::Stopped if !matches!(self, State::Succeeded | State::Failed) => {
                Some(State::Stopped)
            }
            _ => None,
        };
        next.ok_or(RunStatusRefused { from: self, event })
    }

    /// Moves this state on as `event` says ([`Self::after`]), and logs the change, naming the
    /// run as `run` does (`run_id=…`). A change `after` refuses leaves it as it is, and is
    /// logged as a warning. `Ok(false)` when the event leaves it as it was.
    pub fn change(
        &mut self,
        event: RunStatusEvent,
        run: impl fmt::Display,
    ) -> Result<bool, RunStatusRefused> {
        match self.after(event) {
            Ok(next) if next == *self => Ok(false),
            Ok(next) => {
                log::debug!(
                    target: "bruk::workflow",
                    "workflow.run.status {run} from={:?} to={next:?} on={event:?}",
                    *self
                );
                *self = next;
                Ok(true)
            }
            Err(refused) => {
                log::warn!(
                    target: "bruk::workflow",
                    "workflow.run.status_refused {run} state={:?} on={event:?}",
                    *self
                );
                Err(refused)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RunExecutionState as S;
    use RunStatusEvent as E;

    /// Every state, in the order of the columns of [`expected`].
    const STATES: [S; 15] = [
        S::Running,
        S::WaitingForSetup,
        S::NeedsApproval,
        S::Succeeded,
        S::Failed,
        S::Stopped,
        S::Frozen,
        S::NeedsSignIn,
        S::TimedOut,
        S::SettingsChanged,
        S::MergeConflict,
        S::Interrupted,
        S::Paused,
        S::Pausing,
        S::Resuming,
    ];

    /// Where `state` is in [`STATES`]. A state added to [`RunExecutionState`] doesn't build until
    /// it has a column.
    fn column(state: S) -> usize {
        match state {
            S::Running => 0,
            S::WaitingForSetup => 1,
            S::NeedsApproval => 2,
            S::Succeeded => 3,
            S::Failed => 4,
            S::Stopped => 5,
            S::Frozen => 6,
            S::NeedsSignIn => 7,
            S::TimedOut => 8,
            S::SettingsChanged => 9,
            S::MergeConflict => 10,
            S::Interrupted => 11,
            S::Paused => 12,
            S::Pausing => 13,
            S::Resuming => 14,
        }
    }

    const PA: Option<S> = Some(S::Paused);
    const PG: Option<S> = Some(S::Pausing);
    const RE: Option<S> = Some(S::Resuming);
    const I: Option<S> = Some(S::Interrupted);
    const R: Option<S> = Some(S::Running);
    const P: Option<S> = Some(S::WaitingForSetup);
    const A: Option<S> = Some(S::NeedsApproval);
    const OK: Option<S> = Some(S::Succeeded);
    const F: Option<S> = Some(S::Failed);
    const X: Option<S> = Some(S::Stopped);
    const FZ: Option<S> = Some(S::Frozen);
    const SI: Option<S> = Some(S::NeedsSignIn);
    const TO: Option<S> = Some(S::TimedOut);
    const SC: Option<S> = Some(S::SettingsChanged);
    const MC: Option<S> = Some(S::MergeConflict);
    /// Refused.
    const NO: Option<S> = None;

    /// What each event does to a run in each state, in the order of [`STATES`]: the state it goes
    /// to, or [`NO`] when it's refused. An event added to [`RunStatusEvent`] doesn't build until
    /// it has a row.
    fn expected(event: E) -> [Option<S>; 15] {
        match event {
            // Running, setup, approval, terminal, holds, interrupted, paused, pausing, resuming.
            E::PauseRequested => [PG, PG, PG, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, PG],
            E::ResumeRequested => [NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, RE, NO, NO],
            E::Held(RunHold::Operator) => {
                [PA, PA, PA, NO, NO, PA, PA, PA, PA, PA, PA, NO, PA, PA, PA]
            }
            E::Interrupted => [I, I, I, NO, NO, NO, NO, NO, NO, NO, NO, I, NO, I, I],
            E::Recovered => [NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, R, NO, NO, NO],
            E::Started => [R, R, NO, NO, NO, R, R, R, R, R, R, NO, R, NO, R],
            E::Resumed => [R, R, NO, NO, NO, NO, R, R, R, R, R, NO, R, NO, R],
            E::Retried => [R, R, NO, NO, R, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::StepStarted => [R, R, R, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::SetupRequested => [P, P, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::Unpaused => [R, R, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::ApprovalRequested => [A, A, A, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::Approved => [OK, OK, OK, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO, NO],
            E::Held(RunHold::Frozen) => {
                [FZ, FZ, FZ, NO, NO, FZ, FZ, FZ, FZ, FZ, FZ, NO, FZ, FZ, FZ]
            }
            E::Held(RunHold::NeedsSignIn) => {
                [SI, SI, SI, NO, NO, SI, SI, SI, SI, SI, SI, NO, SI, SI, SI]
            }
            E::Held(RunHold::TimedOut) => {
                [TO, TO, TO, NO, NO, TO, TO, TO, TO, TO, TO, NO, TO, TO, TO]
            }
            E::Held(RunHold::SettingsChanged) => {
                [SC, SC, SC, NO, NO, SC, SC, SC, SC, SC, SC, NO, SC, SC, SC]
            }
            E::Held(RunHold::MergeConflict) => {
                [MC, MC, MC, NO, NO, MC, MC, MC, MC, MC, MC, NO, MC, MC, MC]
            }
            E::Succeeded => [OK, OK, OK, NO, NO, OK, NO, NO, NO, NO, NO, NO, NO, OK, OK],
            E::Failed => [F, F, F, NO, NO, F, NO, NO, NO, NO, NO, NO, NO, F, F],
            E::Stopped => [X, X, X, NO, NO, X, X, X, X, X, X, X, X, X, X],
        }
    }

    /// Every event, each hold included.
    const EVENTS: [E; 21] = [
        E::PauseRequested,
        E::ResumeRequested,
        E::Held(RunHold::Operator),
        E::Interrupted,
        E::Recovered,
        E::Started,
        E::Resumed,
        E::Retried,
        E::StepStarted,
        E::SetupRequested,
        E::Unpaused,
        E::ApprovalRequested,
        E::Approved,
        E::Held(RunHold::Frozen),
        E::Held(RunHold::NeedsSignIn),
        E::Held(RunHold::TimedOut),
        E::Held(RunHold::SettingsChanged),
        E::Held(RunHold::MergeConflict),
        E::Succeeded,
        E::Failed,
        E::Stopped,
    ];

    /// Every state takes every event as the table says: the state it goes to, or a refusal that
    /// names both.
    #[test]
    fn every_state_takes_every_event_as_the_table_says() {
        for state in STATES {
            for event in EVENTS {
                let want = expected(event)[column(state)];
                let got = state.after(event);
                match want {
                    Some(next) => assert_eq!(got, Ok(next), "{state:?} on {event:?}"),
                    None => assert_eq!(
                        got,
                        Err(RunStatusRefused { from: state, event }),
                        "{state:?} on {event:?}"
                    ),
                }
            }
        }
    }

    /// A run that succeeded or failed is over, and nothing changes it: it doesn't run again. Only
    /// Retry Step runs a failed run's step again (BRUK-250).
    #[test]
    fn a_run_that_is_over_takes_nothing() {
        for state in [S::Succeeded, S::Failed] {
            assert!(state.is_terminal());
            for event in EVENTS {
                if state == S::Failed && event == E::Retried {
                    assert_eq!(state.after(event), Ok(S::Running));
                    continue;
                }
                assert!(state.after(event).is_err(), "{state:?} on {event:?}");
            }
        }
        let refused = S::Succeeded.after(E::StepStarted).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "a run that is Succeeded can't change on StepStarted"
        );
    }

    /// A change moves the state on and says it did; an event that leaves it as it was says so;
    /// and a refused one leaves it as it was.
    #[test]
    fn a_change_moves_the_state_on_and_a_refused_one_leaves_it() {
        let mut state = S::Running;
        assert_eq!(state.change(E::ApprovalRequested, "run_id=run-1"), Ok(true));
        assert_eq!(state, S::NeedsApproval);
        assert_eq!(
            state.change(E::ApprovalRequested, "run_id=run-1"),
            Ok(false)
        );
        assert_eq!(state, S::NeedsApproval);
        assert_eq!(
            state.change(E::SetupRequested, "run_id=run-1"),
            Err(RunStatusRefused {
                from: S::NeedsApproval,
                event: E::SetupRequested,
            })
        );
        assert_eq!(state, S::NeedsApproval);
        assert_eq!(state.change(E::StepStarted, "run_id=run-1"), Ok(true));
        assert_eq!(state.change(E::Succeeded, "run_id=run-1"), Ok(true));
        assert_eq!(state, S::Succeeded);
        assert!(state.change(E::Started, "run_id=run-1").is_err());
        assert_eq!(state, S::Succeeded);
    }

    /// Each held state is one hold, and back; the others are none. A runner's end names the event
    /// it is, and a state no run ends in names none.
    #[test]
    fn holds_and_ends_name_their_states() {
        for state in STATES {
            match RunHold::of(state) {
                Some(hold) => {
                    assert!(state.is_held(), "{state:?}");
                    assert_eq!(hold.state(), state);
                    assert_eq!(RunStatusEvent::ended_as(state), Some(E::Held(hold)));
                }
                None => assert!(!state.is_held(), "{state:?}"),
            }
        }
        assert_eq!(RunStatusEvent::ended_as(S::Succeeded), Some(E::Succeeded));
        assert_eq!(RunStatusEvent::ended_as(S::Failed), Some(E::Failed));
        assert_eq!(RunStatusEvent::ended_as(S::Stopped), Some(E::Stopped));
        assert_eq!(
            RunStatusEvent::ended_as(S::Interrupted),
            Some(E::Interrupted)
        );
        for state in [S::Running, S::WaitingForSetup, S::NeedsApproval] {
            assert_eq!(RunStatusEvent::ended_as(state), None, "{state:?}");
        }
        // What a run's end leaves it as is what it ended as, from any state still going.
        for state in [S::Running, S::WaitingForSetup, S::NeedsApproval] {
            for end in [
                S::Succeeded,
                S::Failed,
                S::Stopped,
                S::Frozen,
                S::NeedsSignIn,
                S::TimedOut,
                S::SettingsChanged,
                S::MergeConflict,
            ] {
                let event = RunStatusEvent::ended_as(end).unwrap();
                assert_eq!(state.after(event), Ok(end), "{state:?} ended as {end:?}");
            }
        }
    }
}
