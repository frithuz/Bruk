//! Refreshing the registry in the background.

use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

use factory_module_api::{CancelToken, ModuleContext};

use super::{Freshness, RegistryClient};

/// Keeps a [`RegistryClient`]'s copy fresh on a thread of its own: it fetches the registry as
/// soon as it starts (start it from [`Module::init`], at launch), then whenever the copy is
/// older than the client's refresh interval, and sooner (after the retry interval) when a fetch
/// fails. Stops when [`RegistryRefresher::stop`] is called or it is dropped.
///
/// [`Module::init`]: factory_module_api::Module::init
pub struct RegistryRefresher {
    cancel: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl RegistryRefresher {
    pub fn start(client: Arc<RegistryClient>, ctx: ModuleContext) -> Self {
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let thread = thread::Builder::new()
            .name("acp-registry-refresh".to_owned())
            .spawn(move || {
                while !token.is_cancelled() {
                    let fetched = client.get(&ctx, Freshness::Recent, &token);
                    let wait = match fetched {
                        Ok(snapshot) if snapshot.fetch_error.is_none() => client.refresh_interval(),
                        _ => client.retry_interval(),
                    };
                    if token.wait_timeout(wait) {
                        break;
                    }
                }
            });
        // Without the thread, the client still fetches when asked for a copy.
        Self {
            cancel,
            thread: thread.ok(),
        }
    }

    /// Stops refreshing, cancelling a fetch under way, and waits for the thread to end.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for RegistryRefresher {
    fn drop(&mut self) {
        self.shutdown();
    }
}
