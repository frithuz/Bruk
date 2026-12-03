//! How many subagents an agent step or a chat turn runs at once (BRUK-111, BRUK-112): a setting at
//! three levels, where the most specific one that is set wins. A workflow's own
//! (`max_concurrent_subagents` in its file), then its project's (Project Settings), then the
//! app-wide default (Preferences › General). A chat has no workflow, so it uses its project's
//! setting, or the app's. Starts beyond it wait their turn.

/// The app-wide default until Preferences says otherwise.
pub const DEFAULT_SUBAGENTS_AT_ONCE: u32 = 4;

/// The most subagents a step or a chat turn can run at once, whatever a setting says.
pub const MAX_SUBAGENTS_AT_ONCE: u32 = 16;

/// How many subagents run at once: the workflow's setting, else the project's, else the app's,
/// kept within `1..=MAX_SUBAGENTS_AT_ONCE`.
pub fn subagents_at_once(workflow: Option<u32>, project: Option<u32>, app: u32) -> u32 {
    workflow
        .or(project)
        .unwrap_or(app)
        .clamp(1, MAX_SUBAGENTS_AT_ONCE)
}

/// A project's setting moved by `delta` (a stepper's press). An unset one starts from `app`, the
/// value it follows; going below 1 unsets it again, so it follows Preferences.
pub fn step_project_subagents_at_once(current: Option<u32>, delta: i32, app: u32) -> Option<u32> {
    let from = i64::from(current.unwrap_or(app));
    let next = from + i64::from(delta);
    if next < 1 {
        return None;
    }
    Some(next.min(i64::from(MAX_SUBAGENTS_AT_ONCE)) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_specific_setting_that_is_set_wins() {
        assert_eq!(subagents_at_once(Some(1), Some(2), 3), 1);
        assert_eq!(subagents_at_once(None, Some(2), 3), 2);
        assert_eq!(subagents_at_once(None, None, 3), 3);
        // Kept within range.
        assert_eq!(subagents_at_once(Some(0), Some(2), 3), 1);
        assert_eq!(subagents_at_once(None, Some(99), 3), MAX_SUBAGENTS_AT_ONCE);
        assert_eq!(subagents_at_once(None, None, 0), 1);
    }

    #[test]
    fn a_projects_setting_steps_from_the_app_default_and_back_to_it() {
        assert_eq!(step_project_subagents_at_once(None, 1, 4), Some(5));
        assert_eq!(step_project_subagents_at_once(None, -1, 4), Some(3));
        assert_eq!(step_project_subagents_at_once(Some(2), -1, 4), Some(1));
        assert_eq!(step_project_subagents_at_once(Some(1), -1, 4), None);
        assert_eq!(
            step_project_subagents_at_once(Some(MAX_SUBAGENTS_AT_ONCE), 1, 4),
            Some(MAX_SUBAGENTS_AT_ONCE)
        );
    }
}
