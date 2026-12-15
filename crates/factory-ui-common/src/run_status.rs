use factory_ui_kit::palette;
use factory_workflows::RunExecutionState;
use nsh_core::prelude::AdaptiveColor;

/// The color a run's status says itself in, wherever runs are listed.
pub fn run_status_color(state: RunExecutionState) -> AdaptiveColor {
    match state {
        RunExecutionState::Running
        | RunExecutionState::Paused
        | RunExecutionState::Pausing
        | RunExecutionState::Resuming
        | RunExecutionState::WaitingForSetup => palette::link_blue(),
        RunExecutionState::NeedsApproval => palette::workflow_now_amber(),
        RunExecutionState::Succeeded => palette::success_text(),
        RunExecutionState::Failed | RunExecutionState::Stopped => palette::destructive_text(),
        RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::Interrupted
        | RunExecutionState::MergeConflict => palette::pill_warning_text(),
    }
}
