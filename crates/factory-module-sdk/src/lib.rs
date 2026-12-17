//! Serve a Bruk [module](api::Module) in its own executable. The SDK and the
//! module use the same [API](api). Reserve stdin and stdout for the protocol.

mod handlers;
mod http;
mod process;
mod services;

use std::{
    collections::HashSet,
    io::{self, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, RwLock},
    time::Duration,
};

pub use factory_module_api as api;
pub use factory_module_protocol::RpcError;

use api::{
    ApiVersion, CancelToken, HostServices, Module, ModuleContext, ModuleError, ModuleManifest,
};
use factory_module_protocol::{Hello, Init, Offer, PROTOCOL, Peer};
use handlers::Handlers;
use serde_json::Value;

/// Run one module on stdin and stdout until shutdown or connection loss.
/// A successful shutdown returns `Ok(())`. Use this directly in `main` and
/// send any diagnostics to stderr.
pub fn run(module: impl Module + 'static) -> Result<(), RpcError> {
    run_with_features(module, &[], &[])
}

/// Like [run], with the supported and required protocol features listed in
/// module.json. Include every required feature in both lists.
pub fn run_with_features(
    module: impl Module + 'static,
    features: &[&str],
    required_features: &[&str],
) -> Result<(), RpcError> {
    Session::new(module, features, required_features).serve(io::stdin(), io::stdout())
}

struct Session {
    module: Box<dyn Module>,
    phase: RwLock<Phase>,
    stopping: CancelToken,
}

enum Phase {
    AwaitHello {
        features: Vec<String>,
        required_features: Vec<String>,
    },
    AwaitInit {
        manifest: Box<ModuleManifest>,
        host_api: ApiVersion,
        selected: Offer,
    },
    Initializing,
    Ready(Box<(ModuleContext, Handlers)>),
    Closed(Result<(), RpcError>),
}

type Reply = Result<Value, RpcError>;

impl Session {
    fn new(module: impl Module + 'static, features: &[&str], required: &[&str]) -> Self {
        Self {
            module: Box::new(module),
            phase: RwLock::new(Phase::AwaitHello {
                features: features.iter().map(|s| s.to_string()).collect(),
                required_features: required.iter().map(|s| s.to_string()).collect(),
            }),
            stopping: CancelToken::new(),
        }
    }

    fn serve(
        self,
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
    ) -> Result<(), RpcError> {
        let session = Arc::new(self);
        // A module can retain host services backed by a clone of this peer.
        // Keep ownership with the executable, outside that reference chain.
        let weak = Arc::downgrade(&session);
        let peer = Peer::start(input, output, move |peer, method, params, cancel| {
            let session = weak.upgrade().ok_or_else(RpcError::disconnected)?;
            session.dispatch(peer, method, params, cancel)
        });
        peer.disconnected().wait_timeout(Duration::MAX);
        session.close(
            &mut session.phase.write().unwrap(),
            Err(RpcError::disconnected()),
        )
    }

    fn dispatch(&self, peer: &Peer, method: &str, params: Value, cancel: &CancelToken) -> Reply {
        // Downloads can call back during init, when the phase is write-locked.
        if method.starts_with("callback.") {
            return peer.callbacks().dispatch(method, params);
        }
        match method {
            "module.hello" | "module.init" => {
                let mut phase = self.phase.try_write().map_err(|_| RpcError::invalid())?;
                if matches!(*phase, Phase::Ready(_) | Phase::Closed(_)) {
                    return Err(RpcError::invalid());
                }
                let reply = guarded(|| self.start(peer, &mut phase, method, params, cancel));
                if let Err(error) = &reply {
                    let _ = self.close(&mut phase, Err(error.clone()));
                    peer.close_after_replies();
                }
                reply
            }
            "module.shutdown" => {
                // Wake long calls before waiting for their read guards.
                self.stopping.cancel();
                let result = self.close(&mut self.phase.write().unwrap(), Ok(()));
                peer.close_after_replies();
                result.map(|()| Value::Null)
            }
            _ => {
                let token = cancel.clone();
                let _registration = self.stopping.on_cancel(move || token.cancel());
                if cancel.is_cancelled() {
                    return Err(RpcError::cancelled());
                }
                let phase = self.phase.try_read().map_err(|_| RpcError::invalid())?;
                let Phase::Ready(active) = &*phase else {
                    return Err(RpcError::invalid());
                };
                let (ctx, handlers) = active.as_ref();
                // Validate the original parameters before extracting pick_context.
                if matches!(method, "step.verify" | "issues.verify") {
                    return handlers.verify(method, &params, cancel);
                }
                if method.starts_with("secret.")
                    || method.starts_with("artifact.")
                    || method == "settings.invoke_private_action"
                {
                    // Provider operations and private submissions never borrow a project picker context.
                    return handlers.dispatch(ctx, peer, method, params, cancel);
                }
                let mut params = params;
                let account = if let Some(id) = params.get("account_id") {
                    if !method.starts_with("agent.")
                        || matches!(
                            method,
                            "agent.install_or_update"
                                | "agent.pin_version"
                                | "agent.rollback_version"
                        )
                        || params.get("pick_context").is_none()
                    {
                        return Err(RpcError::invalid());
                    }
                    let provider = factory_module_api::AgentProviderId::new(
                        params["id"].as_str().ok_or_else(RpcError::invalid)?,
                    )
                    .map_err(|_| RpcError::invalid())?;
                    Some(
                        factory_module_api::agent::AccountRef::new(
                            &provider,
                            id.as_str().ok_or_else(RpcError::invalid)?,
                        )
                        .map_err(|_| RpcError::invalid())?,
                    )
                } else {
                    None
                };
                let scoped;
                let ctx = if let Some(handle) = params
                    .as_object_mut()
                    .and_then(|p| p.remove("pick_context"))
                {
                    let id = handle
                        .as_u64()
                        .filter(|id| (1..=factory_module_protocol::MAX_ID).contains(id))
                        .ok_or_else(RpcError::invalid)?;
                    let services = services::install_scoped(
                        peer,
                        ctx.services().clone(),
                        Some(id),
                        account.is_some(),
                    );
                    let base =
                        ModuleContext::new(ctx.module_id().clone(), ctx.host().clone(), services);
                    scoped = if let Some(account) = account {
                        base.with_account(
                            account,
                            params["automatic"]
                                .as_bool()
                                .ok_or_else(RpcError::invalid)?,
                        )
                    } else {
                        base
                    };
                    &scoped
                } else {
                    ctx
                };
                handlers.dispatch(ctx, peer, method, params, cancel)
            }
        }
    }

    fn start(
        &self,
        peer: &Peer,
        phase: &mut Phase,
        method: &str,
        params: Value,
        cancel: &CancelToken,
    ) -> Reply {
        match (method, &mut *phase) {
            (
                "module.hello",
                Phase::AwaitHello {
                    features,
                    required_features,
                },
            ) => {
                let offer: Offer =
                    serde_json::from_value(params).map_err(|_| RpcError::invalid())?;
                for list in [&offer.features, features, required_features] {
                    let mut seen = HashSet::new();
                    if list.iter().any(|f| f.trim().is_empty() || !seen.insert(f)) {
                        return Err(RpcError::invalid());
                    }
                }
                let hello = Hello {
                    protocol: PROTOCOL,
                    manifest: self.module.manifest(),
                    features: std::mem::take(features),
                    required_features: std::mem::take(required_features),
                };
                hello
                    .manifest
                    .validate()
                    .map_err(|e| RpcError::typed(&ModuleError::from(e)))?;
                let selected = offer
                    .negotiate(&hello)
                    .map_err(|e| RpcError::new(-32602, e.to_string()))?;
                let reply = serde_json::to_value(&hello).map_err(|_| RpcError::protocol())?;
                *phase = Phase::AwaitInit {
                    manifest: Box::new(hello.manifest),
                    host_api: offer.api_version,
                    selected,
                };
                Ok(reply)
            }
            (
                "module.init",
                Phase::AwaitInit {
                    manifest,
                    host_api,
                    selected,
                },
            ) => {
                let init: Init = serde_json::from_value(params).map_err(|_| RpcError::invalid())?;
                if init.selected != *selected || init.host.api_version != *host_api {
                    return Err(RpcError::invalid());
                }
                if cancel.is_cancelled() {
                    return Err(RpcError::cancelled());
                }
                let manifest = manifest.clone();
                let services = services::install(peer, HostServices::unavailable(), None)
                    .with_http(Arc::new(http::Http(peer.clone())))
                    .with_process(Arc::new(process::Process(peer.clone())));
                let ctx = ModuleContext::new(manifest.id.clone(), init.host, services);
                *phase = Phase::Initializing;
                self.module.init(&ctx).map_err(|e| RpcError::typed(&e))?;
                let (handlers, registration) = Handlers::collect(&*self.module, &init.selected)?;
                registration.check(&manifest, &init.selected)?;
                let reply = serde_json::to_value(registration).map_err(|_| RpcError::protocol())?;
                if cancel.is_cancelled() {
                    return Err(RpcError::cancelled());
                }
                *phase = Phase::Ready(Box::new((ctx, handlers)));
                Ok(reply)
            }
            _ => Err(RpcError::invalid()),
        }
    }

    // The process owner also reaches this path on EOF, including during
    // startup. Pair even a partially completed init with exactly one shutdown.
    fn close(&self, phase: &mut Phase, mut result: Result<(), RpcError>) -> Result<(), RpcError> {
        if let Phase::Closed(outcome) = phase {
            return outcome.clone();
        }
        if matches!(phase, Phase::Initializing | Phase::Ready(_)) {
            *phase = Phase::Initializing;
            let shutdown = guarded(|| self.module.shutdown().map_err(|e| RpcError::typed(&e)));
            result = result.and(shutdown);
        }
        *phase = Phase::Closed(result.clone());
        result
    }
}

fn guarded<T>(op: impl FnOnce() -> Result<T, RpcError>) -> Result<T, RpcError> {
    catch_unwind(AssertUnwindSafe(op))
        .unwrap_or_else(|_| Err(RpcError::new(-32603, "Module lifecycle failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Refuses {
        fail_init: bool,
        stops: Arc<AtomicUsize>,
    }

    impl Module for Refuses {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(api::ModuleId::from_static("test.refuses"), "Test", "1")
        }
        fn init(&self, _: &ModuleContext) -> Result<(), ModuleError> {
            if self.fail_init {
                Err(ModuleError::other("init"))
            } else {
                Ok(())
            }
        }
        fn shutdown(&self) -> Result<(), ModuleError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Err(ModuleError::other("shutdown"))
        }
    }

    #[test]
    fn a_failed_lifecycle_call_preserves_its_error_and_never_repeats_shutdown() {
        for fail_init in [true, false] {
            let stops = Arc::new(AtomicUsize::new(0));
            let session = Session::new(
                Refuses {
                    fail_init,
                    stops: stops.clone(),
                },
                &[],
                &[],
            );
            let mut phase = session.phase.write().unwrap();
            let cancel = CancelToken::new();
            let peer = Peer::start(io::empty(), io::sink(), |_, _, _, _| {
                Err(RpcError::unknown())
            });
            let offer = Offer::default();
            let hello: Hello = serde_json::from_value(
                session
                    .start(&peer, &mut phase, "module.hello", json!(offer), &cancel)
                    .unwrap(),
            )
            .unwrap();
            let init = Init {
                selected: offer.negotiate(&hello).unwrap(),
                host: api::HostInfo::new("1"),
            };
            let result = session
                .start(&peer, &mut phase, "module.init", json!(init), &cancel)
                .map(|_| ());
            let error = session.close(&mut phase, result).unwrap_err();
            assert_eq!(
                error.decode::<ModuleError>(),
                Some(ModuleError::other(if fail_init {
                    "init"
                } else {
                    "shutdown"
                }))
            );
            assert_eq!(session.close(&mut phase, Ok(())), Err(error));
            assert_eq!(stops.load(Ordering::SeqCst), 1);
        }
    }
}
