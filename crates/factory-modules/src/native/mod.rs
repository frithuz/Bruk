//! An approved module gets one process in this host. Its live declaration must
//! match what the user reviewed before it can call even one host service.

mod child;
mod http;
mod process;
mod proxy;
mod registry;
mod services;
mod sessions;
pub use proxy::RemoteModuleProxy;
pub(crate) use registry::Registry;
pub use registry::{PackageStatus, RestartStatus};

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
    fn slot(&self, id: &ModuleId) -> (Arc<Slot>, CancelToken) {
        let slot = lock(&self.0).entry(id.clone()).or_default().clone();
        let stop = lock(&slot.stop).clone();
        (slot, stop)
    }

    fn stop(&self, id: &ModuleId) {
        let slot = lock(&self.0).get(id).cloned();
        if let Some(slot) = slot {
            slot.stop();
        }
    }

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
        let (slot, stop) = self.native.slot(&id);
        let host = self.clone();
        let failure = send.clone();
        if thread::Builder::new()
            .name("native module launch".into())
            .spawn(move || {
                let outcome = host.launch_native(&id, &slot, &stop, None);
                let _ = send.send(outcome);
            })
            .is_err()
        {
            let _ = failure.send(Err("Could not start a worker for this module.".into()));
        }
        result
    }

    fn launch_native(
        &self,
        id: &ModuleId,
        slot: &Slot,
        stop: &CancelToken,
        revision: Option<u64>,
    ) -> Result<Arc<NativeModule>, String> {
        let mut current = lock(&slot.current);
        if stop.is_cancelled() || self.native_stopping() {
            return Err("Module startup cancelled.".into());
        }
        let package = self.package_for_launch(id).map_err(|err| err.to_string())?;
        if !self.registry.accepts(&package, revision) {
            return Err("The module changed or is awaiting a restart.".into());
        }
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
        if self.native_stopping() || stop.is_cancelled() || module.peer().is_closed() {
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
        let context = Arc::new(OnceLock::<crate::host::HostContext>::new());
        let processes = Arc::new(process::Processes::default());
        let cleanup = processes.clone();
        let services = context.clone();
        let child = NativeChild::spawn(&package, move |peer, method, params, cancel| {
            let context = services
                .get()
                .ok_or_else(|| RpcError::new(-32005, "Module has not negotiated access"))?;
            if method.starts_with("host.process.") {
                if peer.is_closed() {
                    return Err(RpcError::disconnected());
                }
                if let Err(e) = context.check_process_access() {
                    processes.shutdown();
                    return Err(RpcError::typed(&e));
                }
                return processes.dispatch(
                    context,
                    &context.environments,
                    peer,
                    method,
                    params,
                    cancel,
                );
            }
            dispatch(context, peer, method, params, cancel)
        })?;
        let peer = &child.peer;
        peer.disconnected()
            .on_cancel(move || cleanup.shutdown())
            .keep();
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
        let _ = context.set(ctx.clone());
        let registration = peer
            .call("module.init", json!(init), stop, remaining())
            .map_err(|err| startup_error("module.init", &err))?;
        if !registration.is_object() {
            return Err(
                "Invalid module.init result. Check the module's contribution descriptors.".into(),
            );
        }
        peer.monitor_timeouts();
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
        if let Some(account) = ctx.account() {
            args.insert("account_id".into(), json!(account.id()));
            args.insert("automatic".into(), json!(ctx.automatic()));
        }
        let ctx = ctx.clone();
        let lease = self
            .peer()
            .callbacks()
            .register(PICKED, cancel, move |mut value| {
                let method = value["method"]
                    .as_str()
                    .ok_or_else(RpcError::invalid)?
                    .to_owned();
                if method != PICKED && (ctx.account().is_none() || !account_service(&method)) {
                    return Err(RpcError::invalid());
                }
                services::dispatch(&ctx, &method, value["params"].take())
            })?;
        args.insert("pick_context".into(), json!(lease.id()));
        Ok(lease)
    }
}

fn account_service(method: &str) -> bool {
    matches!(
        method,
        "host.settings.load"
            | "host.settings.save"
            | "host.secrets.get"
            | "host.secrets.set"
            | "host.secrets.delete"
    )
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
    if (method == PICKED || account_service(method))
        && let Some(handle) = params.as_object_mut().and_then(|p| p.remove("context"))
    {
        return peer.callbacks().dispatch(
            PICKED,
            json!({"handle":handle,"value":{"method":method,"params":params}}),
        );
    }
    if method.starts_with("session.") {
        return sessions::dispatch(peer, method, params);
    }
    if method == "callback.artifact_read" && params.as_object().is_none_or(|args| args.len() != 2) {
        return Err(RpcError::invalid());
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

#[cfg(all(test, unix))]
#[test]
fn session_environment_access_is_scoped_to_a_connection_module_and_lease() {
    use crate::{ModuleHostConfig, SessionEnvironment};
    use factory_module_api::{
        Capability,
        services::{ProcessEnvMode, ProcessSpec, SessionEnvToken},
    };
    use std::{fs, io};
    let (read, write) = io::pipe().unwrap();
    let peer = Peer::start(read, write, |_, _, _, _| Err(RpcError::unknown()));
    for raw in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let host = ModuleHost::start(ModuleHostConfig::new(temp.path()), vec![]);
        let example = host
            .install_package(
                std::path::Path::new("../../protocol/1.0/examples/acme.notes"),
                &CancelToken::new(),
            )
            .unwrap();
        let file = example.directory.join("module.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let mut caps = vec![Capability::process()];
        if raw {
            caps.push(Capability::AgentEnvironment);
        }
        saved["manifest"]["capabilities"] = json!(caps);
        fs::write(file, saved.to_string()).unwrap();
        let review = host.review_package(example.id()).unwrap();
        host.approve_package(&review).unwrap();
        let connect = || {
            host.external_host_context(&review.package, CancelToken::new())
                .unwrap()
        };
        let ctx = connect();
        let environment = SessionEnvironment::new()
            .with_plain_var("REGION", "eu")
            .with_plain_var("OP_TOKEN", "internal")
            .with_secret("GH_TOKEN", "internal")
            .with_secret("APP_KEY", "fake")
            .with_secret("EXCLUDED", "hidden")
            .with_stripped("EXCLUDED");
        let lease = ctx.environments.register(example.id(), environment.clone());
        let foreign = ctx
            .environments
            .register(&ModuleId::from_static("other.module"), environment);
        let token = lease.token().clone();
        let plain = "host.environment.project_plain_vars";
        let read = |ctx: &ModuleContext, method: &str, handle: &SessionEnvToken| {
            services::dispatch(ctx, method, json!({"token":handle}))
        };
        assert_eq!(read(&ctx, plain, &token).unwrap(), json!({"REGION":"eu"}));
        let secrets = read(&ctx, "host.environment.agent_env", &token);
        if raw {
            assert_eq!(secrets.unwrap(), json!({"REGION":"eu","APP_KEY":"fake"}));
        } else {
            assert!(secrets.is_err());
        }
        let children = process::Processes::default();
        let run = |ctx: &crate::host::HostContext, handle: &SessionEnvToken| {
            let mut spec=ProcessSpec::new("/bin/sh").with_args(["-c",r#"test "$REGION/$APP_KEY/$GH_TOKEN/$OP_TOKEN/$EXCLUDED" = "eu/fake///" && printf ok"#]);
            spec.env_mode = ProcessEnvMode::Session(handle.clone());
            children.dispatch(
                ctx,
                &ctx.environments,
                &peer,
                "host.process.run",
                json!({"spec":spec}),
                &CancelToken::new(),
            )
        };
        assert_eq!(run(&ctx, &token).unwrap()["stdout"], "ok");
        let reject = |ctx: &crate::host::HostContext, handle: &SessionEnvToken| {
            for error in [
                read(ctx, plain, handle).unwrap_err(),
                run(ctx, handle).unwrap_err(),
            ] {
                assert!(!format!("{error:?}").contains(handle.as_str()));
            }
        };
        reject(&connect(), &token);
        reject(&ctx, foreign.token());
        let (tx, rx) = mpsc::channel();
        let mut spec = ProcessSpec::new("/bin/cat");
        spec.env_mode = ProcessEnvMode::Session(token.clone());
        let child = ctx
            .process()
            .spawn_piped_with_exit(
                spec,
                &CancelToken::new(),
                Box::new(move |pid, _| {
                    let _ = tx.send(pid);
                }),
            )
            .unwrap();
        drop(lease);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            child.pid()
        );
        reject(&ctx, &token);
        host.shutdown();
    }
    peer.close();
}
