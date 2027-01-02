//! Demo Mode: switching between the sample projects and the real ones, once nothing of this Bruk is
//! still running.

pub(crate) mod runs;

use std::sync::Arc;

use factory_config::AppPreferences;

use crate::chats::{Chats, chat_registry};
use crate::host::check_agents_async;
use crate::preferences::appearance::apply_appearance_settings;
use crate::runs::registry::runner_registry;
use crate::secrets::keychain::sweep_secret_tombstones_async;
use crate::shell::{ActiveView, Shell};
use crate::state::{AppState, Core, core, update_app_state};

pub fn demo_mode() -> bool {
    core().with(|s| s.demo_mode)
}

impl Chats {
    /// How many of this Bruk's runs are still going, and how many of its chats are replying.
    pub(crate) fn live_runs_and_chat_turns(&self, core: &Core) -> (usize, usize) {
        let runs = runner_registry().lock().map_or(0, |reg| {
            reg.active_runs
                .values()
                .filter(|run| run.record.started_in(core.db.as_ref()))
                .count()
        });
        let turns = chat_registry().lock().map_or(0, |reg| {
            reg.active
                .keys()
                .filter(|id| self.is_this_bruks_turn(id))
                .count()
        });
        (runs, turns)
    }

    /// Whether the turn going on in chat `id` is this Bruk's. Chat ids are unique across the
    /// Bruks in a process, so its turns are those of its chats, including one deleted while it
    /// replies.
    pub(crate) fn is_this_bruks_turn(&self, id: &str) -> bool {
        self.chat_sessions.contains_key(id) || self.deleted_chat_turns.contains_key(id)
    }
}

impl Shell {
    /// Whether switching Demo Mode to `enabled` has to wait, saying so when it does. Switching
    /// rebuilds the whole state, so what a run still going or a chat still replying reports
    /// would land in the other mode's state, against its projects and its database.
    pub(crate) fn refuse_demo_mode_switch(
        &mut self,
        core: &Core,
        chats: &Chats,
        enabled: bool,
    ) -> bool {
        let (runs, turns) = chats.live_runs_and_chat_turns(core);
        if runs == 0 && turns == 0 {
            return false;
        }
        log::info!(
            target: "bruk::app",
            "demo_mode.change_refused enabled={enabled} runs={runs} chat_turns={turns}"
        );
        self.status_message = Some(demo_mode_switch_waits(enabled, runs, turns));
        true
    }
}

/// Why Demo Mode can't be turned on (`enabled`) or off while `runs` runs are still going and
/// `turns` chats are replying.
pub(crate) fn demo_mode_switch_waits(enabled: bool, runs: usize, turns: usize) -> String {
    let count = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("a {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let busy = match (runs, turns) {
        (runs, 0) => count(runs, "workflow run", "workflow runs"),
        (0, turns) => count(turns, "chat reply", "chat replies"),
        (runs, turns) => format!(
            "{} and {}",
            count(runs, "workflow run", "workflow runs"),
            count(turns, "chat reply", "chat replies")
        ),
    };
    let (are, them) = if runs + turns == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    format!(
        "Demo Mode can't be turned {} while {busy} {are} still going. Stop {them} or let {them} finish, then try again.",
        if enabled { "on" } else { "off" }
    )
}

/// Turns Demo Mode on or off, rebuilding the state for the mode. Refused while any of this
/// Bruk's runs is still going or any of its chats is replying
/// ([`Shell::refuse_demo_mode_switch`](crate::shell::Shell::refuse_demo_mode_switch)).
pub fn set_demo_mode(enabled: bool) {
    // While Bruk is being reset, there's no real state to go back to from the sample one.
    if crate::reset::resetting_now() {
        return;
    }
    let mut appearance_to_apply = None;
    update_app_state(|s| {
        if s.core.demo_mode == enabled || s.shell.refuse_demo_mode_switch(s.core, s.chats, enabled)
        {
            return;
        }
        let db = s.core.db.clone();
        let db_path_display = s.core.db_path_display.clone();
        let home = s.core.home.clone();
        let prev_active_view = s.shell.active_view;
        let prev_sidebar_visible = s.shell.sidebar_visible;
        let prev_prefs_open = s.prefs_window.preferences_open;
        let prev_prefs_tab = s.prefs_window.preferences_tab;
        let path_lookup = s.core.path_lookup.clone();
        let secret_store = Arc::clone(&s.secrets.secret_store);

        let persisted_projects = db
            .as_ref()
            .and_then(|arc| arc.lock().ok())
            .and_then(|guard| guard.list_projects().ok())
            .unwrap_or_default();

        let base_prefs = if enabled {
            let mut real = s.core.preferences.clone();
            real.demo_mode = false;
            real
        } else {
            let mut real = s
                .core
                .saved_real_preferences
                .clone()
                .unwrap_or_else(AppPreferences::empty);
            real.general = s.core.preferences.general.clone();
            real.appearance = s.core.preferences.appearance.clone();
            real.demo_mode = false;
            real
        };

        let status = if enabled {
            Some("Demo Mode enabled — showing sample data".to_owned())
        } else {
            Some("Demo Mode disabled".to_owned())
        };
        log::info!(target: "bruk::app", "demo_mode.changed enabled={enabled}");

        let mut next = AppState::build_for_mode(
            db.clone(),
            db_path_display,
            persisted_projects,
            base_prefs.clone(),
            enabled,
            status,
            None,
            path_lookup,
            home,
            secret_store,
        );
        next.shell.sidebar_visible = prev_sidebar_visible;
        next.prefs_window.preferences_open = prev_prefs_open;
        next.prefs_window.preferences_tab = prev_prefs_tab;

        let has_projects = !next.core.factory.projects().is_empty();
        next.shell.active_view = match prev_active_view {
            ActiveView::Dashboard
            | ActiveView::Inbox
            | ActiveView::Machines
            | ActiveView::RegisterProject => prev_active_view,
            ActiveView::WorkQueue
            | ActiveView::Workflows
            | ActiveView::Agents
            | ActiveView::ProjectSettings
            | ActiveView::Workspace
            | ActiveView::RunHistory
                if has_projects =>
            {
                prev_active_view
            }
            _ => ActiveView::Dashboard,
        };

        if let Some(db_arc) = db.as_ref()
            && let Ok(guard) = db_arc.lock()
        {
            let mut to_save = base_prefs;
            to_save.demo_mode = enabled;
            if let Err(err) = guard.save_preferences(&to_save) {
                log::error!(target: "bruk::storage", "db.save_preferences_failed err={err}");
                next.prefs_window.preferences_error =
                    Some(format!("Could not save preferences: {err}"));
            }
        }

        appearance_to_apply = Some(next.core.preferences.appearance.clone());
        let main = crate::run_page::main_view();
        crate::run_page::reset();
        crate::run_page::switch(main);
        crate::tool_output::refresh();
        s.set(next);
    });
    if let Some(appearance) = appearance_to_apply {
        apply_appearance_settings(&appearance);
    }
    if !enabled {
        sweep_secret_tombstones_async();
        check_agents_async();
    }
}

pub fn toggle_demo_mode() {
    let current = core().with_untracked(|s| s.demo_mode);
    set_demo_mode(!current);
}
