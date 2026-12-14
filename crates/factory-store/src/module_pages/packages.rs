//! Local package transactions for Settings. Only the host reads package files or decides
//! whether a process can start. In particular, review never asks an executable for metadata.
use std::{path::PathBuf, sync::Arc};

use factory_module_api::{CancelToken, ModuleId};
use factory_modules::{ModuleHost, packages::PackageReview};
use factory_types::ProviderLabel;
use nsh_core::prelude::*;

use crate::host::{is_current_host, package_changes};

use super::{
    PackageFailure, PackageStatus, RestartStatus, host, host_answer, installing_agent, page_signal,
    refresh_native_modules, run_in_background, update_page,
};

pub(crate) fn package_picker_error(reason: String) {
    update_page(|page| {
        page.package_feedback = None;
        page.package_error = Some(reason);
    });
}

enum Change {
    Refresh,
    Installed { id: String, name: String },
    Cancelled,
    Feedback(String),
}

/// Run a single package change followed by discovery. A failed commit can have already stopped
/// the old process, and a stale review needs to show what changed, so scan on errors too.
fn change_package(
    cancel: Option<CancelToken>,
    change: impl FnOnce(&ModuleHost) -> Result<Change, String> + Send + 'static,
) {
    if crate::reset::resetting_now() || page_signal().with_untracked(|s| s.page.package_busy) {
        return;
    }
    let host = match host() {
        Ok(host) => host,
        Err((_, reason)) => return package_picker_error(reason),
    };
    page_signal().update(|s| {
        s.page.package_busy = true;
        s.page.package_cancellable = cancel.is_some();
        s.page.package_error = None;
        s.page.package_feedback = None;
        s.install = cancel;
    });
    let changed = package_changes(&host);
    let worker = Arc::clone(&host);
    run_in_background(
        "Settings › Modules: updating local module packages",
        move || {
            let result = change(&worker);
            if !matches!(result, Ok(Change::Cancelled)) {
                worker.rescan_native(changed);
            }
            result
        },
        move |answer| {
            if !is_current_host(&host) {
                return;
            }
            batch(|| {
                // The scan's notification and this answer may arrive in either order.
                page_signal().update(|s| {
                    s.install = None;
                    let page = &mut s.page;
                    page.package_busy = false;
                    page.package_cancellable = false;
                    match host_answer(answer) {
                        Ok(Change::Refresh) => {}
                        Ok(Change::Installed { id, name }) => {
                            page.selected = Some(id);
                            page.package_feedback = Some(format!("Installed {name}."));
                        }
                        Ok(Change::Cancelled) => {
                            page.package_feedback = Some("Module installation cancelled.".into())
                        }
                        Ok(Change::Feedback(message)) => page.package_feedback = Some(message),
                        Err(reason) => page.package_error = Some(reason),
                    }
                });
                refresh_native_modules(&host);
            });
        },
    );
}

/// Discover manually installed packages without overriding the host’s restart policy.
pub fn rescan_native_modules() {
    change_package(None, |_| Ok(Change::Refresh));
}

/// Restart only the stopped installation shown in Settings or the Inbox. The host
/// rechecks the package and its approval on the ensuing scan. No request is retried.
pub fn restart_module(id: &ModuleId, revision: u64) {
    if !page_signal().with_untracked(|s| {
        s.page.packages.iter().any(|status| {
            status.package.id() == id
                && status.revision == revision
                && status.restart == Some(RestartStatus::Stopped)
        })
    }) {
        return;
    }
    let id = id.clone();
    change_package(None, move |host| {
        host.restart_native(&id)?;
        Ok(Change::Refresh)
    });
}

fn agent_installing(id: &str) -> bool {
    let agent = page_signal().with_untracked(|s| {
        s.page
            .packages
            .iter()
            .find(|status| status.running && status.package.id().as_str() == id)
            .and_then(|status| installing_agent(status.package.manifest()))
            .map(|agent| agent.label().to_owned())
    });
    if let Some(agent) = agent {
        package_picker_error(format!(
            "{agent} is installing. Try again when it finishes."
        ));
        true
    } else {
        false
    }
}

/// Install a folder or ZIP, or replace only the package explicitly selected for replacement.
pub fn install_module_package(source: PathBuf, replace: Option<String>) {
    if replace.as_deref().is_some_and(agent_installing) {
        return;
    }
    let cancel = CancelToken::new();
    change_package(Some(cancel.clone()), move |host| {
        let result = match replace {
            Some(id) => {
                let id = ModuleId::new(id).map_err(|err| err.to_string())?;
                host.replace_package(&id, &source, &cancel)
            }
            None => host.install_package(&source, &cancel),
        };
        match result {
            Ok(package) => Ok(Change::Installed {
                id: package.id().to_string(),
                name: package.manifest().name.clone(),
            }),
            Err(reason) if cancel.is_cancelled() && reason == "Module installation cancelled" => {
                Ok(Change::Cancelled)
            }
            Err(reason) => Err(reason),
        }
    });
}

/// The host honors this until the commit starts. A successful commit still reports success.
pub fn cancel_module_install() {
    if let Some(cancel) = page_signal().with_untracked(|s| s.install.clone()) {
        cancel.cancel();
        update_page(|page| page.package_cancellable = false);
    }
}

pub fn approve_reviewed_package(status: PackageStatus) {
    review(status, true);
}

pub fn decline_reviewed_package(status: PackageStatus) {
    review(status, false);
}

fn review(status: PackageStatus, approve: bool) {
    // Do not reconstruct consent by ID from a fresh read. Keep the exact review visible when
    // the button was drawn. The host compares it with disk and saved grants under its lock.
    if status.running
        || status.error.is_some()
        || !page_signal().with_untracked(|s| s.page.packages.contains(&status))
    {
        return package_picker_error("The module changed. Review its access again.".into());
    }
    let review = PackageReview {
        package: status.package,
        state: status.state,
        additional: status.additional,
    };
    change_package(None, move |host| {
        let outcome = if approve {
            host.approve_package(&review)
        } else {
            host.decline_package(&review)
        };
        outcome.map_err(|err| err.to_string())?;
        Ok(Change::Feedback(if approve {
            "Access approved.".into()
        } else {
            "Access declined. The module is inactive.".into()
        }))
    });
}

pub(super) fn switch_package(id: &ModuleId, enabled: bool) {
    if !enabled && agent_installing(id.as_str()) {
        return;
    }
    let id = id.clone();
    change_package(None, move |host| {
        host.set_package_enabled(&id, enabled)
            .map_err(|err| err.to_string())?;
        Ok(Change::Refresh)
    });
}

pub fn uninstall_module_package(id: &str) {
    if agent_installing(id) {
        return;
    }
    let Some(id) = page_signal().with_untracked(|s| {
        s.page
            .packages
            .iter()
            .find(|status| status.package.id().as_str() == id)
            .map(|status| status.package.id().clone())
    }) else {
        return package_picker_error("The installation changed. Scan for modules again.".into());
    };
    change_package(None, move |host| {
        host.uninstall_package(&id)?;
        Ok(Change::Feedback(format!("Uninstalled {id}.")))
    });
}

/// The host matches the exact failed entry again. A changed row or a repaired package is safe.
pub fn remove_failed_package(failure: PackageFailure) {
    change_package(None, move |host| {
        host.uninstall_invalid_package(&failure)?;
        Ok(Change::Feedback("Removed the invalid package.".into()))
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{module_host_slot, modules_page, work_in_flight};
    use factory_modules::ModuleHostConfig;
    use nsh_core::{ApproxTextEngine, Core, Size, element::Registry};
    use std::{
        path::Path,
        sync::mpsc,
        time::{Duration, Instant},
    };

    /// Run a gesture before polling any spawned tasks, so cancellation and changing hosts
    /// happen deterministically before the worker can commit or report a result.
    fn gesture(core: &mut Core<ApproxTextEngine>, run: impl Fn() + Send + Sync + 'static) {
        let mut registry = Registry::new();
        registry.setup(run);
        core.set_components(registry);
    }

    #[test]
    fn cancellation_and_switching_profiles_retire_the_install_in_flight() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        let mut core = Core::new(ApproxTextEngine, Size::default());
        let (wake, wakes) = mpsc::channel();
        core.set_task_notify(Arc::new(move || {
            let _ = wake.send(());
        }));
        let (send, received) = mpsc::channel();
        let start = |path: &Path| Arc::new(ModuleHost::start(ModuleHostConfig::new(path), vec![]));
        let first = start(old.path());
        let second = start(new.path());
        gesture(&mut core, move || {
            let slot = module_host_slot();
            slot.started(slot.begin_start(), first.clone());
            send.send(work_in_flight()).unwrap();
        });
        let work = received.recv().unwrap();
        let settle = |core: &mut Core<ApproxTextEngine>| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                core.run_component_tasks();
                if work.is_idle() {
                    return;
                }
                wakes
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
            }
        };
        let install =
            || install_module_package("../../protocol/1.0/examples/acme.notes".into(), None);
        gesture(&mut core, move || {
            install();
            assert!(modules_page().package_cancellable);
            cancel_module_install();
            assert!(!modules_page().package_cancellable);
            assert!(modules_page().package_busy);
            install(); // Cannot replace the cancelled job before it lands.
        });
        settle(&mut core);
        gesture(&mut core, move || {
            let page = modules_page();
            assert!(!page.package_busy);
            assert!(page.package_feedback.unwrap().contains("cancelled"));
            assert!(page.packages.is_empty());
            install();
            let token = page_signal().with_untracked(|s| s.install.clone().unwrap());
            super::super::forget_everything();
            assert!(token.is_cancelled());
            let slot = module_host_slot();
            slot.started(slot.begin_start(), second.clone());
            package_picker_error("New profile".into());
        });
        settle(&mut core);
        gesture(&mut core, || {
            let page = modules_page();
            assert!(!page.package_busy);
            assert_eq!(page.package_error.as_deref(), Some("New profile"));
            assert_eq!(page.package_feedback, None);
            assert!(page.packages.is_empty());
            module_host_slot().shutdown();
        });
        for dir in [old, new] {
            assert!(!dir.path().join("external/acme.notes").exists());
        }
    }
}
