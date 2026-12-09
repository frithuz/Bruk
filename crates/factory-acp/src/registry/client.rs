//! Fetching the registry, with a copy in memory and one in the module's cache folder.

use std::{
    fs, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken, ModuleContext,
    services::{HttpError, HttpRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{REGISTRY_URL, Registry, RegistryError};
use crate::fsutil::{lock, unix_now, write_atomically};

/// How long a fetched copy is used before [`Freshness::Recent`] fetches the registry again.
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How long after a failed fetch [`Freshness::Recent`] makes do with the last copy.
pub const DEFAULT_RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The last copy's file name, in the module's cache folder.
pub const CACHE_FILE: &str = "acp-registry.json";

/// The registry is about 75 KB; anything far bigger isn't it.
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;
const FETCH_TIMEOUT_SECS: u64 = 30;
const LOG_TARGET: &str = "registry";

/// How fresh a copy [`RegistryClient::get`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Freshness {
    /// A copy fetched within the refresh interval, or a new one. For a while after a failed
    /// fetch (the retry interval), the last copy without trying again.
    Recent,
    /// A copy fetched now, as before an install or when checking for an update.
    Latest,
}

/// A copy of the registry.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RegistrySnapshot {
    pub registry: Arc<Registry>,
    /// When this copy was fetched, in seconds since the Unix epoch. It can be from an earlier
    /// run of Bruk.
    pub fetched_at_unix: u64,
    /// Set when the registry couldn't be fetched just now and this is the last copy instead.
    pub fetch_error: Option<String>,
}

#[derive(Clone)]
struct Held {
    registry: Arc<Registry>,
    fetched_at_unix: u64,
    /// When this run of Bruk fetched it; `None` for a copy read from the cache folder.
    fetched: Option<Instant>,
}

impl Held {
    fn snapshot(&self, fetch_error: Option<String>) -> RegistrySnapshot {
        RegistrySnapshot {
            registry: self.registry.clone(),
            fetched_at_unix: self.fetched_at_unix,
            fetch_error,
        }
    }
}

#[derive(Default)]
struct State {
    held: Option<Held>,
    /// When the last fetch failed, and why.
    failure: Option<(Instant, RegistryError)>,
}

/// What the cache folder keeps: the document as it came, so fields this crate doesn't know
/// survive.
#[derive(Serialize, Deserialize)]
struct CachedCopy {
    url: String,
    fetched_at_unix: u64,
    registry: Value,
}

/// Fetches the ACP Registry for a module and keeps the last copy.
///
/// Every fetch goes through the module's [`HttpService`], so the module needs
/// [`Capability::Network`] for [`REGISTRY_HOST`](super::REGISTRY_HOST), and
/// [`Capability::Storage`] to keep the copy in its cache folder for offline use. Without
/// storage the copy is only kept in memory.
///
/// Calls can come from several threads. Only one fetch runs at a time; callers that arrive
/// meanwhile get its answer.
///
/// [`HttpService`]: factory_module_api::services::HttpService
/// [`Capability::Network`]: factory_module_api::Capability::Network
/// [`Capability::Storage`]: factory_module_api::Capability::Storage
pub struct RegistryClient {
    url: String,
    source_name: &'static str,
    parse: fn(Value) -> Result<Registry, RegistryError>,
    refresh_interval: Duration,
    retry_interval: Duration,
    state: Mutex<State>,
    fetching: Mutex<()>,
}

impl RegistryClient {
    /// A client for the live registry at [`REGISTRY_URL`].
    pub fn new() -> Self {
        Self::with_url(REGISTRY_URL)
    }

    /// A client for a registry somewhere else (a mirror, or a test fixture).
    pub fn with_url(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            source_name: "the ACP Registry",
            parse: Registry::from_value,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            retry_interval: DEFAULT_RETRY_INTERVAL,
            state: Mutex::default(),
            fetching: Mutex::default(),
        }
    }

    /// Reads an upstream release manifest through the same fetch, cache and refresh path.
    #[must_use]
    pub fn with_manifest_format(
        mut self,
        source_name: &'static str,
        parse: fn(Value) -> Result<Registry, RegistryError>,
    ) -> Self {
        self.source_name = source_name;
        self.parse = parse;
        self
    }

    pub fn source_name(&self) -> &'static str {
        self.source_name
    }

    #[must_use]
    pub fn with_refresh_interval(mut self, interval: Duration) -> Self {
        self.refresh_interval = interval;
        self
    }

    #[must_use]
    pub fn with_retry_interval(mut self, interval: Duration) -> Self {
        self.retry_interval = interval;
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn refresh_interval(&self) -> Duration {
        self.refresh_interval
    }

    pub fn retry_interval(&self) -> Duration {
        self.retry_interval
    }

    /// The registry, as fresh as `freshness` asks. When it can't be fetched, the last copy (in
    /// memory, or from the cache folder) with [`RegistrySnapshot::fetch_error`] set; an error
    /// only when there's no copy at all.
    pub fn get(
        &self,
        ctx: &ModuleContext,
        freshness: Freshness,
        cancel: &CancelToken,
    ) -> Result<RegistrySnapshot, RegistryError> {
        let asked = Instant::now();
        if freshness == Freshness::Recent
            && let Some(snapshot) = self.recent()
        {
            return Ok(snapshot);
        }

        let _fetching = lock(&self.fetching);
        // Another caller may have fetched, or failed to, while this one waited.
        let waiting_out_failure = {
            let state = lock(&self.state);
            if let Some(held) = &state.held
                && let Some(fetched) = held.fetched
            {
                let fresh_enough = match freshness {
                    Freshness::Recent => fetched.elapsed() < self.refresh_interval,
                    Freshness::Latest => fetched >= asked,
                };
                if fresh_enough {
                    return Ok(held.snapshot(None));
                }
            }
            match (&state.failure, freshness) {
                (Some((failed, err)), Freshness::Recent)
                    if failed.elapsed() < self.retry_interval =>
                {
                    Some(err.clone())
                }
                _ => None,
            }
        };
        if let Some(err) = waiting_out_failure {
            return self.last_copy(ctx, err);
        }

        match self.fetch(ctx, cancel) {
            Ok(held) => {
                let snapshot = held.snapshot(None);
                let mut state = lock(&self.state);
                state.held = Some(held);
                state.failure = None;
                Ok(snapshot)
            }
            Err(RegistryError::Cancelled) => Err(RegistryError::Cancelled),
            Err(err) => {
                ctx.log().warn(LOG_TARGET, &err.to_string());
                lock(&self.state).failure = Some((Instant::now(), err.clone()));
                self.last_copy(ctx, err)
            }
        }
    }

    /// The last copy, from memory or the cache folder, without going to the network.
    pub fn cached(&self, ctx: &ModuleContext) -> Option<RegistrySnapshot> {
        self.held_or_saved(ctx).map(|held| held.snapshot(None))
    }

    fn recent(&self) -> Option<RegistrySnapshot> {
        let state = lock(&self.state);
        let held = state.held.as_ref()?;
        let fetched = held.fetched?;
        (fetched.elapsed() < self.refresh_interval).then(|| held.snapshot(None))
    }

    fn last_copy(
        &self,
        ctx: &ModuleContext,
        err: RegistryError,
    ) -> Result<RegistrySnapshot, RegistryError> {
        match self.held_or_saved(ctx) {
            Some(held) => Ok(held.snapshot(Some(err.to_string()))),
            None => Err(err),
        }
    }

    fn held_or_saved(&self, ctx: &ModuleContext) -> Option<Held> {
        if let Some(held) = lock(&self.state).held.clone() {
            return Some(held);
        }
        let saved = self.read_copy(ctx)?;
        let mut state = lock(&self.state);
        // A fetch may have finished meanwhile; it wins.
        Some(state.held.get_or_insert(saved).clone())
    }

    fn fetch(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Result<Held, RegistryError> {
        let request = HttpRequest::get(&self.url)
            .with_header("Accept", "application/json")
            .with_max_bytes(MAX_DOCUMENT_BYTES)
            .with_timeout_secs(FETCH_TIMEOUT_SECS);
        let response = ctx
            .http()
            .get(request, cancel)
            .and_then(|response| response.error_for_status())
            .map_err(|err| match err {
                HttpError::Cancelled => RegistryError::Cancelled,
                other => RegistryError::Unavailable {
                    message: other.to_string(),
                },
            })?;
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|err| RegistryError::Invalid {
                message: err.to_string(),
            })?;
        let registry = (self.parse)(value.clone())?;
        let fetched_at_unix = unix_now();
        ctx.log().debug(
            LOG_TARGET,
            &format!(
                "fetched {} ({} agents)",
                self.source_name,
                registry.agents.len()
            ),
        );
        self.save_copy(ctx, value, fetched_at_unix);
        Ok(Held {
            registry: Arc::new(registry),
            fetched_at_unix,
            fetched: Some(Instant::now()),
        })
    }

    fn save_copy(&self, ctx: &ModuleContext, registry: Value, fetched_at_unix: u64) {
        let copy = CachedCopy {
            url: self.url.clone(),
            fetched_at_unix,
            registry,
        };
        let result = ctx
            .storage()
            .cache_dir()
            .map_err(|err| err.to_string())
            .and_then(|dir| {
                let bytes = serde_json::to_vec(&copy).map_err(|err| err.to_string())?;
                write_atomically(&dir.join(CACHE_FILE), &bytes).map_err(|err| err.to_string())
            });
        if let Err(message) = result {
            ctx.log().warn(
                LOG_TARGET,
                &format!("couldn't keep a copy of the ACP Registry: {message}"),
            );
        }
    }

    fn read_copy(&self, ctx: &ModuleContext) -> Option<Held> {
        let path = ctx.storage().cache_dir().ok()?.join(CACHE_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
            Err(err) => {
                ctx.log().warn(
                    LOG_TARGET,
                    &format!("couldn't read the saved ACP Registry: {err}"),
                );
                return None;
            }
        };
        let copy = match serde_json::from_slice::<CachedCopy>(&bytes) {
            Ok(copy) if copy.url == self.url => copy,
            Ok(_) => return None,
            Err(err) => {
                ctx.log().warn(
                    LOG_TARGET,
                    &format!("ignoring the unreadable saved ACP Registry: {err}"),
                );
                return None;
            }
        };
        let registry = (self.parse)(copy.registry).ok()?;
        Some(Held {
            registry: Arc::new(registry),
            fetched_at_unix: copy.fetched_at_unix,
            fetched: None,
        })
    }
}

impl Default for RegistryClient {
    fn default() -> Self {
        Self::new()
    }
}
