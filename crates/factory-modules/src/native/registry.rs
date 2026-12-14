//! Static inventory and live contributions have different lifetimes. A launch
//! publishes only into the exact inventory revision that requested it.
mod restart;
pub use restart::RestartStatus;

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::SystemTime,
};

use factory_module_api::{CancelToken, Capability, ModuleId, ModuleManifest};

use super::{NativeModule, RemoteModuleProxy};
use crate::{
    ModuleHost,
    host::ModuleEntry,
    lock,
    packages::{ExternalState, Package, PackageFailure, PackageReview},
};
use restart::{Failure, History};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageStatus {
    pub package: Package,
    pub state: Option<ExternalState>,
    pub additional: Vec<Capability>,
    pub running: bool,
    pub error: Option<String>,
    /// Present only during recovery from a previously registered process.
    pub restart: Option<RestartStatus>,
    /// Changes on replacement even when all descriptors are identical.
    pub revision: u64,
}

struct Row {
    status: PackageStatus,
    collision: bool,
    modified: Option<SystemTime>,
    active: Option<Arc<ModuleEntry>>,
    launching: bool,
    timer: Option<CancelToken>,
}

fn modified(package: &Package) -> Option<SystemTime> {
    package
        .executable
        .metadata()
        .and_then(|m| m.modified())
        .ok()
}

impl Row {
    // A package can be edited while module.init or later descriptor requests
    // are in flight. Stop recovery on a changed or no longer approved package.
    fn still_approved(
        &mut self,
        review: Option<PackageReview>,
        modified: Option<SystemTime>,
    ) -> bool {
        match review {
            Some(r) if r.package == self.status.package && modified == self.modified => {
                let approved = r.can_launch();
                self.status.state = r.state;
                self.status.additional = r.additional;
                if approved {
                    return true;
                }
                self.cancel_restart();
            }
            _ => {
                self.cancel_restart();
                self.status.state = None;
                self.status.error = Some("The package or its approval changed. Scan again.".into());
            }
        }
        self.launching = false;
        false
    }

    fn cancel_restart(&mut self) {
        if let Some(stop) = self.timer.take() {
            stop.cancel();
        }
        self.status.restart = None;
        self.status.error = None;
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    // Serializes filesystem transactions, never taken by contribution readers.
    pub(crate) changes: Mutex<()>,
    rows: Mutex<BTreeMap<ModuleId, Row>>,
    failures: Mutex<Vec<PackageFailure>>,
    revision: AtomicU64,
    stopping: AtomicBool,
    history: Mutex<History>,
}

impl Registry {
    fn next(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed)
    }
    // Check the exact installation again on the launch worker. A direct request
    // for a connection must not jump a scheduled or exhausted restart.
    pub(super) fn accepts(&self, package: &Package, revision: Option<u64>) -> bool {
        let modified = modified(package);
        let rows = lock(&self.rows);
        let row = rows.get(package.id());
        match revision {
            Some(revision) => row.is_some_and(|row| {
                row.status.revision == revision
                    && row.status.package == *package
                    && row.modified == modified
            }),
            None => row.is_none_or(|r| r.status.restart.is_none()),
        }
    }

    pub(crate) fn active(&self) -> Vec<Arc<ModuleEntry>> {
        lock(&self.rows)
            .values()
            .filter_map(|r| r.active.clone())
            .collect()
    }
    pub(crate) fn infos(&self) -> Vec<(ModuleManifest, Option<Arc<ModuleEntry>>)> {
        lock(&self.rows)
            .values()
            .filter(|r| !r.collision)
            .map(|r| (r.status.package.manifest().clone(), r.active.clone()))
            .collect()
    }
}

type Changed = Arc<dyn Fn() + Send + Sync>;

impl ModuleHost {
    pub fn native_packages(&self) -> Vec<PackageStatus> {
        lock(&self.registry.rows)
            .values()
            .map(|r| r.status.clone())
            .collect()
    }
    pub fn package_failures(&self) -> Vec<PackageFailure> {
        lock(&self.registry.failures).clone()
    }
    /// Identify the live process behind a window request, even before its
    /// replacement or withdrawal has reached the UI thread.
    pub fn native_revision(&self, module: &str) -> Option<u64> {
        lock(&self.registry.rows)
            .get(module)
            .filter(|row| row.status.running)
            .map(|row| row.status.revision)
    }

    pub fn is_native(&self, id: &str) -> bool {
        lock(&self.registry.rows)
            .get(id)
            .is_some_and(|r| !r.collision)
    }

    /// Run on a worker. Notify once when discovery finishes, then whenever
    /// an individual process finishes starting or exits.
    pub fn rescan_native(self: &Arc<Self>, changed: impl Fn() + Send + Sync + 'static) {
        let changed: Changed = Arc::new(changed);
        let changes = lock(&self.registry.changes);
        if self.native_stopping() {
            return;
        }
        let discovery = self.discover_packages();
        let mut failures = discovery.failures;
        for old in self.native_packages() {
            let id = old.package.id();
            if discovery.packages.iter().any(|p| p.id() == id) {
                continue;
            }
            if let Err(reason) = self.withdraw_native(id) {
                failures.push(PackageFailure {
                    path: old.package.directory,
                    reason,
                });
                continue;
            }
            lock(&self.registry.rows).remove(id);
            if let Err(reason) = self.forget_missing_package(id) {
                failures.push(PackageFailure {
                    path: old.package.directory,
                    reason,
                });
            }
        }
        *lock(&self.registry.failures) = failures;
        let mut launches = Vec::new();
        for package in discovery.packages {
            let id = package.id().clone();
            let collision = self.modules.iter().any(|e| e.manifest.id == id);
            let modified = modified(&package);
            let (state, additional, launch, error) = match self.review_package(&id) {
                Ok(r) if r.package == package && !collision => {
                    let launch = r.can_launch();
                    (r.state, r.additional, launch, None)
                }
                Ok(_) if collision => (
                    None,
                    vec![],
                    false,
                    Some(format!("The module ID `{id}` is already in use.")),
                ),
                Ok(_) => (
                    None,
                    vec![],
                    false,
                    Some("The package changed during discovery. Scan again.".into()),
                ),
                Err(e) => (None, vec![], false, Some(e.to_string())),
            };
            if launch
                && let Some(row) = lock(&self.registry.rows).get_mut(&id)
                && (row.active.is_some() || row.launching || row.status.restart.is_some())
                && row.status.package == package
                && row.modified == modified
            {
                // A scan of an unrelated package cannot bypass a delay, the
                // attempt limit, or a handshake that's already in progress.
                if row.status.restart == Some(RestartStatus::Starting) && !row.launching {
                    row.launching = true;
                    launches.push((id, row.status.revision));
                }
                if row.active.is_some() {
                    row.status.error = None;
                }
                row.status.state = state;
                row.status.additional = additional;
                continue;
            }
            if let Err(error) = self.withdraw_native(&id) {
                if let Some(row) = lock(&self.registry.rows).get_mut(&id) {
                    row.status.error = Some(error);
                }
                continue;
            }
            let revision = self.registry.next();
            let status = PackageStatus {
                package,
                state,
                additional,
                running: false,
                error,
                restart: None,
                revision,
            };
            let mut rows = lock(&self.registry.rows);
            if self.native_stopping() {
                return;
            }
            rows.insert(
                id.clone(),
                Row {
                    status,
                    collision,
                    modified,
                    active: None,
                    launching: launch,
                    timer: None,
                },
            );
            if launch {
                launches.push((id, revision));
            }
        }
        drop(changes);
        changed();
        for (id, revision) in launches {
            let host = self.clone();
            let notify = changed.clone();
            let key = id.clone();
            if thread::Builder::new()
                .name("native registration".into())
                .spawn(move || {
                    host.register_native(key, revision, notify);
                })
                .is_err()
            {
                self.publish_native(
                    id,
                    revision,
                    Err("Could not start a registration worker.".into()),
                    changed.clone(),
                );
            }
        }
    }

    fn current_revision(&self, id: &ModuleId, revision: u64) -> bool {
        !self.is_shut_down()
            && lock(&self.registry.rows)
                .get(id)
                .is_some_and(|r| r.status.revision == revision)
    }

    fn register_native(self: &Arc<Self>, id: ModuleId, revision: u64, changed: Changed) {
        // Taking the cancellation token and checking the revision must be
        // atomic with respect to a withdrawal. The handshake runs unlocked.
        let (slot, stop) = {
            let _guard = lock(&self.toggling);
            if self.native_stopping() || !self.current_revision(&id, revision) {
                return;
            }
            self.native.slot(&id)
        };
        let result = self.launch_native(&id, &slot, &stop, Some(revision));
        self.publish_native(id, revision, result, changed);
    }

    fn publish_native(
        self: &Arc<Self>,
        id: ModuleId,
        revision: u64,
        result: Result<Arc<NativeModule>, String>,
        changed: Changed,
    ) {
        // Do all remote preparation before taking any host locks.
        let prepared = result.as_ref().map_err(Clone::clone).and_then(|native| {
            let module = Arc::new(RemoteModuleProxy::new(native.clone())?);
            Ok(Arc::new(ModuleEntry {
                manifest: native.package().manifest().clone(),
                module,
                ctx: native.context.clone(),
                activity: Arc::default(),
                running: Mutex::new(None),
            }))
        });
        let review = self.review_package(&id).ok();
        let modified = review.as_ref().and_then(|r| modified(&r.package));
        let guard = lock(&self.toggling);
        if !self.current_revision(&id, revision) || self.native_stopping() {
            return;
        }
        let approved = lock(&self.registry.rows)
            .get_mut(&id)
            .is_some_and(|row| row.still_approved(review, modified));
        if !approved {
            drop(guard);
            if let Ok(native) = result {
                native.stop();
            }
            changed();
            return;
        }
        let recovering = lock(&self.registry.rows)[&id].status.restart.is_some();
        let entry = prepared.and_then(|entry| {
            if result
                .as_ref()
                .is_ok_and(|native| native.peer().is_closed())
            {
                return Err("The module disconnected during startup.".into());
            }
            self.turn_on(&entry, || {
                if let Some(row) = lock(&self.registry.rows).get_mut(&id) {
                    row.status.running = true;
                    row.status.error = None;
                    row.status.restart = None;
                    row.launching = false;
                    row.active = Some(entry.clone());
                }
            })
            .map_err(|e| e.to_string())
        });
        if let Err(err) = entry {
            // Keep the row in flight until this process has stopped. A manual
            // retry or an advanced test clock must negotiate a fresh peer.
            drop(guard);
            if let Ok(native) = result {
                native.stop();
            }
            let _guard = lock(&self.toggling);
            if !self.current_revision(&id, revision) || self.native_stopping() {
                return;
            }
            if recovering {
                self.recover_native(&id, Failure::Launch, changed.clone());
            } else if let Some(row) = lock(&self.registry.rows).get_mut(&id) {
                // Incompatible packages on first launch are not a crash loop.
                row.launching = false;
                row.status.error = Some(self.shared.redactors.redact(&err));
            }
        } else if let Ok(native) = result {
            if recovering {
                log::info!(target: "bruk::modules", "module.restarted id={}", self.shared.redactors.redact(id.as_str()));
            }
            drop(guard);
            if native.package().manifest().contributions.exporter.is_some() {
                self.restore_exporter(id.as_str());
            }
            let host = Arc::downgrade(self);
            let module = Arc::downgrade(&native);
            let notify = changed.clone();
            native
                .peer()
                .disconnected()
                .on_cancel(move || {
                    if let Some(host) = host.upgrade() {
                        let timed_out = module.upgrade().is_some_and(|n| n.peer().timed_out());
                        host.native_disconnected(id, revision, timed_out, notify);
                    }
                })
                .keep();
        }
        changed();
    }

    fn native_disconnected(
        self: &Arc<Self>,
        id: ModuleId,
        revision: u64,
        timed_out: bool,
        changed: Changed,
    ) {
        let guard = lock(&self.toggling);
        if !self.current_revision(&id, revision) {
            return;
        }
        let entry = lock(&self.registry.rows).get_mut(&id).and_then(|row| {
            row.status.running = false;
            // Keep the row occupied across turn_off so a concurrent scan
            // cannot launch it between withdrawal and the restart decision.
            row.active.clone()
        });
        if let Some(entry) = entry {
            let _ = self.turn_off(&entry, true);
            let failure = if timed_out {
                Failure::Timeout
            } else {
                Failure::Disconnected
            };
            self.recover_native(&id, failure, changed.clone());
        }
        drop(guard);
        changed();
    }

    /// Stop a connection deliberately, including any waiting restart. Package
    /// changes use withdraw_native instead to refuse an edit during active work.
    pub fn stop_native(&self, id: &ModuleId) {
        let _changes = lock(&self.registry.changes);
        let _ = self.retire_native(id, true);
    }

    // The caller serializes package edits with changes. Invalidate pending
    // results before stopping the process, with no catalog lock over shutdown.
    pub(crate) fn withdraw_native(&self, id: &ModuleId) -> Result<(), String> {
        self.retire_native(id, false)
    }

    fn retire_native(&self, id: &ModuleId, force: bool) -> Result<(), String> {
        let guard = lock(&self.toggling);
        let active = lock(&self.registry.rows)
            .get(id)
            .and_then(|r| r.active.clone());
        if let Some(entry) = active {
            self.turn_off(&entry, force).map_err(|e| e.to_string())?;
        }
        if let Some(row) = lock(&self.registry.rows).get_mut(id) {
            row.cancel_restart();
            row.launching = false;
            row.status.revision = self.registry.next();
            row.status.running = false;
            row.active = None;
        }
        drop(guard);
        self.native.stop(id);
        Ok(())
    }

    pub(crate) fn clear_native_registry(&self) {
        let _guard = lock(&self.toggling);
        let rows = std::mem::take(&mut *lock(&self.registry.rows));
        for mut row in rows.into_values() {
            row.cancel_restart();
            if let Some(entry) = row.active {
                let _ = self.turn_off(&entry, true);
            }
        }
    }
}
