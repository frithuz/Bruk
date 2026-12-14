//! Updating Bruk itself: checking for, downloading and installing a new version.

use factory_updater::updates_enabled;
use nsh_core::prelude::*;

use crate::in_flight::work_in_flight;
use crate::jobs::{flatten_worker_result, run_in_background, run_job, thread_channel};
use crate::shell::shell;
use crate::state::core;

pub fn check_bruk_update() {
    if !updates_enabled() {
        return;
    }
    shell().update(|s| {
        s.status_message = Some(
            "Bruk 1.0.0 (data schema 8) is available in Software Update — install to resume syncing gpu-01."
                .to_owned(),
        );
    });
}

pub fn current_app_version() -> String {
    factory_updater::current_version()
}

/// The updater's state and whether its banner was dismissed. They are kept in a signal of their
/// own, so a download's progress, reported several times a second, doesn't draw the rest of the
/// app again.
#[derive(Clone, Default)]
pub(crate) struct Updater {
    pub(crate) state: factory_updater::UpdaterState,
    pub(crate) banner_dismissed: bool,
    /// Bruk is quitting to restart in the update it staged, not for good.
    pub(crate) restarting: bool,
}

impl Updater {
    pub(crate) fn banner_visible(&self) -> bool {
        !self.banner_dismissed
            && matches!(
                self.state,
                factory_updater::UpdaterState::Available(_)
                    | factory_updater::UpdaterState::Downloading { .. }
                    | factory_updater::UpdaterState::ReadyToRestart { .. }
                    | factory_updater::UpdaterState::Installing { .. }
                    | factory_updater::UpdaterState::StagedOnQuit { .. }
            )
    }

    /// Records how much of the download has arrived, while one is running.
    pub(crate) fn record_progress(&mut self, received: u64, total: Option<u64>) {
        if let factory_updater::UpdaterState::Downloading {
            received: cur_received,
            total: cur_total,
            ..
        } = &mut self.state
        {
            *cur_received = received;
            if total.is_some() {
                *cur_total = total;
            }
        }
    }
}

fn updater() -> Signal<Updater> {
    global::<Updater>()
}

/// Whether an update is being downloaded or installed, which a reset waits for: it deletes what
/// was downloaded.
pub(crate) fn update_under_way() -> bool {
    updates_enabled()
        && updater().with_untracked(|u| {
            matches!(
                u.state,
                factory_updater::UpdaterState::Downloading { .. }
                    | factory_updater::UpdaterState::Installing { .. }
            )
        })
}

/// Forgets the update found or downloaded, for a reset, which deletes what was downloaded.
pub(crate) fn forget_everything() {
    updater().set(Updater::default());
}

pub fn updater_state() -> factory_updater::UpdaterState {
    if updates_enabled() {
        updater().with(|u| u.state.clone())
    } else {
        factory_updater::UpdaterState::Unavailable(factory_updater::DEV_BUILD_REASON.to_owned())
    }
}

pub fn updater_banner_visible() -> bool {
    updates_enabled() && updater().with(Updater::banner_visible)
}

pub fn dismiss_updater_banner() {
    updater().update(|u| {
        u.banner_dismissed = true;
    });
}

/// Checks GitHub Releases in the background on startup when auto-checks are enabled and Bruk
/// is running from a packaged `.app` bundle. Never runs in dev builds, Demo Mode, or tests.
pub(crate) fn maybe_check_for_updates_on_launch() {
    let should_check = updates_enabled()
        && core().with_untracked(|s| !s.demo_mode && s.preferences.general.auto_check_updates)
        && !updater().with_untracked(|u| u.state.is_busy());
    if !should_check || !factory_updater::has_packaged_updater_config() {
        return;
    }
    run_update_check(true);
}

/// Triggers an explicit user-initiated check for updates.
pub fn check_for_updates() {
    if updates_enabled() {
        run_update_check(false);
    }
}

fn run_update_check(silent: bool) {
    run_job(
        updater(),
        "checking for an update to Bruk",
        |u| {
            if u.state.is_busy() {
                return None;
            }
            if !silent {
                u.state = factory_updater::UpdaterState::Checking;
                u.banner_dismissed = false;
            }
            Some(factory_updater::check_for_update)
        },
        move |u, outcome| match flatten_worker_result(outcome) {
            Ok(factory_updater::CheckOutcome::Available(update)) => {
                // Both reasons are local explanations, never the release notes or URL.
                let blocked =
                    update
                        .install_blocked_reason
                        .as_deref()
                        .unwrap_or(if update.can_install {
                            "none"
                        } else if update.sha256.is_none() {
                            "no_checksum"
                        } else {
                            "no_installation"
                        });
                log::info!(target: "bruk::app", "updater.check.done silent={silent} outcome=available current={} latest={} can_install={} blocked={blocked:?}", current_app_version(), update.version, update.can_install);
                u.state = factory_updater::UpdaterState::Available(update);
                u.banner_dismissed = false;
            }
            Ok(factory_updater::CheckOutcome::UpToDate { current_version }) => {
                log::info!(target: "bruk::app", "updater.check.done silent={silent} outcome=up_to_date current={current_version} latest=- can_install=false blocked=none");
                if !silent {
                    u.state = factory_updater::UpdaterState::UpToDate { current_version };
                }
            }
            Ok(factory_updater::CheckOutcome::Unavailable(reason)) => {
                log::info!(target: "bruk::app", "updater.check.done silent={silent} outcome=unavailable current={} latest=- can_install=false blocked={reason:?}", current_app_version());
                if !silent {
                    u.state = factory_updater::UpdaterState::Unavailable(reason);
                }
            }
            Err(err) => {
                log::warn!(target: "bruk::app", "updater.check.failed silent={silent} current={} err={}", current_app_version(), failure_kind(&err));
                if !silent {
                    u.state = factory_updater::UpdaterState::Error(err);
                }
            }
        },
    );
}

/// Downloads and verifies the currently available release archive on a background thread.
pub fn download_available_update() {
    if !updates_enabled() {
        return;
    }
    let update = {
        let mut target = None;
        updater().update(|u| {
            if let factory_updater::UpdaterState::Available(avail) = &u.state
                && avail.can_install
            {
                let cloned = avail.clone();
                u.state = factory_updater::UpdaterState::Downloading {
                    update: cloned.clone(),
                    received: 0,
                    total: cloned.size,
                };
                u.banner_dismissed = false;
                target = Some(cloned);
            }
        });
        target
    };
    let Some(update) = update else {
        return;
    };

    enum DownloadEvent {
        Progress { received: u64, total: Option<u64> },
        Finished(Result<std::path::PathBuf, String>),
    }

    let (tx, rx) = thread_channel::<DownloadEvent>("an update's download reporting to the window");
    let worker_update = update.clone();
    // Busy in this Bruk's work in flight until it has sent how it ended, which is on its way then.
    let downloading = work_in_flight().start("downloading an update to Bruk");
    std::thread::spawn(move || {
        let _downloading = downloading;
        let progress_tx = tx.clone();
        let version = &worker_update.version;
        let started = std::time::Instant::now();
        let mut bytes = 0;
        log::info!(target: "bruk::app", "updater.download.start version={version}");
        let result = factory_updater::download_update(&worker_update, |received, total| {
            bytes = received;
            progress_tx.send(DownloadEvent::Progress { received, total });
        });
        let ms = started.elapsed().as_millis();
        match &result {
            Ok(_) => {
                log::info!(target: "bruk::app", "updater.download.done version={version} bytes={bytes} ms={ms} sha256_verified=true")
            }
            Err(err) => {
                log::error!(target: "bruk::app", "updater.download.failed version={version} bytes={bytes} ms={ms} err={}", failure_kind(err))
            }
        }
        tx.send(DownloadEvent::Finished(result));
        tx.close();
    });

    Owner::detached().run(|| {
        spawn(async move {
            while let Some((event, _landing)) = rx.next().await {
                match event {
                    DownloadEvent::Progress { received, total } => {
                        updater().update(|u| u.record_progress(received, total));
                    }
                    DownloadEvent::Finished(Ok(archive_path)) => {
                        updater().update(|u| {
                            u.state = factory_updater::UpdaterState::ReadyToRestart {
                                version: update.version.clone(),
                                notes: update.notes.clone(),
                                archive_path,
                            };
                            u.banner_dismissed = false;
                        });
                    }
                    DownloadEvent::Finished(Err(err)) => {
                        updater().update(|u| {
                            u.state = factory_updater::UpdaterState::Error(err);
                        });
                    }
                }
            }
        });
    });
}

/// Installs a downloaded update archive over the running `Bruk.app` and restarts the app.
pub fn install_and_restart_update() {
    if !updates_enabled() {
        return;
    }
    let pending = {
        let mut target = None;
        updater().update(|u| {
            if let factory_updater::UpdaterState::ReadyToRestart {
                version,
                archive_path,
                ..
            } = &u.state
            {
                let version = version.clone();
                let archive_path = archive_path.clone();
                u.state = factory_updater::UpdaterState::Installing {
                    version: version.clone(),
                };
                target = Some((version, archive_path));
            }
        });
        target
    };
    let Some((version, archive_path)) = pending else {
        return;
    };

    run_in_background(
        "installing an update to Bruk",
        move || {
            factory_updater::install_downloaded_update(
                &archive_path,
                nsh_core::restart::remember_program,
            )
        },
        move |result| match flatten_worker_result(result) {
            Ok(renamed) => {
                log::info!(target: "bruk::app", "updater.installed version={version} restart=true");
                if let Some(bundle) = renamed {
                    start_renamed_app(&bundle);
                }
                nsh_core::element::desktop::restart();
            }
            Err(err) => {
                log::error!(target: "bruk::app", "updater.install_failed version={version} err={}", failure_kind(&err));
                updater().update(|u| {
                    u.state = factory_updater::UpdaterState::Error(err);
                });
            }
        },
    );
}

/// Unpacks and verifies the downloaded update now so it swaps in automatically when Bruk quits.
pub fn stage_update_for_quit() {
    if !updates_enabled() {
        return;
    }
    let pending = {
        let mut target = None;
        updater().update(|u| {
            if let factory_updater::UpdaterState::ReadyToRestart {
                version,
                archive_path,
                ..
            } = &u.state
            {
                let version = version.clone();
                let archive_path = archive_path.clone();
                u.state = factory_updater::UpdaterState::Installing {
                    version: version.clone(),
                };
                target = Some((version, archive_path));
            }
        });
        target
    };
    let Some((version, archive_path)) = pending else {
        return;
    };

    let v = version.clone();
    run_in_background(
        "staging an update to Bruk for quit",
        move || factory_updater::stage_downloaded_update_for_quit(v, archive_path),
        move |result| {
            updater().update(|u| match flatten_worker_result(result) {
                Ok(()) => {
                    log::info!(target: "bruk::app", "updater.staged version={version}");
                    u.state = factory_updater::UpdaterState::StagedOnQuit { version };
                }
                Err(err) => {
                    log::error!(target: "bruk::app", "updater.stage_failed version={version} err={}", failure_kind(&err));
                    u.state = factory_updater::UpdaterState::Error(err);
                }
            });
        },
    );
}

/// Restarts the app immediately when an update has already been staged for quit; the `on_app_quit`
/// hook swaps the bundle in place before the restarted process launches.
pub fn restart_for_staged_update() {
    if let factory_updater::UpdaterState::StagedOnQuit { version } = updater_state() {
        log::info!(target: "bruk::app", "updater.restart_staged version={version}");
        updater().update(|u| u.restarting = true);
        nsh_core::element::desktop::restart();
    }
}

/// Swaps in the update staged for quit, if there is one, as Bruk quits.
pub fn finish_staged_update() {
    let renamed =
        factory_updater::finish_staged_update_on_quit(nsh_core::restart::remember_program);
    if let Some(bundle) = renamed
        && updater().with_untracked(|u| u.restarting)
    {
        start_renamed_app(&bundle);
    }
}

/// Has the app an update renamed start once this one has quit. nsh's restart opens the old name,
/// which is gone.
fn start_renamed_app(bundle: &std::path::Path) {
    if let Err(err) = factory_updater::open_once_this_process_exits(bundle) {
        log::error!(target: "bruk::app", "updater.restart_failed err={}", failure_kind(&err));
    }
}

/// Opens the release download URL in the user's default browser when in-place replacement is
/// unavailable (e.g. App Translocation or read-only install directory).
pub fn open_update_download_url() {
    if !updates_enabled() {
        return;
    }
    let url = updater().with_untracked(|u| match &u.state {
        factory_updater::UpdaterState::Available(update) => Some(update.url.clone()),
        _ => None,
    });
    if let Some(url) = url {
        crate::shell::open_external_url(url, "update");
    }
}

/// The detailed UI error can include a redirect URL. Keep only the
/// operation that failed in the system log.
fn failure_kind(error: &str) -> &'static str {
    match error {
        e if e.starts_with("Could not check for updates:") => "manifest",
        e if e.starts_with("Could not download update signature:") => "signature",
        e if e.starts_with("Update check failed:") => "manifest_verification",
        e if e.starts_with("Update checksum verification failed:") => "checksum",
        e if e.starts_with("Update verification failed:") => "verification",
        e if e.starts_with("Server returned HTTP") => "http_status",
        e if e.starts_with("Network request failed:") || e.starts_with("Download interrupted:") => {
            "network"
        }
        e if e.starts_with("Refusing insecure update URL:") => "insecure_url",
        e if e.starts_with("Could not stage update") => "staging",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_actions_and_copied_states_do_nothing_in_dev() {
        if updates_enabled() {
            return;
        }
        let runtime = nsh_core::element::Runtime::default();
        let _scope = runtime.enter();
        // None of the entry points should start a worker, open a URL or schedule a restart.
        for state in [
            factory_updater::UpdaterState::Available(factory_updater::AvailableUpdate {
                version: "1.0".into(),
                notes: None,
                url: "https://invalid.invalid".into(),
                sha256: None,
                size: None,
                can_install: true,
                install_blocked_reason: None,
            }),
            factory_updater::UpdaterState::ReadyToRestart {
                version: "1.0".into(),
                notes: None,
                archive_path: "sentinel".into(),
            },
            factory_updater::UpdaterState::StagedOnQuit {
                version: "1.0".into(),
            },
        ] {
            updater().update(|u| u.state = state.clone());
            assert!(!updater_banner_visible());
            assert!(matches!(
                updater_state(),
                factory_updater::UpdaterState::Unavailable(_)
            ));
            check_for_updates();
            download_available_update();
            stage_update_for_quit();
            install_and_restart_update();
            restart_for_staged_update();
            open_update_download_url();
            finish_staged_update();
            updater().with_untracked(|u| {
                assert_eq!(u.state, state);
                assert!(!u.restarting);
            });
        }
    }
}
