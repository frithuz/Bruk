//! Static inventory and live contributions have different lifetimes. A launch
//! publishes only into the exact inventory revision that requested it.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::SystemTime,
};

use factory_module_api::{Capability, ModuleId, ModuleManifest};

use super::{NativeModule, RemoteModuleProxy};
use crate::{
    ModuleHost,
    host::ModuleEntry,
    lock,
    packages::{ExternalState, Package, PackageFailure},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageStatus {
    pub package: Package,
    pub state: Option<ExternalState>,
    pub additional: Vec<Capability>,
    pub running: bool,
    pub error: Option<String>,
    /// Changes on replacement even when all descriptors are identical.
    pub revision: u64,
}

struct Row {
    status: PackageStatus,
    collision: bool,
    modified: Option<SystemTime>,
    active: Option<Arc<ModuleEntry>>,
}

#[derive(Default)]
pub(crate) struct Registry {
    // Serializes filesystem transactions, never taken by contribution readers.
    pub(crate) changes: Mutex<()>,
    rows: Mutex<BTreeMap<ModuleId, Row>>,
    failures: Mutex<Vec<PackageFailure>>,
    revision: AtomicU64,
}

impl Registry {
    fn next(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed)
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
        if self.is_shut_down() {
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
            let modified = package
                .executable
                .metadata()
                .and_then(|m| m.modified())
                .ok();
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
                && row.active.is_some()
                && row.status.package == package
                && row.modified == modified
            {
                row.status.error = None;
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
                revision,
            };
            if self.is_shut_down() {
                return;
            }
            lock(&self.registry.rows).insert(
                id.clone(),
                Row {
                    status,
                    collision,
                    modified,
                    active: None,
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
                    let result = {
                        let _guard = lock(&host.toggling);
                        if !host.current_revision(&key, revision) {
                            return;
                        }
                        host.start_native(key.clone())
                    };
                    let result = result
                        .recv()
                        .unwrap_or_else(|_| Err("Module launch failed.".into()));
                    host.publish_native(key, revision, result, notify);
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
        let guard = lock(&self.toggling);
        if !self.current_revision(&id, revision) {
            return;
        }
        let entry = prepared.and_then(|entry| {
            if lock(&self.registry.rows)[&id].status.package.manifest() != &entry.manifest {
                return Err("The package changed. Scan again.".into());
            }
            self.turn_on(&entry, || {
                if let Some(row) = lock(&self.registry.rows).get_mut(&id) {
                    row.status.running = true;
                    row.active = Some(entry.clone());
                }
            })
            .map_err(|e| e.to_string())
        });
        let running = entry.is_ok();
        if let Err(err) = entry
            && let Some(row) = lock(&self.registry.rows).get_mut(&id)
        {
            row.status.error = Some(self.shared.redactors.redact(&err));
        }
        drop(guard);
        if let Ok(native) = result {
            if running {
                let host = Arc::downgrade(self);
                let notify = changed.clone();
                native
                    .peer()
                    .disconnected()
                    .on_cancel(move || {
                        if let Some(host) = host.upgrade() {
                            let guard = lock(&host.toggling);
                            if !host.current_revision(&id, revision) {
                                return;
                            }
                            let entry = lock(&host.registry.rows).get_mut(&id).and_then(|row| {
                                row.status.error = Some(
                                    "The module disconnected. Scan again to restart it.".into(),
                                );
                                row.status.running = false;
                                row.active.take()
                            });
                            if let Some(entry) = entry {
                                let _ = host.turn_off(&entry, true);
                            }
                            drop(guard);
                            notify();
                        }
                    })
                    .keep();
            } else {
                native.stop();
            }
        }
        changed();
    }

    // The caller serializes package edits with changes. Invalidate pending
    // results before stopping the process, with no catalog lock over shutdown.
    pub(crate) fn withdraw_native(&self, id: &ModuleId) -> Result<(), String> {
        let guard = lock(&self.toggling);
        let active = lock(&self.registry.rows)
            .get(id)
            .and_then(|r| r.active.clone());
        if let Some(entry) = active {
            self.turn_off(&entry, false).map_err(|e| e.to_string())?;
        }
        if let Some(row) = lock(&self.registry.rows).get_mut(id) {
            row.status.revision = self.registry.next();
            row.status.running = false;
            row.active = None;
        }
        drop(guard);
        self.stop_native(id);
        Ok(())
    }

    pub(crate) fn clear_native_registry(&self) {
        let _guard = lock(&self.toggling);
        let rows = std::mem::take(&mut *lock(&self.registry.rows));
        for entry in rows.into_values().filter_map(|r| r.active) {
            let _ = self.turn_off(&entry, true);
        }
    }
}
