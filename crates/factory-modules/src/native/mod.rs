//! An approved module gets one process in this host. Its live declaration must
//! match what the user reviewed before it can call even one host service.

mod child;
mod http;
mod proxy;
mod registry;
mod services;
pub use proxy::RemoteModuleProxy;
pub use registry::PackageStatus;
pub(crate) use registry::Registry;

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{CancelToken, ModuleContext, ModuleId};
use factory_module_protocol::{Hello, Init, Offer, Peer, RpcError};
use serde_json::{Value, json};

use crate::{ModuleHost, lock, packages::Package};
use child::NativeChild;

const STARTUP: Duration = Duration::from_secs(3);
const SHUTDOWN: Duration = Duration::from_millis(500);

/// One initialized connection, never rebound on restart. Outstanding calls on
/// an old connection must not follow the module into its new process.
pub struct NativeModule {
    child: NativeChild,
    package: Package,
    selected: Offer,
    context: crate::host::HostContext,
    registration: Value,
}

impl NativeModule {
    pub fn peer(&self) -> &Peer {
        &self.child.peer
    }
    pub fn package(&self) -> &Package {
        &self.package
    }
    pub fn selected(&self) -> &Offer {
        &self.selected
    }
    pub fn context(&self) -> &ModuleContext {
        &self.context
    }
    pub fn registration(&self) -> &Value {
        &self.registration
    }

    fn stop(&self) {
        let _ = self
            .peer()
            .call("module.shutdown", json!({}), &CancelToken::new(), SHUTDOWN);
        self.child.stop();
    }
}

#[derive(Default)]
pub(crate) struct Processes(Mutex<BTreeMap<ModuleId, Arc<Slot>>>);

// Serialize a launch against a stop of the same ID only. Never hold the
// process map or the module registry over requests or child cleanup.
#[derive(Default)]
struct Slot {
    current: Mutex<Option<Arc<NativeModule>>>,
    stop: Mutex<CancelToken>,
}

impl Slot {
    fn stop(&self) {
        let stop = lock(&self.stop).clone();
        stop.cancel();
        let mut current = lock(&self.current);
        if let Some(module) = current.take() {
            module.stop();
        }
        *lock(&self.stop) = CancelToken::new();
    }
}

impl Processes {
    pub(crate) fn shutdown(&self) {
        let slots = std::mem::take(&mut *lock(&self.0));
        thread::scope(|scope| {
            for slot in slots.into_values() {
                if slot.current.try_lock().is_ok_and(|c| c.is_none()) {
                    // A worker that has not started yet observes the host quit flag.
                    continue;
                }
                let worker = slot.clone();
                if thread::Builder::new()
                    .name("native module stop".into())
                    .spawn_scoped(scope, move || worker.stop())
                    .is_err()
                {
                    slot.stop();
                }
            }
        });
    }
}

impl ModuleHost {
    /// Start on a worker. Calling this for an already running installation
    /// returns the same connection after checking its approval again.
    pub fn start_native(
        self: &Arc<Self>,
        id: ModuleId,
    ) -> Receiver<Result<Arc<NativeModule>, String>> {
        let (send, result) = mpsc::channel();
        let slot = lock(&self.native.0).entry(id.clone()).or_default().clone();
        let stop = lock(&slot.stop).clone();
        let host = self.clone();
        let failure = send.clone();
        if thread::Builder::new()
            .name("native module launch".into())
            .spawn(move || {
                let outcome = host.launch_native(&id, &slot, &stop);
                let _ = send.send(outcome);
            })
            .is_err()
        {
            let _ = failure.send(Err("Could not start a worker for this module.".into()));
        }
        result
    }

    /// Call on a worker before replacing or removing the installation.
    pub fn stop_native(&self, id: &ModuleId) {
        let slot = lock(&self.native.0).get(id).cloned();
        if let Some(slot) = slot {
            slot.stop();
        }
    }

    fn launch_native(
        &self,
        id: &ModuleId,
        slot: &Slot,
        stop: &CancelToken,
    ) -> Result<Arc<NativeModule>, String> {
        let mut current = lock(&slot.current);
        if stop.is_cancelled() || self.is_shut_down() {
            return Err("Module startup cancelled.".into());
        }
        let package = self.package_for_launch(id).map_err(|err| err.to_string())?;
        if let Some(module) = current.as_ref() {
            if !module.peer().is_closed() {
                if module.package() == &package {
                    return Ok(module.clone());
                }
                return Err(
                    "The package changed. Stop the old module before starting this version.".into(),
                );
            }
            module.child.stop();
            *current = None;
        }
        let module = Arc::new(self.negotiate_native(package, stop)?);
        if self.is_shut_down() || stop.is_cancelled() || module.peer().is_closed() {
            module.child.stop();
            return Err("Module stopped during startup.".into());
        }
        // A manual update or revocation could have occurred while init waited.
        if self.package_for_launch(id).as_ref().ok() != Some(module.package()) {
            module.stop();
            return Err(
                "The package or its approval changed during startup. Review it again.".into(),
            );
        }
        *current = Some(module.clone());
        Ok(module)
    }

    fn negotiate_native(
        &self,
        package: Package,
        stop: &CancelToken,
    ) -> Result<NativeModule, String> {
        let started = Instant::now();
        let remaining = || STARTUP.saturating_sub(started.elapsed());
        let context = Arc::new(OnceLock::<ModuleContext>::new());
        let services = context.clone();
        let child = NativeChild::spawn(&package, move |peer, method, params, cancel| {
            let context = services
                .get()
                .ok_or_else(|| RpcError::new(-32005, "Module has not negotiated access"))?;
            dispatch(context, peer, method, params, cancel)
        })?;
        let peer = &child.peer;
        let offer = Offer::default();
        let reply = peer
            .call("module.hello", json!(offer), stop, remaining())
            .map_err(|err| startup_error("module.hello", &err))?;
        let live: Hello = serde_json::from_value(reply).map_err(|_| {
            "The module returned an invalid startup declaration. Check module.json.".to_owned()
        })?;
        let selected = offer
            .verify(&package.hello, &live)
            .map_err(|err| err.to_string())?;
        let ctx = self
            .external_host_context(&package, peer.disconnected())
            .map_err(|err| err.to_string())?;
        let init = Init {
            selected: selected.clone(),
            host: ctx.host().clone(),
        };
        let _ = context.set(ctx.base.clone());
        let registration = peer
            .call("module.init", json!(init), stop, remaining())
            .map_err(|err| startup_error("module.init", &err))?;
        if !registration.is_object() {
            return Err(
                "Invalid module.init result. Check the module's contribution descriptors.".into(),
            );
        }
        Ok(NativeModule {
            child,
            package,
            selected,
            context: ctx,
            registration,
        })
    }
}

fn startup_error(method: &str, err: &RpcError) -> String {
    format!("{method} failed. {err}. Check that the executable speaks the Bruk module protocol.")
}

const PICKED: &str = "host.secrets.get_picked";

impl NativeModule {
    /// Attach a host-selected credential context to an outgoing operation.
    /// Keep the returned lease alive only for that call (or open session).
    /// The guest cannot turn a project id in a service request into access.
    pub fn bind_context(
        &self,
        ctx: &ModuleContext,
        params: &mut Value,
        cancel: &CancelToken,
    ) -> Result<factory_module_protocol::Callback, RpcError> {
        if ctx.module_id() != self.package().id() {
            return Err(RpcError::invalid());
        }
        let args = params.as_object_mut().ok_or_else(RpcError::invalid)?;
        let ctx = ctx.clone();
        let lease = self
            .peer()
            .callbacks()
            .register(PICKED, cancel, move |params| {
                services::dispatch(&ctx, PICKED, params)
            })?;
        args.insert("pick_context".into(), json!(lease.id()));
        Ok(lease)
    }
}

fn dispatch(
    context: &ModuleContext,
    peer: &Peer,
    method: &str,
    mut params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcError> {
    if cancel.is_cancelled() {
        return Err(RpcError::cancelled());
    }
    if peer.is_closed() {
        return Err(RpcError::disconnected());
    }
    if method.starts_with("host.http.") {
        return http::dispatch(context, peer, method, params, cancel);
    }
    if method == PICKED
        && let Some(handle) = params.as_object_mut().and_then(|p| p.remove("context"))
    {
        return peer
            .callbacks()
            .dispatch(PICKED, json!({"handle":handle,"value":params}));
    }
    if method.starts_with("callback.") {
        return peer.callbacks().dispatch(method, params);
    }
    services::dispatch(context, method, params)
}

#[cfg(test)]
#[test]
fn the_connection_only_resolves_project_selections_for_a_live_host_call() {
    use crate::{ModuleHostConfig, PickedSecrets};
    use factory_module_api::services::SettingsScope;
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Picks(AtomicUsize);
    impl PickedSecrets for Picks {
        fn resolve(&self, _: &str) -> Result<Option<secrecy::SecretString>, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Some("test-value".into()))
        }
    }
    let picks = Arc::new(Picks::default());
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path()).with_picked_secrets(picks.clone()),
        vec![],
    ));
    let cancel = CancelToken::new();
    let example = host
        .install_package(
            std::path::Path::new("../../protocol/1.0/examples/acme.notes"),
            &cancel,
        )
        .unwrap();
    let file = example.directory.join("module.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    saved["manifest"]["capabilities"] = json!([{"kind":"secrets"}]);
    fs::write(&file, saved.to_string()).unwrap();
    let id = example.id();
    host.rescan_native(|| {});
    host.approve_package(&host.review_package(id).unwrap())
        .unwrap();
    let native = host
        .start_native(id.clone())
        .recv_timeout(Duration::from_secs(6))
        .unwrap()
        .unwrap();
    host.set_picked_secret(
        id,
        SettingsScope::Project(13),
        "test/key",
        Some("credential"),
    )
    .unwrap();
    let scoped = native.context.for_project(Some(13));
    let mut params = json!({});
    let lease = native.bind_context(&scoped, &mut params, &cancel).unwrap();
    let read = |args| {
        dispatch(
            native.context(),
            native.peer(),
            PICKED,
            args,
            &CancelToken::new(),
        )
    };
    assert!(read(json!({"reference":"credential"})).is_err());
    assert!(read(json!({"reference":"credential","project_id":13})).is_err());
    let request = json!({"reference":"credential","context":params["pick_context"]});
    assert_eq!(read(request.clone()).unwrap(), "test-value");
    drop(lease);
    assert!(read(request.clone()).is_err());
    let lease = native.bind_context(&scoped, &mut params, &cancel).unwrap();
    assert!(read(request).is_err());
    cancel.cancel();
    assert!(read(json!({"reference":"credential","context":lease.id()})).is_err());
    assert_eq!(picks.0.load(Ordering::Relaxed), 1);
    host.shutdown();
}
