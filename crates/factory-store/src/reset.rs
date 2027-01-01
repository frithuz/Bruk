//! Resetting Bruk (Settings › Advanced, BRUK-267): deletes everything Bruk alone controls, so the
//! next thing people see is first-launch setup.
//!
//! The order matters more than anything else here. What could stop it is asked first, before
//! anything stops or goes. Runs, chats and agents end next, and the window shows no Bruk folder, so
//! nothing starts again or writes meanwhile. Then the agents whose logins only Bruk has are signed
//! out, the Keychain items go, then the files, and the database last of all: it alone knows which
//! Keychain items are this Bruk's, and while it's there Bruk opens the folder again, says what is
//! left, and a reset can finish the job.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use factory_config::{AppPreferences, BrukHome, LeftBehind, PreferencesTab, display_with_tilde};
use factory_module_api::agent::{
    AccountRef, AgentDescriptor, AuthStatus, InstallStatus, LoginOwnership,
};
use factory_modules::{AgentInfo, HostState, ModuleHost, ModuleHostSlot};
use factory_secrets::{SecretError, SecretStore, StoreStatus, keychain_account_key};
use factory_storage::{ProjectDatabase, StorageError, TwoStoreSecrets};
use nsh_core::prelude::*;

use crate::host::module_host_slot;
use crate::in_flight::{StillBusy, work_in_flight};
use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::jobs::{flatten_worker_result, run_as, run_in_background};
use crate::preferences::open_preferences_tab;
use crate::runs::registry::Interruption;
use crate::secrets::secrets;
use crate::state::{
    AppState, OpenedFrom, PathLookup, core, install_state, opened_from, set_app_state,
};

/// How long a reset waits for what Bruk was doing to end once it's told to stop, before it gives
/// up with nothing deleted. What's still going then could write to what the reset deletes.
const REST_LIMIT: Duration = Duration::from_secs(30);

/// Where the reset is, and why the last one stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Reset {
    stage: Stage,
    failure: Option<ResetFailure>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Idle,
    /// Settings asks whether to reset.
    Confirming,
    /// Confirmed, and asking whether the Keychain can be reached. Nothing has stopped yet.
    Checking,
    /// Stopping and deleting. No Bruk folder is open.
    Resetting,
}

/// Why a reset stopped before it was done, for Settings › Advanced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetFailure {
    /// What happened and what to do, in sentences.
    pub message: String,
    /// What is left that it couldn't delete, or the agents it couldn't sign out, each with why.
    pub left: Vec<String>,
    /// Only signing agents out failed, so the reset can go on without it
    /// ([`reset_bruk_without_signing_out`]).
    pub can_skip_sign_out: bool,
}

impl ResetFailure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }
}

/// Where what a reset deletes and keeps is, for its confirmation, as people read paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetPlaces {
    pub root: String,
    pub database: String,
    pub modules: String,
    pub projects: String,
    pub runs: String,
    pub chats: String,
    /// Bruk opens the same folder again, rather than first-launch setup: `BRUK_HOME` names it.
    pub reopens: bool,
}

fn reset() -> Signal<Reset> {
    global::<Reset>()
}

/// Why this Bruk can't be reset now, shown beside the button that is turned off for it.
pub fn reset_unavailable() -> Option<String> {
    core().with(|core| {
        if core.demo_mode {
            Some("Turn off Demo Mode in the Bruk menu to reset Bruk.".to_owned())
        } else if core.home.is_none() || core.db.is_none() {
            Some(
                "Bruk couldn't open its database, so it can't tell which Keychain items are its own."
                    .to_owned(),
            )
        } else {
            None
        }
    })
}

/// Whether Settings › Advanced asks to confirm the reset: from when it's asked for until it's
/// called off or done.
pub fn reset_confirming() -> bool {
    reset().with(|reset| matches!(reset.stage, Stage::Confirming | Stage::Checking))
}

/// Whether the reset was confirmed, and the Keychain is being asked for before anything stops.
pub fn reset_checking() -> bool {
    reset().with(|reset| reset.stage == Stage::Checking)
}

/// Whether Bruk is being reset, with no Bruk folder open: the window shows that and nothing else.
pub fn resetting() -> bool {
    reset().with(|reset| reset.stage == Stage::Resetting)
}

/// [`resetting`], for what only acts on it.
pub(crate) fn resetting_now() -> bool {
    reset().with_untracked(|reset| reset.stage == Stage::Resetting)
}

/// Why the last reset stopped before it was done, until another starts or it's called off.
pub fn reset_failure() -> Option<ResetFailure> {
    reset().with(|reset| reset.failure.clone())
}

pub fn reset_places() -> Option<ResetPlaces> {
    core().with(|core| {
        core.home.as_ref().map(|home| ResetPlaces {
            root: display_with_tilde(home.root()),
            database: display_with_tilde(home.database_path()),
            modules: display_with_tilde(&home.modules_dir()),
            projects: display_with_tilde(&home.projects_dir()),
            runs: display_with_tilde(&home.runs_dir()),
            chats: display_with_tilde(&home.chats_dir()),
            reopens: opened_from().is_some_and(|from| from.reopens_after_reset()),
        })
    })
}

/// Asks to confirm the reset, in Settings › Advanced.
pub fn ask_to_reset() {
    if reset().with_untracked(|reset| reset.stage != Stage::Idle) || unavailable_now().is_some() {
        return;
    }
    reset().set(Reset {
        stage: Stage::Confirming,
        failure: None,
    });
}

/// Calls off a reset that hasn't started.
pub fn cancel_reset() {
    if reset().with_untracked(|reset| reset.stage == Stage::Confirming) {
        reset().set(Reset::default());
    }
}

/// Resets Bruk, once confirmed.
pub fn reset_bruk() {
    start(true);
}

/// [`reset_bruk`], leaving agents signed in, after signing one out failed: its login stays where
/// the agent keeps it, and works again if the same Bruk folder is set up again.
pub fn reset_bruk_without_signing_out() {
    start(false);
}

fn unavailable_now() -> Option<String> {
    untracked(reset_unavailable)
}

/// What a reset has to wait for before it starts, if anything.
fn not_yet() -> Option<String> {
    if let Some(reason) = unavailable_now() {
        return Some(reason);
    }
    let (moved, saving) = secrets().with_untracked(|secrets| {
        (
            secrets.db_path_change_pending.is_some(),
            !secrets.secret_saves.is_empty(),
        )
    });
    if moved {
        // A copied database's Keychain items are those of the one it was copied from.
        return Some(
            "Say on Settings › Secrets whether this Bruk folder was moved or copied, then reset Bruk."
                .to_owned(),
        );
    }
    if saving {
        return Some("Bruk is still saving a secret. Reset Bruk once it has.".to_owned());
    }
    crate::updater::update_under_way().then(|| {
        "Bruk is still downloading or installing an update. Reset Bruk once it has.".to_owned()
    })
}

/// Goes back to asking, saying why the reset stopped.
fn stopped(failure: ResetFailure) {
    log::warn!(
        target: "bruk::app",
        "reset.stopped left={} reason={}",
        failure.left.len(),
        failure.message
    );
    reset().set(Reset {
        stage: Stage::Confirming,
        failure: Some(failure),
    });
}

/// Asks whether the Keychain can be reached, then resets. Until it can, nothing stops and nothing
/// is deleted: once the database is gone, nothing knows which Keychain items were Bruk's.
fn start(sign_out: bool) {
    if reset().with_untracked(|reset| matches!(reset.stage, Stage::Checking | Stage::Resetting)) {
        return;
    }
    if let Some(reason) = not_yet() {
        return stopped(ResetFailure::new(reason));
    }
    let Some((db, store)) = core().with_untracked(|core| {
        let store = secrets().with_untracked(|secrets| Arc::clone(&secrets.secret_store));
        core.db.clone().map(|db| (db, store))
    }) else {
        return;
    };
    reset().set(Reset {
        stage: Stage::Checking,
        failure: None,
    });
    run_in_background(
        "asking for the Keychain before a reset",
        move || check_keychain(&db, store.as_ref()),
        move |reached| match flatten_worker_result(reached) {
            Ok(()) => stop_and_delete(sign_out),
            Err(reason) => stopped(ResetFailure::new(format!(
                "Nothing was deleted: {reason}, so Bruk couldn't delete its secrets there. Unlock the Keychain, then reset Bruk again."
            ))),
        },
    );
}

/// Whether the Keychain answers, and can list this database's items.
fn check_keychain(db: &Mutex<ProjectDatabase>, store: &dyn SecretStore) -> Result<(), String> {
    match store.status() {
        StoreStatus::Available => {}
        StoreStatus::Locked => return Err(keychain_problem(&SecretError::Locked.into())),
        StoreStatus::Unavailable(reason) => {
            return Err(keychain_problem(&SecretError::Unavailable(reason).into()));
        }
    }
    db.sqlite_step(ProjectDatabase::ensure_db_instance_id)
        .and_then(|id| Ok(store.account_keys(&keychain_account_key(&id, ""))?))
        .map(drop)
        .map_err(|err| keychain_problem(&err))
}

/// Why the Keychain couldn't be used, to go on a sentence.
fn keychain_problem(err: &StorageError) -> String {
    match err {
        StorageError::SecretStore(SecretError::Locked) => {
            "the Keychain is locked, or Bruk was refused access to it".to_owned()
        }
        StorageError::SecretStore(SecretError::Unavailable(reason)) => {
            format!("the Keychain can't be reached ({reason})")
        }
        err => format!("the Keychain gave an error ({err})"),
    }
}

/// Stops what's going and closes the Bruk folder in the window, then deletes on a worker thread.
fn stop_and_delete(sign_out: bool) {
    // Things can have changed while the Keychain was asked.
    if let Some(reason) = not_yet() {
        return stopped(ResetFailure::new(reason));
    }
    let Some((home, db, path_lookup)) = core().with_untracked(|core| {
        Some((
            core.home.clone()?,
            core.db.clone()?,
            core.path_lookup.clone(),
        ))
    }) else {
        return reset().set(Reset::default());
    };
    let store = secrets().with_untracked(|secrets| Arc::clone(&secrets.secret_store));
    let opened = opened_from();
    let slot = module_host_slot();
    slot.stop_artifact_delivery();
    if let Some(current) = slot.current() {
        current.cancel_native_restarts();
    }
    let runs = crate::quit::stop_runs(Interruption::Reset);
    let turns = crate::chats::turns::stop_chat_turns();
    crate::agent_pages::cancel_installs_and_sign_ins();
    crate::module_pages::cancel_module_install();
    let sessions = slot.cancel_all_sessions();
    log::info!(
        target: "bruk::app",
        "reset.started runs_stopped={runs} chat_turns_stopped={turns} sessions_cancelled={sessions} sign_out={sign_out}"
    );
    close_notifications(inbox().with_untracked(|inbox| {
        inbox
            .inbox
            .pending
            .iter()
            .map(|request| request.id.clone())
            .collect()
    }));
    batch(|| {
        reset().set(Reset {
            stage: Stage::Resetting,
            failure: None,
        });
        set_app_state(AppState::without_home(
            path_lookup.clone(),
            Arc::clone(&store),
        ));
    });

    let job = work_in_flight().start("resetting Bruk");
    let deletion = Deletion {
        home,
        db,
        store: Arc::clone(&store),
        host: slot.clone(),
        opened: opened.clone(),
        sign_out,
    };
    let wait_for_the_rest = job.wait_for_the_rest();
    run_as(
        job,
        move || {
            let deleted = deletion.run(wait_for_the_rest);
            // The database's files can only be opened again, or go, once the host lets go of them.
            slot.shutdown();
            deleted
        },
        move |deleted| {
            let deleted = deleted.unwrap_or_else(|panicked| {
                Err(ResetFailure::new(format!(
                    "The reset stopped: {panicked}. Reset Bruk again to finish."
                )))
            });
            finish(deleted, opened, path_lookup, store);
        },
    );
}

/// Opens what the reset leaves: first-launch setup once all is gone, or the same Bruk folder with
/// why it isn't.
fn finish(
    deleted: Result<(), ResetFailure>,
    opened: Option<OpenedFrom>,
    path_lookup: PathLookup,
    store: Arc<dyn SecretStore>,
) {
    forget_what_outlives_the_folder();
    match deleted {
        Ok(()) => {
            log::info!(target: "bruk::app", "reset.done");
            install_state(match opened {
                Some(opened) => opened.open_after_reset(path_lookup, store),
                None => AppState::without_home(path_lookup, store),
            });
            reset().set(Reset::default());
        }
        Err(failure) => {
            install_state(match opened {
                Some(opened) => opened.open(path_lookup, store),
                None => AppState::without_home(path_lookup, store),
            });
            stopped(failure);
            open_preferences_tab(PreferencesTab::Advanced);
        }
    }
}

/// Clears what Bruk keeps beside the state of the Bruk folder that's open: what modules said and
/// showed, the form to start a run, the update it found.
fn forget_what_outlives_the_folder() {
    batch(|| {
        crate::agent_editor::forget_everything();
        crate::agent_pages::forget_everything();
        crate::folder_icon::forget_everything();
        crate::module_pages::forget_everything();
        crate::issue_sources::forget_everything();
        crate::step_types::forget_everything();
        crate::commands::forget_everything();
        crate::module_views::forget_everything();
        crate::work_queue::checks::forget_everything();
        crate::updater::forget_everything();
        crate::run_form::run_form().set(crate::run_form::RunForm::default());
    });
}

/// What the worker thread deletes, and what it needs to.
struct Deletion {
    home: BrukHome,
    db: Arc<Mutex<ProjectDatabase>>,
    store: Arc<dyn SecretStore>,
    host: ModuleHostSlot,
    opened: Option<OpenedFrom>,
    sign_out: bool,
}

impl Deletion {
    fn run(
        &self,
        wait_for_the_rest: impl FnOnce(Duration) -> Result<(), StillBusy>,
    ) -> Result<(), ResetFailure> {
        let children = crate::quit::terminate_children();
        log::info!(
            target: "bruk::app",
            "reset.children_stopped signalled={:?} still_running={}",
            children.signalled,
            children.still_running.len()
        );
        wait_for_the_rest(REST_LIMIT).map_err(|still| {
            log::warn!(target: "bruk::app", "reset.still_busy {still}");
            ResetFailure {
                left: still.busy,
                ..ResetFailure::new(
                    "Nothing was deleted, because Bruk is still busy. Reset Bruk again in a moment.",
                )
            }
        })?;
        crate::chats::saves::flush();
        crate::runs::history::flush();

        if let Some(OpenedFrom::Desktop(launch)) = &self.opened
            && let Some(profile) = launch.profile()
        {
            profile
                .validate()
                .map_err(|err| ResetFailure::new(err.to_string()))?;
        }
        if self.sign_out {
            self.sign_agents_out()?;
        }
        self.host.shutdown();
        self.db
            .delete_every_keychain_item(self.store.as_ref())
            .map_err(|err| {
                ResetFailure::new(format!(
                    "Bruk kept its database and files, because {}, so some of its secrets are still there. Unlock the Keychain, then reset Bruk again.",
                    keychain_problem(&err)
                ))
            })?;
        self.delete_files()
    }

    /// Signs out the agents whose logins only Bruk has. Agents keep those where Bruk's own
    /// deletion doesn't reach (Claude Code in a Keychain item named after its folder), so the
    /// same folder set up again would find them signed in.
    fn sign_agents_out(&self) -> Result<(), ResetFailure> {
        let left = match self.host.state() {
            HostState::Ready(host) => {
                let prefs = self
                    .db
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .load_preferences()
                    .map_err(|err| {
                        ResetFailure::new(format!(
                            "Bruk couldn't read the accounts to sign out: {err}"
                        ))
                    })?
                    .unwrap_or_default();
                sign_out_of_agents(&host, &self.home, &prefs)
            }
            // Without modules' folders, no agent was ever installed.
            _ if !self.home.modules_dir().exists() => Vec::new(),
            HostState::Failed(reason) => vec![format!("Bruk's modules didn't start: {reason}")],
            HostState::NotRunning | HostState::Starting => {
                vec!["Bruk's modules aren't running".to_owned()]
            }
        };
        if left.is_empty() {
            return Ok(());
        }
        Err(ResetFailure {
            message: "Nothing was deleted, because Bruk couldn't sign every agent out. Try again, or reset without signing out: those logins then stay on this Mac, and come back if you set up the same Bruk folder again.".to_owned(),
            left,
            can_skip_sign_out: true,
        })
    }

    /// Deletes what Bruk keeps in files: the database once nothing else is left.
    fn delete_files(&self) -> Result<(), ResetFailure> {
        let environment = match &self.opened {
            Some(OpenedFrom::Desktop(launch)) => launch.release_environment(),
            // Given a database, Bruk has no remembered folder, and its caches are another's.
            Some(OpenedFrom::Database(_)) | None => None,
        };
        let mut left = self.home.delete_working_files();
        if environment.is_some()
            && let Err(err) = crate::folder_icon::take_off(self.home.root())
        {
            // Not worth stopping for: it holds nothing, and Finder can take it off.
            log::warn!(target: "bruk::app", "reset.folder_icon_left err={err}");
        }
        if let Some(environment) = environment {
            if factory_updater::updates_cache_dir()
                .is_ok_and(|updates| updates.starts_with(&environment.cache_dir))
            {
                factory_updater::clear_staged_update();
            }
            left.extend(environment.delete_caches());
        }
        if !left.is_empty() {
            return Err(files_left(left));
        }
        {
            // Prevent a late capture between the final unlink and closing
            // the profile. Late writers will see the empty database.
            let mut db = self.db.lock().map_err(|_| {
                ResetFailure::new(
                    "Could not open the local file index. Reset Bruk again to finish.",
                )
            })?;
            db.delete_artifacts_for_reset().map_err(|_| ResetFailure::new(
                "Some local workflow files could not be removed. Bruk kept its database. Close any open exports, check storage and reset Bruk again to finish.",
            ))?;
            db.delete_tool_output_for_reset().map_err(|_| ResetFailure::new(
                "Some tool output could not be removed. Bruk kept its database. Check storage and reset Bruk again to finish.",
            ))?;
            db.close_file().map_err(|err| {
                ResetFailure::new(format!(
                    "Bruk couldn't close its database to delete it ({err}). Everything else Bruk made is gone. Reset Bruk again to finish."
                ))
            })?;
        }
        if let Some(environment) = environment {
            environment
                .forget_root()
                .map_err(|left| files_left(vec![left]))?;
        }
        self.home.delete_database().map_err(|left| {
            // The folder still has its database, so Bruk opens it at its next launch too.
            if let Some(environment) = environment
                && environment.env_override.is_none()
                && let Err(err) = environment.remember_root(self.home.root())
            {
                log::warn!(target: "bruk::app", "reset.remember_root_failed err={err}");
            }
            files_left(vec![left])
        })
    }
}

fn files_left(left: Vec<LeftBehind>) -> ResetFailure {
    ResetFailure {
        left: left.iter().map(ToString::to_string).collect(),
        ..ResetFailure::new(
            "Bruk deleted its secrets from the Keychain, but couldn't delete all its files. It kept its database, so you can reset Bruk again to finish.",
        )
    }
}

/// Signs out agents whose login only Bruk has, including those of disabled built-ins.
/// Returns those it couldn't, each with why.
fn sign_out_of_agents(host: &ModuleHost, home: &BrukHome, prefs: &AppPreferences) -> Vec<String> {
    let mut left = Vec::new();
    for module in host.module_infos() {
        let id = module.manifest.id.as_str();
        // Reset can briefly enable a built-in to remove its login. Never start a package
        // for cleanup, even if it ran before and still has files here.
        if !module.enabled && host.is_native(id) {
            continue;
        }
        // A module that never ran has no folder, and its agents no login of Bruk's.
        if !home.modules_dir().join(id).exists() {
            continue;
        }
        // Only a module that's on can sign its agents out.
        if !module.enabled
            && let Err(err) = host.set_module_enabled(id, true)
        {
            log::warn!(target: "bruk::modules", "reset.sign_out_failed module={id} reason=enable_failed");
            left.push(format!("{}: {err}", module.manifest.name));
            continue;
        }
        for agent in host
            .agents()
            .into_iter()
            .filter(|a| a.module_id == module.manifest.id)
        {
            for account in reset_accounts(prefs, &agent.descriptor) {
                if let Err(reason) = sign_out_of(host, &agent, &account) {
                    let name = &agent.descriptor.name;
                    let label = prefs
                        .agent_account(&account)
                        .map(|a| &a.display_name)
                        .filter(|label| label != &name)
                        .map_or_else(|| name.clone(), |label| format!("{name} · {label}"));
                    left.push(format!("{label}: {reason}"));
                }
            }
        }
        if !module.enabled
            && let Err(err) = host.set_module_enabled(id, false)
        {
            log::warn!(target: "bruk::modules", "reset.module_left_on id={id} err={err}");
        }
    }
    left
}

/// The original home may still have a login from before accounts were
/// introduced. Removing a named account or resetting Settings deliberately
/// leaves the provider's own login in its home until a full reset.
fn reset_accounts(
    prefs: &AppPreferences,
    agent: &AgentDescriptor,
) -> std::collections::BTreeSet<String> {
    let mut accounts: std::collections::BTreeSet<_> = prefs
        .agent_accounts()
        .into_iter()
        .filter(|a| a.provider == agent.id)
        .map(|a| a.id.clone())
        .collect();
    if agent.supports_accounts() {
        accounts.extend(
            prefs
                .agent_modules
                .retired_accounts
                .iter()
                .filter(|id| AccountRef::new(&agent.id, id).is_ok())
                .cloned(),
        );
    }
    if agent.supports_accounts() || accounts.is_empty() {
        accounts.insert(agent.id.as_str().to_owned());
    }
    accounts
}

/// Signs `agent` out, unless it has no login or other apps use it too.
fn sign_out_of(host: &ModuleHost, agent: &AgentInfo, id: &str) -> Result<(), String> {
    let capabilities = &agent.descriptor.capabilities;
    if capabilities.machine_wide_login || !capabilities.supports_sign_out {
        return Ok(());
    }
    let failed = |stage: &str, err: factory_modules::HostError| {
        let reason = match &err {
            factory_modules::HostError::Agent(err) => err.kind(),
            factory_modules::HostError::Module(factory_module_api::ModuleError::Agent {
                error,
            }) => error.kind(),
            factory_modules::HostError::ModuleOff { .. } => "module_off",
            factory_modules::HostError::ModuleBusy { .. } => "module_busy",
            factory_modules::HostError::Storage(_) => "storage",
            _ => "host_error",
        };
        log::warn!(target: "bruk::modules", "reset.sign_out_failed agent={id} stage={stage} reason={reason}");
        err.to_string()
    };
    let status = host.status(id).map_err(|err| failed("status", err))?;
    let only_bruks = match (&status.install, &status.auth) {
        // Not there to sign out, or to have signed in.
        (InstallStatus::NotInstalled { .. }, _) => false,
        (_, AuthStatus::SignedIn { .. }) => !matches!(
            agent.descriptor.login_ownership(&status.auth),
            LoginOwnership::Shared | LoginOwnership::Linked
        ),
        (_, AuthStatus::SignedOut { reason: None, .. }) => false,
        // A login that doesn't work, or that it can't tell about, can still be there.
        _ => true,
    };
    if !only_bruks {
        return Ok(());
    }
    host.sign_out(id).map_err(|err| failed("sign_out", err))?;
    log::info!(target: "bruk::modules", "reset.signed_out agent={id}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use factory_config::HomeEnvironment;
    use nsh_core::element::Runtime;
    use tempfile::TempDir;

    use super::*;

    /// What a reset deletes of the platform's cache folder is where updates are downloaded to.
    #[test]
    fn downloaded_updates_are_in_the_cache_folder_a_reset_deletes() {
        if !factory_types::Channel::current().updates_enabled() {
            assert!(factory_updater::updates_cache_dir().is_err());
            return;
        }
        let updates = factory_updater::updates_cache_dir().unwrap();
        let environment = HomeEnvironment::system().unwrap();
        assert!(
            updates.starts_with(&environment.cache_dir) && updates != environment.cache_dir,
            "{} isn't in {}",
            updates.display(),
            environment.cache_dir.display()
        );
    }

    #[test]
    fn reset_visits_active_and_retired_homes_only_for_their_provider() {
        use factory_module_api::{AgentProviderId, agent::AccountMethod};
        let claude = AgentProviderId::from_static("claude");
        let codex = AgentProviderId::from_static("codex");
        let mut prefs = AppPreferences::empty();
        let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
        let personal = prefs.add_named_agent_account(&claude, "Personal").unwrap();
        let other = prefs.add_named_agent_account(&codex, "Work").unwrap();
        prefs.remove_agent_account_by_id(&personal).unwrap();
        prefs.remove_agent_account_by_id(&other).unwrap();
        let descriptor = AgentDescriptor::new(claude, "Claude", "Cl");
        assert_eq!(reset_accounts(&prefs, &descriptor), [work.clone()].into());
        let descriptor = descriptor.with_account_method(AccountMethod::new(
            "key",
            LoginOwnership::Managed,
            true,
        ));
        let homes = ["claude".into(), work, personal].into();
        assert_eq!(reset_accounts(&prefs, &descriptor), homes);
        assert_eq!(
            reset_accounts(&prefs.reset_for_new_accounts(), &descriptor),
            homes
        );
    }

    #[test]
    fn signing_out_never_enables_external_packages_left_on_disk() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        let host = Arc::new(ModuleHost::start(
            factory_modules::ModuleHostConfig::new(home.modules_dir()),
            vec![],
        ));
        let package = host
            .install_package(
                std::path::Path::new("../../protocol/1.0/examples/acme.notes"),
                &factory_module_api::CancelToken::new(),
            )
            .unwrap();
        let id = package.id();
        std::fs::create_dir_all(home.modules_dir().join(id.as_str())).unwrap();
        host.decline_package(&host.review_package(id).unwrap())
            .unwrap();
        host.rescan_native(|| {});
        assert!(host.is_native(id.as_str()));
        assert!(sign_out_of_agents(&host, &home, &AppPreferences::empty()).is_empty());
        assert!(!host.review_package(id).unwrap().state.unwrap().enabled);
        host.shutdown();
    }

    #[test]
    fn reset_deletes_local_packages_and_grants_only_for_the_open_profile() {
        use factory_modules::{ModuleHostConfig, SettingsBackend, SqliteSettings};
        const VERSION: &str = "12345678-1234-1234-1234-123456789abc";
        let root = TempDir::new().unwrap();
        let setup = |name: &str| {
            let home = BrukHome::at(root.path().join(name));
            std::fs::create_dir_all(home.root()).unwrap();
            let db = ProjectDatabase::open(home.database_path()).unwrap();
            db.register_project("example", home.projects_dir(), "main", "")
                .unwrap();
            std::fs::create_dir_all(home.artifacts_dir()).unwrap();
            std::fs::write(home.artifacts_dir().join(VERSION), b"private").unwrap();
            std::fs::write(home.artifacts_dir().join("copy.txt"), b"mine").unwrap();
            rusqlite::Connection::open(home.database_path()).unwrap().execute(
                "INSERT INTO workflow_artifacts
                    (version_id,project_id,run_id,invocation,attempt,name,media_type,byte_count,created_at_ms,sha256,ready)
                 VALUES (?1,1,'r','report','a','report','text/plain',7,0,'digest',1)",
                [VERSION],
            ).unwrap();
            let store = Arc::new(factory_secrets::MemoryStore::new());
            let settings = Arc::new(SqliteSettings::open(home.database_path()).unwrap());
            let host = Arc::new(ModuleHost::start(
                ModuleHostConfig::new(home.modules_dir()).with_settings(settings),
                vec![],
            ));
            let package = host
                .install_package(
                    std::path::Path::new("../../protocol/1.0/examples/acme.notes"),
                    &factory_module_api::CancelToken::new(),
                )
                .unwrap();
            let id = package.id().clone();
            host.approve_package(&host.review_package(&id).unwrap())
                .unwrap();
            (
                Deletion {
                    home,
                    db: Arc::new(Mutex::new(db)),
                    store,
                    host: ModuleHostSlot::running(host.clone()),
                    opened: None,
                    sign_out: true,
                },
                host,
                id,
            )
        };
        let (active, host, id) = setup("active");
        let (other, other_host, _) = setup("other");
        host.set_package_enabled(&id, false).unwrap();
        host.rescan_native(|| {});
        let data = active.home.modules_dir().join(id.as_str()).join("data");
        std::fs::create_dir_all(&data).unwrap();
        // Exercise the profile-specific reset steps without stopping other tests' children.
        active.sign_agents_out().unwrap();
        assert!(!host.review_package(&id).unwrap().state.unwrap().enabled);
        active.host.shutdown();
        active.delete_files().unwrap();
        assert!(!active.home.artifacts_dir().join(VERSION).exists());
        assert!(active.home.artifacts_dir().join("copy.txt").is_file());
        assert!(other.home.artifacts_dir().join(VERSION).is_file());
        assert!(!active.home.modules_dir().exists());
        assert!(!active.home.database_path().exists());
        let reopened = SqliteSettings::open(active.home.database_path()).unwrap();
        assert_eq!(reopened.external_state(&id).unwrap(), None);
        assert!(other.home.database_path().is_file());
        assert!(
            other_host
                .package_for_launch(&id)
                .unwrap()
                .executable
                .is_file()
        );
        other.host.shutdown();
    }

    #[test]
    fn demo_mode_turns_the_reset_off_until_its_turned_off() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        let store = Arc::new(factory_secrets::MemoryStore::new());
        set_app_state(AppState::from_home(home, PathLookup::default(), store));
        assert_eq!(reset_unavailable(), None);

        core().update(|core| core.demo_mode = true);
        assert_eq!(
            reset_unavailable().as_deref(),
            Some("Turn off Demo Mode in the Bruk menu to reset Bruk.")
        );
        ask_to_reset();
        assert!(!reset_confirming());

        core().update(|core| core.demo_mode = false);
        assert_eq!(reset_unavailable(), None);
        ask_to_reset();
        assert!(reset_confirming());
        cancel_reset();
        assert!(!reset_confirming());
    }

    #[test]
    fn a_folder_whose_database_didnt_open_cant_be_reset() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        // Not a database: a folder.
        std::fs::create_dir_all(home.database_path()).unwrap();
        let store = Arc::new(factory_secrets::MemoryStore::new());
        set_app_state(AppState::from_home(home, PathLookup::default(), store));
        assert!(
            reset_unavailable().is_some_and(|reason| reason.contains("couldn't open its database"))
        );
    }
}
