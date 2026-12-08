//! How many steps of a workflow run run at once in its parallel blocks' lanes (BRUK-175): a
//! setting at three levels, where the most specific one that is set wins. A workflow's own
//! (`max_parallel_steps` in its file), then its project's (Project Settings), then the app-wide
//! default (Settings › General). Steps beyond it wait for a slot, and start in the order the
//! workflow lists them. An approval gate waiting for a person takes no slot.

/// The app-wide default until Preferences says otherwise.
pub const DEFAULT_PARALLEL_STEPS: u32 = 4;

/// The most steps a run runs at once, whatever a setting says.
pub const MAX_PARALLEL_STEPS: u32 = 16;

/// How many steps run at once: the workflow's setting, else the project's, else the app's, kept
/// within `1..=MAX_PARALLEL_STEPS`.
pub fn parallel_steps_at_once(workflow: Option<u32>, project: Option<u32>, app: u32) -> u32 {
    workflow
        .or(project)
        .unwrap_or(app)
        .clamp(1, MAX_PARALLEL_STEPS)
}

/// A project's setting moved by `delta` (a stepper's press). An unset one starts from `app`, the
/// value it follows; going below 1 unsets it again, so it follows Preferences.
pub fn step_project_parallel_steps(current: Option<u32>, delta: i32, app: u32) -> Option<u32> {
    let from = i64::from(current.unwrap_or(app));
    let next = from + i64::from(delta);
    if next < 1 {
        return None;
    }
    Some(next.min(i64::from(MAX_PARALLEL_STEPS)) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_specific_setting_that_is_set_wins() {
        assert_eq!(parallel_steps_at_once(Some(1), Some(2), 3), 1);
        assert_eq!(parallel_steps_at_once(None, Some(2), 3), 2);
        assert_eq!(parallel_steps_at_once(None, None, 3), 3);
        assert_eq!(parallel_steps_at_once(Some(0), Some(2), 3), 1);
        assert_eq!(
            parallel_steps_at_once(None, Some(99), 3),
            MAX_PARALLEL_STEPS
        );
    }

    #[test]
    fn a_projects_setting_steps_from_the_app_default_and_back_to_it() {
        assert_eq!(step_project_parallel_steps(None, 1, 4), Some(5));
        assert_eq!(step_project_parallel_steps(Some(1), -1, 4), None);
        assert_eq!(
            step_project_parallel_steps(Some(MAX_PARALLEL_STEPS), 1, 4),
            Some(MAX_PARALLEL_STEPS)
        );
    }
}
