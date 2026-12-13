//! Async / off-UI-thread secret resolution, 4-level precedence, single-flight manager
//! coalescing, execution caches (`RunSecretsCache`, `ChatSecretsCache`), and workflow AST preflight.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use secrecy::SecretString;

use factory_types::{ProjectId, current_unix_seconds};

use super::{
    EnvScope, Exposure, ManagerId, SecretFailure, SecretId, SecretKind, SecretRecord, SecretSource,
    SecretState, SecretsSettings,
    handled::HandledSecrets,
    keychain_account_key,
    managers::{CancellationToken, ManagerRegistry},
    redactor::SecretRedactor,
    store::{SecretError, SecretStore},
};

/// Idle TTL for per-chat secret caching (§4: 10 minutes).
pub const CHAT_SECRETS_IDLE_TTL: Duration = Duration::from_secs(10 * 60);

/// Origin of a resolved environment value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueOrigin {
    Secret {
        secret_id: SecretId,
        is_app_scoped: bool,
    },
    PlainProjectVar,
}

/// One resolved environment value and where it came from.
#[derive(Debug, Clone)]
pub struct ResolvedValue {
    pub value: SecretString,
    pub origin: ValueOrigin,
}

/// Result of resolving secrets for an execution (workflow step, shell step, or chat turn).
#[derive(Debug, Clone, Default)]
pub struct ResolvedSecrets {
    /// Successfully resolved values: the project's plain variables and its "Agent and steps"
    /// secrets.
    pub values: BTreeMap<String, ResolvedValue>,
    /// Existing secret records that failed to read (fail-stop; never masked by `${VAR:-default}`).
    pub failures: BTreeMap<String, SecretFailure>,
    /// Variable names that MUST be removed from spawned child environments (`env_remove`):
    /// excluded app secrets, unshared app secrets, secrets saved as "MCP servers only" (no longer
    /// delivered), `Internal` secret names, and tool tokens no child should get (`GH_TOKEN`,
    /// `OP_SERVICE_ACCOUNT_TOKEN`, `OP_CONNECT_*`).
    pub strip_from_child_env: BTreeSet<String>,
    /// Names of the project's secrets saved as "MCP servers only", which Bruk no longer delivers
    /// (they're also in [`Self::strip_from_child_env`]).
    pub not_delivered: BTreeSet<String>,
    /// Keychain records whose SQLite state was `Ready` but `store.get()` returned `None`,
    /// signalling they should be transitioned to `NeedsValue`.
    pub needs_value_downgrades: Vec<SecretId>,
}

impl ResolvedSecrets {
    /// Every resolved secret value under its name (never plain vars or host env): what a
    /// redactor for this execution has to cover.
    pub fn secret_values(&self) -> impl Iterator<Item = (&str, &SecretString)> {
        self.values
            .iter()
            .filter(|(_, rv)| matches!(rv.origin, ValueOrigin::Secret { .. }))
            .map(|(name, rv)| (name.as_str(), &rv.value))
    }

    /// Builds a [`SecretRedactor`] containing every resolved secret value (never plain vars or host env).
    pub fn build_redactor(&self) -> SecretRedactor {
        SecretRedactor::from_secrets(self.secret_values())
    }

    /// Builds a redactor combining resolved Env secrets with extra Internal secrets.
    pub fn build_redactor_with_internals<'a>(
        &'a self,
        internals: impl IntoIterator<Item = &'a SecretString>,
    ) -> SecretRedactor {
        let internals = internals.into_iter().map(|secret| ("internal", secret));
        SecretRedactor::from_secrets(self.secret_values().chain(internals))
    }

    /// The environment the agent and workflow shell steps get: plain project variables and
    /// "Agent and steps" secrets. MCP servers' `${VAR}`s are filled in from it too.
    pub fn agent_and_steps_env(&self) -> BTreeMap<String, String> {
        use secrecy::ExposeSecret;
        self.values
            .iter()
            .map(|(k, rv)| (k.clone(), rv.value.expose_secret().to_owned()))
            .collect()
    }

    /// Names of resolved `AgentAndSteps` secrets.
    pub fn agent_and_steps_secret_names(&self) -> BTreeSet<String> {
        self.values
            .iter()
            .filter(|(_, rv)| matches!(rv.origin, ValueOrigin::Secret { .. }))
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// Immutable snapshot of secret metadata and project scoping rules so background threads never
/// hold the SQLite database lock during Keychain/manager calls.
#[derive(Debug, Clone, Default)]
pub struct SecretsMetadataSnapshot {
    pub db_instance_id: String,
    pub records: Vec<SecretRecord>,
    /// Plain (non-secret) project env vars per project.
    pub project_plain_env: BTreeMap<ProjectId, BTreeMap<String, String>>,
    /// Per-project opted-out App secret IDs (`ProjectSettings.excluded_app_secrets`).
    pub project_excluded_app_secrets: BTreeMap<ProjectId, BTreeSet<SecretId>>,
    pub settings: SecretsSettings,
}

impl SecretsMetadataSnapshot {
    pub fn find_by_id(&self, id: &str) -> Option<&SecretRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    /// Returns all active `Env` secrets visible to `project` (project secrets shadowing app secrets).
    pub fn visible_env_secrets_for_project(&self, project: ProjectId) -> Vec<&SecretRecord> {
        let excluded = self.project_excluded_app_secrets.get(&project);
        let mut by_lower: BTreeMap<String, &SecretRecord> = BTreeMap::new();
        for rec in &self.records {
            if let SecretKind::Env {
                scope: EnvScope::App { shared_with },
                ..
            } = &rec.kind
                && shared_with.includes_project(project)
                && !excluded.is_some_and(|ex| ex.contains(&rec.id))
            {
                by_lower.insert(rec.name.to_ascii_lowercase(), rec);
            }
        }
        // Project secrets shadow App secrets of the same name (case-insensitive).
        for rec in &self.records {
            if let SecretKind::Env {
                scope: EnvScope::Project(pid),
                ..
            } = &rec.kind
                && *pid == project
            {
                by_lower.insert(rec.name.to_ascii_lowercase(), rec);
            }
        }
        by_lower.into_values().collect()
    }
}

/// Cache interface shared by workflow runs and chat sessions.
pub trait SecretsCache: Send {
    fn get(&mut self, secret_id: &str, current_generation: u64) -> Option<SecretString>;
    fn insert(&mut self, secret_id: SecretId, value: SecretString, current_generation: u64);
    fn clear_and_zeroize(&mut self);
}

/// No-op cache used for one-shot lookups.
#[derive(Debug, Default)]
pub struct NoopSecretsCache;

impl SecretsCache for NoopSecretsCache {
    fn get(&mut self, _secret_id: &str, _current_generation: u64) -> Option<SecretString> {
        None
    }
    fn insert(&mut self, _secret_id: SecretId, _value: SecretString, _current_generation: u64) {}
    fn clear_and_zeroize(&mut self) {}
}

/// Per-workflow-run secret cache. Cleared and zeroized immediately when suspending at an
/// `ApprovalGate` so credentials do not sit in RAM while waiting for human review (§4).
///
/// A step that runs beside others (BRUK-175) works with a copy, which the run takes back
/// ([`RunSecretsCache::absorb`]) once the step ends.
#[derive(Debug, Default, Clone)]
pub struct RunSecretsCache {
    generation: u64,
    values: BTreeMap<SecretId, SecretString>,
}

impl RunSecretsCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Takes in what a copy of this cache resolved since it was made: of the newer generation,
    /// only that generation's values are kept.
    pub fn absorb(&mut self, other: RunSecretsCache) {
        if other.generation > self.generation {
            *self = other;
        } else if other.generation == self.generation {
            self.values.extend(other.values);
        }
    }
}

impl SecretsCache for RunSecretsCache {
    fn get(&mut self, secret_id: &str, current_generation: u64) -> Option<SecretString> {
        if self.generation != current_generation {
            self.clear_and_zeroize();
            self.generation = current_generation;
            return None;
        }
        self.values.get(secret_id).cloned()
    }

    fn insert(&mut self, secret_id: SecretId, value: SecretString, current_generation: u64) {
        if self.generation != current_generation {
            self.clear_and_zeroize();
            self.generation = current_generation;
        }
        self.values.insert(secret_id, value);
    }

    fn clear_and_zeroize(&mut self) {
        // Dropping SecretString runs ZeroizeOnDrop on each buffered secret.
        self.values.clear();
    }
}

/// Per-chat secret cache with a 10-minute idle TTL and instant invalidation on `secrets_generation` bump.
#[derive(Debug)]
pub struct ChatSecretsCache {
    generation: u64,
    last_access: Option<Instant>,
    ttl: Duration,
    values: BTreeMap<SecretId, SecretString>,
}

impl Default for ChatSecretsCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatSecretsCache {
    pub fn new() -> Self {
        Self::with_ttl(CHAT_SECRETS_IDLE_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            generation: 0,
            last_access: None,
            ttl,
            values: BTreeMap::new(),
        }
    }

    /// Forgets every value once the generation has moved on or the cache has been idle for its
    /// TTL at `now`.
    fn check_freshness(&mut self, current_generation: u64, now: Instant) {
        let expired = self
            .last_access
            .is_some_and(|last| now.saturating_duration_since(last) >= self.ttl);
        if self.generation != current_generation || expired {
            self.clear_and_zeroize();
            self.generation = current_generation;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// [`SecretsCache::get`] at `now`.
    fn get_at(
        &mut self,
        secret_id: &str,
        current_generation: u64,
        now: Instant,
    ) -> Option<SecretString> {
        self.check_freshness(current_generation, now);
        let hit = self.values.get(secret_id).cloned();
        if hit.is_some() {
            self.last_access = Some(now);
        }
        hit
    }

    /// [`SecretsCache::insert`] at `now`.
    fn insert_at(
        &mut self,
        secret_id: SecretId,
        value: SecretString,
        current_generation: u64,
        now: Instant,
    ) {
        self.check_freshness(current_generation, now);
        self.values.insert(secret_id, value);
        self.last_access = Some(now);
    }
}

impl SecretsCache for ChatSecretsCache {
    fn get(&mut self, secret_id: &str, current_generation: u64) -> Option<SecretString> {
        self.get_at(secret_id, current_generation, Instant::now())
    }

    fn insert(&mut self, secret_id: SecretId, value: SecretString, current_generation: u64) {
        self.insert_at(secret_id, value, current_generation, Instant::now());
    }

    fn clear_and_zeroize(&mut self) {
        self.values.clear();
        self.last_access = None;
    }
}

// ---------------------------------------------------------------------------------------------
// Single-flight manager coalescing
// ---------------------------------------------------------------------------------------------

/// The values a finished batch resolved, by reference, and when it finished. Failures are never
/// kept: a locked manager, a timeout or the leader's own cancellation says nothing about the next
/// caller's attempt.
type CoalescedBatchValues = (Instant, BTreeMap<String, SecretString>);

struct SingleFlightEntry {
    in_flight: Mutex<Flight>,
    /// Signalled when the leader lets go, and when a waiting caller's token is cancelled.
    cv: Condvar,
    /// Short-lived values shared among callers that arrived while a batch was running.
    recent: Mutex<Option<CoalescedBatchValues>>,
    /// Signalled whenever a caller starts waiting, for tests that need one to be waiting.
    #[cfg(test)]
    waiting: Condvar,
}

/// Whether a manager call is under way, under [`SingleFlightEntry::in_flight`]'s lock.
#[derive(Default)]
struct Flight {
    /// A caller is invoking the manager.
    leading: bool,
    /// How many callers are waiting for it to finish.
    #[cfg(test)]
    waiters: usize,
}

impl SingleFlightEntry {
    fn new() -> Self {
        Self {
            in_flight: Mutex::new(Flight::default()),
            cv: Condvar::new(),
            recent: Mutex::new(None),
            #[cfg(test)]
            waiting: Condvar::new(),
        }
    }

    fn lock_flight(&self) -> MutexGuard<'_, Flight> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the callers waiting for the batch to look at their tokens again. The lock is taken
    /// first, so a caller that has just looked and is about to wait doesn't miss it.
    fn wake(&self) {
        drop(self.lock_flight());
        self.cv.notify_all();
    }
}

/// Held by the caller that is invoking a manager. Dropping it, when the batch returns or while a
/// panic unwinds, releases leadership and wakes the waiting callers, so none of them waits on a
/// batch that will never finish.
struct SingleFlightLeader<'a> {
    entry: &'a SingleFlightEntry,
}

impl Drop for SingleFlightLeader<'_> {
    fn drop(&mut self) {
        self.entry.lock_flight().leading = false;
        self.entry.cv.notify_all();
    }
}

const SINGLE_FLIGHT_COALESCE_WINDOW: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------------------------
// SecretResolver
// ---------------------------------------------------------------------------------------------

/// Off-UI-thread secret resolver shared across workflow runs, chat turns, and GitHub sync jobs.
pub struct SecretResolver {
    store: Arc<dyn SecretStore>,
    snapshot: RwLock<Arc<SecretsMetadataSnapshot>>,
    custom_managers: RwLock<BTreeMap<ManagerId, Arc<dyn super::managers::SecretManager>>>,
    generation: AtomicU64,
    single_flight: Mutex<BTreeMap<ManagerId, Arc<SingleFlightEntry>>>,
    pending_last_used: Mutex<BTreeMap<SecretId, i64>>,
    pending_needs_value: Mutex<BTreeSet<SecretId>>,
    /// Every value read, kept until Bruk quits.
    handled: Arc<HandledSecrets>,
    /// The monotonic clock the coalescing window is read from: `Instant::now` unless a test
    /// stands in for it.
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl std::fmt::Debug for SecretResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretResolver")
            .field("generation", &self.generation())
            .finish()
    }
}

impl SecretResolver {
    pub fn new(store: Arc<dyn SecretStore>, snapshot: SecretsMetadataSnapshot) -> Self {
        Self {
            store,
            snapshot: RwLock::new(Arc::new(snapshot)),
            custom_managers: RwLock::new(BTreeMap::new()),
            generation: AtomicU64::new(1),
            single_flight: Mutex::new(BTreeMap::new()),
            pending_last_used: Mutex::new(BTreeMap::new()),
            pending_needs_value: Mutex::new(BTreeSet::new()),
            handled: HandledSecrets::new(),
            clock: Arc::new(Instant::now),
        }
    }

    /// Reads the coalescing window from `clock` rather than `Instant::now`.
    #[cfg(test)]
    fn with_clock(mut self, clock: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Keeps every value this resolver reads in `handled`, which other resolvers may share: the
    /// app gives each Bruk folder's resolver the same, so what one read stays for the rest of the
    /// launch.
    #[must_use]
    pub fn with_handled_secrets(mut self, handled: Arc<HandledSecrets>) -> Self {
        self.handled = handled;
        self
    }

    /// The values of the secrets this resolver has read, for whatever reason: a run's or chat's
    /// secrets, a GitHub token, a secret picked for a module, and what secret managers read of
    /// their own credentials. Each stays, even after its secret changes or goes, until Bruk quits.
    /// Nothing is read just for this.
    pub fn handled_secrets(&self) -> Arc<HandledSecrets> {
        Arc::clone(&self.handled)
    }

    pub fn store(&self) -> Arc<dyn SecretStore> {
        Arc::clone(&self.store)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Bumps the global monotonic generation counter, invalidating cached secrets on next turn/step.
    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Replaces the metadata snapshot and bumps `secrets_generation` for instant cache invalidation.
    pub fn update_snapshot(&self, snapshot: SecretsMetadataSnapshot) {
        *self
            .snapshot
            .write()
            .expect("resolver snapshot lock poisoned") = Arc::new(snapshot);
        self.bump_generation();
    }

    pub fn snapshot(&self) -> Arc<SecretsMetadataSnapshot> {
        Arc::clone(
            &self
                .snapshot
                .read()
                .expect("resolver snapshot lock poisoned"),
        )
    }

    /// Registers a custom/mock [`SecretManager`] (primarily for tests).
    pub fn register_custom_manager(&self, manager: Arc<dyn super::managers::SecretManager>) {
        self.custom_managers
            .write()
            .expect("custom managers lock poisoned")
            .insert(manager.id().clone(), manager);
    }

    /// Drains queued `last_used_at` timestamp updates for batched persistence to SQLite.
    pub fn drain_last_used_updates(&self) -> BTreeMap<SecretId, i64> {
        let mut guard = self
            .pending_last_used
            .lock()
            .expect("last_used lock poisoned");
        std::mem::take(&mut *guard)
    }

    /// Drains secret IDs that were `Ready` in SQLite but missing in Keychain, to downgrade to `NeedsValue`.
    pub fn drain_needs_value_downgrades(&self) -> Vec<SecretId> {
        let mut guard = self
            .pending_needs_value
            .lock()
            .expect("needs_value lock poisoned");
        std::mem::take(&mut *guard).into_iter().collect()
    }

    /// Notes that `rec`'s value was read: when, for its `last_used_at`, and the value itself, kept
    /// in [`Self::handled_secrets`] until Bruk quits.
    fn record_read(&self, rec: &SecretRecord, value: &SecretString) {
        let now = current_unix_seconds();
        self.pending_last_used
            .lock()
            .expect("last_used lock poisoned")
            .insert(rec.id.clone(), now);
        let label = match rec.kind {
            SecretKind::Env { .. } => rec.name.as_str(),
            SecretKind::Internal { .. } => "internal",
        };
        self.handled.add(label, value);
    }

    fn record_needs_value_downgrade(&self, id: &str) {
        if self
            .pending_needs_value
            .lock()
            .expect("needs_value lock poisoned")
            .insert(id.to_owned())
        {
            log::info!(target: "bruk::secrets", "secrets.needs_value secret_id={id} reason=keychain_item_missing");
        }
    }

    fn build_manager_registry(&self, snap: &SecretsMetadataSnapshot) -> ManagerRegistry {
        // What the managers read of their own credentials is kept too.
        let mut reg = ManagerRegistry::from_settings(
            &snap.settings,
            self.handled.watching(Arc::clone(&self.store)),
            &snap.db_instance_id,
        );
        for mgr in self
            .custom_managers
            .read()
            .expect("custom managers lock poisoned")
            .values()
        {
            reg.insert(Arc::clone(mgr));
        }
        reg
    }

    /// Resolves the environment the agent and workflow shell steps get for `project`: its plain
    /// variables and every "Agent and steps" secret it can see, in one Keychain pass and one
    /// single-flight call per manager. MUST be called on a background worker thread, never the
    /// UI thread.
    pub fn resolve_for_execution(
        &self,
        project: ProjectId,
        cache: &mut dyn SecretsCache,
        cancel: &CancellationToken,
    ) -> ResolvedSecrets {
        let snap = self.snapshot();
        let current_gen = self.generation();
        let mut out = ResolvedSecrets::default();

        // Always strip the tool tokens no child should get from child environments.
        for tool_env in [
            "GH_TOKEN",
            "OP_SERVICE_ACCOUNT_TOKEN",
            "OP_CONNECT_HOST",
            "OP_CONNECT_TOKEN",
        ] {
            out.strip_from_child_env.insert(tool_env.to_owned());
        }

        // Index records by lowercase name for fast case-insensitive lookup.
        let mut project_secrets_by_lower: BTreeMap<String, &SecretRecord> = BTreeMap::new();
        let mut app_secrets_by_lower: BTreeMap<String, &SecretRecord> = BTreeMap::new();
        for rec in &snap.records {
            match &rec.kind {
                SecretKind::Env {
                    scope: EnvScope::Project(pid),
                    ..
                } if *pid == project => {
                    project_secrets_by_lower.insert(rec.name.to_ascii_lowercase(), rec);
                }
                SecretKind::Env {
                    scope: EnvScope::App { .. },
                    ..
                } => {
                    app_secrets_by_lower.insert(rec.name.to_ascii_lowercase(), rec);
                }
                SecretKind::Internal { .. } if super::validate_env_name(&rec.name).is_ok() => {
                    out.strip_from_child_env.insert(rec.name.clone());
                }
                _ => {}
            }
        }

        let plain_vars = snap.project_plain_env.get(&project);
        let mut plain_by_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
        if let Some(map) = plain_vars {
            for (k, v) in map {
                plain_by_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
            }
        }
        let excluded_app = snap.project_excluded_app_secrets.get(&project);

        // Strip what the project's processes mustn't see: app secrets it doesn't share (unless a
        // project secret or variable of the same name takes their place), and secrets saved as
        // "MCP servers only", which are no longer delivered.
        for rec in &snap.records {
            match &rec.kind {
                SecretKind::Env {
                    scope: EnvScope::App { shared_with },
                    exposure,
                } => {
                    let lower = rec.name.to_ascii_lowercase();
                    let shadowed = project_secrets_by_lower.contains_key(&lower)
                        || plain_by_lower.contains_key(&lower);
                    if shadowed {
                        continue;
                    }
                    let shared = shared_with.includes_project(project)
                        && !excluded_app.is_some_and(|ex| ex.contains(&rec.id));
                    if !shared {
                        out.strip_from_child_env.insert(rec.name.clone());
                    } else if !exposure.is_delivered() {
                        out.strip_from_child_env.insert(rec.name.clone());
                        out.not_delivered.insert(rec.name.clone());
                    }
                }
                SecretKind::Env {
                    scope: EnvScope::Project(pid),
                    exposure,
                } if *pid == project && !exposure.is_delivered() => {
                    out.strip_from_child_env.insert(rec.name.clone());
                    out.not_delivered.insert(rec.name.clone());
                }
                _ => {}
            }
        }

        // The names to resolve: every plain project variable and every "Agent and steps" secret
        // the project can see.
        let mut target_names: BTreeSet<String> = BTreeSet::new();
        if let Some(map) = plain_vars {
            target_names.extend(map.keys().cloned());
        }
        for rec in snap.visible_env_secrets_for_project(project) {
            if let SecretKind::Env { exposure, .. } = rec.kind
                && exposure.is_delivered()
            {
                target_names.insert(rec.name.clone());
            }
        }

        // Classify each target name by precedence: the project's own secrets, then its plain
        // variables, then app secrets.
        let mut records_to_resolve: Vec<(String, &SecretRecord, bool)> = Vec::new();
        for name in target_names {
            let lower = name.to_ascii_lowercase();

            // Level 1: Project P's own scope (SecretRecord wins on tie over plain var).
            if let Some(rec) = project_secrets_by_lower.get(&lower) {
                if plain_by_lower.contains_key(&lower) {
                    log::warn!(
                        "secret.shadowed project_id={} name={:?} winner=SecretRecord",
                        project,
                        rec.name
                    );
                }
                // A secret that's no longer delivered was stripped above.
                if rec.env_exposure().is_some_and(Exposure::is_delivered) {
                    records_to_resolve.push((rec.name.clone(), *rec, false));
                }
                continue;
            }
            if let Some((canonical, plain_val)) = plain_by_lower.get(&lower) {
                out.values.insert(
                    (*canonical).to_owned(),
                    ResolvedValue {
                        value: SecretString::from((*plain_val).to_owned()),
                        origin: ValueOrigin::PlainProjectVar,
                    },
                );
                continue;
            }

            // Level 2: App Env secrets shared with the project (anything else was stripped above).
            if let Some(rec) = app_secrets_by_lower.get(&lower)
                && let SecretKind::Env {
                    scope: EnvScope::App { shared_with },
                    exposure,
                } = &rec.kind
                && exposure.is_delivered()
                && shared_with.includes_project(project)
                && !excluded_app.is_some_and(|ex| ex.contains(&rec.id))
            {
                records_to_resolve.push((rec.name.clone(), *rec, true));
            }
        }

        // Resolve matched SecretRecords in one Keychain pass + one single-flight batch per manager.
        self.resolve_record_batch(
            &snap,
            current_gen,
            &records_to_resolve,
            cache,
            cancel,
            &mut out,
        );

        for (name, rec, _) in &records_to_resolve {
            if let Some(err) = out.failures.get(name) {
                log_lookup_failure(rec, err);
            }
        }

        // Any name that resolved successfully should not also be in strip_from_child_env.
        for resolved_name in out.values.keys() {
            out.strip_from_child_env.remove(resolved_name);
        }

        out
    }

    fn resolve_record_batch(
        &self,
        snap: &SecretsMetadataSnapshot,
        current_gen: u64,
        records: &[(String, &SecretRecord, bool)],
        cache: &mut dyn SecretsCache,
        cancel: &CancellationToken,
        out: &mut ResolvedSecrets,
    ) {
        type ManagerBatchItem<'a> = (String, &'a SecretRecord, bool, String);
        let mut manager_batches: BTreeMap<ManagerId, Vec<ManagerBatchItem<'_>>> = BTreeMap::new();

        for (canonical_name, rec, is_app) in records {
            if cancel.is_cancelled() {
                out.failures
                    .insert(canonical_name.clone(), SecretFailure::Cancelled);
                continue;
            }

            // Check execution cache first.
            if let Some(cached) = cache.get(&rec.id, current_gen) {
                self.record_read(rec, &cached);
                out.values.insert(
                    canonical_name.clone(),
                    ResolvedValue {
                        value: cached,
                        origin: ValueOrigin::Secret {
                            secret_id: rec.id.clone(),
                            is_app_scoped: *is_app,
                        },
                    },
                );
                continue;
            }

            if rec.state == SecretState::NeedsValue {
                out.failures.insert(
                    canonical_name.clone(),
                    SecretFailure::NeedsValue {
                        secret_id: rec.id.clone(),
                        name: rec.name.clone(),
                    },
                );
                continue;
            }

            match &rec.source {
                SecretSource::Keychain => {
                    let account_key = keychain_account_key(&snap.db_instance_id, &rec.id);
                    match self.store.get(&account_key) {
                        Ok(Some(val)) => {
                            cache.insert(rec.id.clone(), val.clone(), current_gen);
                            self.record_read(rec, &val);
                            out.values.insert(
                                canonical_name.clone(),
                                ResolvedValue {
                                    value: val,
                                    origin: ValueOrigin::Secret {
                                        secret_id: rec.id.clone(),
                                        is_app_scoped: *is_app,
                                    },
                                },
                            );
                        }
                        Ok(None) => {
                            // SQLite says Ready but Keychain item is missing -> downgrade to NeedsValue.
                            out.needs_value_downgrades.push(rec.id.clone());
                            self.record_needs_value_downgrade(&rec.id);
                            out.failures.insert(
                                canonical_name.clone(),
                                SecretFailure::NeedsValue {
                                    secret_id: rec.id.clone(),
                                    name: rec.name.clone(),
                                },
                            );
                        }
                        Err(SecretError::Locked) => {
                            out.failures.insert(
                                canonical_name.clone(),
                                SecretFailure::StoreUnavailable {
                                    detail: "OS Keychain is locked".to_owned(),
                                },
                            );
                        }
                        Err(err) => {
                            out.failures.insert(
                                canonical_name.clone(),
                                SecretFailure::StoreUnavailable {
                                    detail: err.to_string(),
                                },
                            );
                        }
                    }
                }
                SecretSource::Manager { manager, reference } => {
                    manager_batches.entry(manager.clone()).or_default().push((
                        canonical_name.clone(),
                        *rec,
                        *is_app,
                        reference.clone(),
                    ));
                }
            }
        }

        if manager_batches.is_empty() {
            return;
        }

        let registry = self.build_manager_registry(snap);
        for (manager_id, items) in manager_batches {
            let Some(manager) = registry.get(&manager_id) else {
                let err = SecretFailure::ManagerNotInstalled {
                    manager: manager_id.clone(),
                    binary: snap.settings.manager_display_name(&manager_id),
                };
                for (name, _, _, _) in items {
                    out.failures.insert(name, err.clone());
                }
                continue;
            };

            let refs: Vec<String> = items.iter().map(|(_, _, _, r)| r.clone()).collect();
            let batch_res =
                self.resolve_manager_single_flight(&manager_id, &manager, &refs, cancel);

            for (canonical_name, rec, is_app, reference) in items {
                match batch_res.get(&reference) {
                    Some(Ok(val)) => {
                        cache.insert(rec.id.clone(), val.clone(), current_gen);
                        self.record_read(rec, val);
                        out.values.insert(
                            canonical_name,
                            ResolvedValue {
                                value: val.clone(),
                                origin: ValueOrigin::Secret {
                                    secret_id: rec.id.clone(),
                                    is_app_scoped: is_app,
                                },
                            },
                        );
                    }
                    Some(Err(err)) => {
                        let enriched = enrich_failure_with_record(err.clone(), rec);
                        out.failures.insert(canonical_name, enriched);
                    }
                    None => {
                        out.failures.insert(
                            canonical_name,
                            SecretFailure::ReferenceNotFound {
                                secret_id: rec.id.clone(),
                                name: rec.name.clone(),
                                manager: manager_id.clone(),
                                detail: "manager did not return a value for reference".to_owned(),
                            },
                        );
                    }
                }
            }
        }
    }

    /// Single-flight coalescing per manager so parallel runs starting concurrently do not trigger
    /// duplicate Touch ID prompts or colliding CLI calls.
    ///
    /// A caller reuses the values a batch resolved within [`SINGLE_FLIGHT_COALESCE_WINDOW`] only
    /// when there's one for every reference it needs; otherwise it calls the manager itself with
    /// its own cancellation token, so another caller's failure or cancellation never becomes its
    /// result.
    fn resolve_manager_single_flight(
        &self,
        manager_id: &str,
        manager: &Arc<dyn super::managers::SecretManager>,
        refs: &[String],
        cancel: &CancellationToken,
    ) -> BTreeMap<String, Result<SecretString, SecretFailure>> {
        let entry = {
            let mut map = self
                .single_flight
                .lock()
                .expect("single_flight lock poisoned");
            Arc::clone(
                map.entry(manager_id.to_owned())
                    .or_insert_with(|| Arc::new(SingleFlightEntry::new())),
            )
        };

        // Wait if another thread is currently invoking this manager. Only this caller's own
        // cancellation ends the wait early, and it wakes the wait at once. The hook is registered
        // before the lock is taken, since on a token that is already cancelled it runs straight
        // away and takes the lock itself.
        let wake = {
            let entry = Arc::clone(&entry);
            cancel.on_cancel(move || entry.wake())
        };
        let mut flight = entry.lock_flight();
        while flight.leading {
            if cancel.is_cancelled() {
                return refs
                    .iter()
                    .map(|r| (r.clone(), Err(SecretFailure::Cancelled)))
                    .collect();
            }
            #[cfg(test)]
            {
                flight.waiters += 1;
                entry.waiting.notify_all();
            }
            flight = entry
                .cv
                .wait(flight)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            {
                flight.waiters -= 1;
            }
        }
        // Cancelling runs the hook after letting go of the token's lock, so unregistering it, which
        // takes that lock, can't deadlock with a cancel while this lock is held.
        drop(wake);

        // Reuse what the just-completed leader resolved when it has a value for every ref we need.
        {
            let recent = entry.recent.lock().expect("recent lock poisoned");
            if let Some((at, values)) = recent.as_ref()
                && (self.clock)().saturating_duration_since(*at) <= SINGLE_FLIGHT_COALESCE_WINDOW
                && refs.iter().all(|r| values.contains_key(r))
            {
                return refs
                    .iter()
                    .map(|r| (r.clone(), Ok(values[r].clone())))
                    .collect();
            }
        }

        // Become the leader for this manager until `leader` is dropped, even by a panic.
        flight.leading = true;
        drop(flight);
        let leader = SingleFlightLeader { entry: &entry };

        let ref_slices: Vec<&str> = refs.iter().map(String::as_str).collect();
        let resolved = manager.resolve(&ref_slices, cancel);

        // Publish the values, never the failures, briefly for any follower waiting on the same
        // refs (e.g. concurrent runs).
        {
            let values = resolved
                .iter()
                .filter_map(|(r, res)| res.as_ref().ok().map(|val| (r.clone(), val.clone())))
                .collect();
            let mut recent = entry.recent.lock().expect("recent lock poisoned");
            *recent = Some(((self.clock)(), values));
        }

        // Release leadership and wake waiting threads.
        drop(leader);

        resolved
    }

    /// Resolves a sealed `Internal` credential by [`SecretId`] (for `gh`, manager auth, or
    /// Claude/Codex spawn-settings secret env vars).
    pub fn resolve_internal(
        &self,
        id: &SecretId,
        cancel: &CancellationToken,
    ) -> Result<SecretString, SecretFailure> {
        if cancel.is_cancelled() {
            return Err(SecretFailure::Cancelled);
        }
        let snap = self.snapshot();
        let Some(rec) = snap.find_by_id(id) else {
            log::warn!(target: "bruk::secrets", "secrets.resolve_failed secret_id={id} name=- source=unknown manager=- kind=missing");
            return Err(SecretFailure::NeedsValue {
                secret_id: id.clone(),
                name: id.clone(),
            });
        };
        if !rec.is_internal() {
            return Err(SecretFailure::StoreUnavailable {
                detail: format!("secret '{}' is not an internal credential", rec.name),
            });
        }
        self.resolve_record(&snap, rec, cancel)
            .inspect_err(|err| log_lookup_failure(rec, err))
    }

    /// Resolves a secret someone picked for a module's settings (a secret picker field in
    /// Settings › Modules), by [`SecretId`]: only a secret [`SecretRecord::is_pickable`]
    /// allows. `Ok(None)` when no secret has that id any more (it was deleted). MUST be called on
    /// a background worker thread, never the UI thread.
    pub fn resolve_picked(
        &self,
        id: &SecretId,
        cancel: &CancellationToken,
    ) -> Result<Option<SecretString>, SecretFailure> {
        if cancel.is_cancelled() {
            return Err(SecretFailure::Cancelled);
        }
        let snap = self.snapshot();
        let Some(rec) = snap.find_by_id(id) else {
            return Ok(None);
        };
        if !rec.is_pickable() {
            return Err(SecretFailure::StoreUnavailable {
                detail: format!("secret '{}' can't be picked for a module", rec.name),
            });
        }
        self.resolve_record(&snap, rec, cancel)
            .inspect_err(|err| log_lookup_failure(rec, err))
            .map(Some)
    }

    /// Reads one record's value from the Keychain or its secret manager.
    fn resolve_record(
        &self,
        snap: &SecretsMetadataSnapshot,
        rec: &SecretRecord,
        cancel: &CancellationToken,
    ) -> Result<SecretString, SecretFailure> {
        if rec.state == SecretState::NeedsValue {
            return Err(SecretFailure::NeedsValue {
                secret_id: rec.id.clone(),
                name: rec.name.clone(),
            });
        }

        match &rec.source {
            SecretSource::Keychain => {
                let account_key = keychain_account_key(&snap.db_instance_id, &rec.id);
                match self.store.get(&account_key) {
                    Ok(Some(val)) => {
                        self.record_read(rec, &val);
                        Ok(val)
                    }
                    Ok(None) => {
                        self.record_needs_value_downgrade(&rec.id);
                        Err(SecretFailure::NeedsValue {
                            secret_id: rec.id.clone(),
                            name: rec.name.clone(),
                        })
                    }
                    Err(SecretError::Locked) => Err(SecretFailure::StoreUnavailable {
                        detail: "OS Keychain is locked".to_owned(),
                    }),
                    Err(err) => Err(SecretFailure::StoreUnavailable {
                        detail: err.to_string(),
                    }),
                }
            }
            SecretSource::Manager { manager, reference } => {
                let registry = self.build_manager_registry(snap);
                let Some(mgr) = registry.get(manager) else {
                    return Err(SecretFailure::ManagerNotInstalled {
                        manager: manager.clone(),
                        binary: snap.settings.manager_display_name(manager),
                    });
                };
                let batch = self.resolve_manager_single_flight(
                    manager,
                    &mgr,
                    std::slice::from_ref(reference),
                    cancel,
                );
                match batch.get(reference) {
                    Some(Ok(val)) => {
                        self.record_read(rec, val);
                        Ok(val.clone())
                    }
                    Some(Err(err)) => Err(enrich_failure_with_record(err.clone(), rec)),
                    None => Err(SecretFailure::ReferenceNotFound {
                        secret_id: rec.id.clone(),
                        name: rec.name.clone(),
                        manager: manager.clone(),
                        detail: "manager did not return a value".to_owned(),
                    }),
                }
            }
        }
    }
}

/// A manager's error may quote its entire output or the secret reference.
fn log_lookup_failure(rec: &SecretRecord, err: &SecretFailure) {
    let (source, manager) = match &rec.source {
        SecretSource::Keychain => ("keychain", "-"),
        SecretSource::Manager { manager, .. } => ("manager", manager.as_str()),
    };
    let kind = match err {
        SecretFailure::NeedsValue { .. } => "needs_value",
        SecretFailure::ManagerNotInstalled { .. } => "not_installed",
        SecretFailure::ManagerLocked { .. } => "locked",
        SecretFailure::ManagerAuthFailed { .. } => "auth_failed",
        SecretFailure::ReferenceNotFound { .. } => "reference_not_found",
        SecretFailure::StoreUnavailable { detail } if detail == "OS Keychain is locked" => "locked",
        SecretFailure::StoreUnavailable { .. } => "unavailable",
        SecretFailure::TimedOut { .. } => "timed_out",
        SecretFailure::Cancelled => "cancelled",
    };
    log::warn!(target: "bruk::secrets", "secrets.resolve_failed secret_id={} name={:?} source={source} manager={manager} kind={kind}", rec.id, rec.name);
}

fn enrich_failure_with_record(err: SecretFailure, rec: &SecretRecord) -> SecretFailure {
    match err {
        SecretFailure::ReferenceNotFound {
            manager, detail, ..
        } => SecretFailure::ReferenceNotFound {
            secret_id: rec.id.clone(),
            name: rec.name.clone(),
            manager,
            detail,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use secrecy::ExposeSecret;

    use super::*;
    use crate::{
        CredentialKind, InternalPurpose, Sharing,
        managers::{ManagerStatus, SecretManager},
        store::MemoryStore,
    };

    fn make_env_record(
        id: &str,
        name: &str,
        scope: EnvScope,
        exposure: Exposure,
        state: SecretState,
    ) -> SecretRecord {
        SecretRecord {
            id: id.to_owned(),
            name: name.to_owned(),
            kind: SecretKind::Env { scope, exposure },
            source: SecretSource::Keychain,
            state,
            description: String::new(),
            preview: None,
            created_at: 0,
            updated_at: 0,
            last_used_at: None,
            expires_on: None,
        }
    }

    #[test]
    fn precedence_exclusion_barrier_and_fail_stop() {
        let store = Arc::new(MemoryStore::new());
        for (account, value) in [
            ("db1:app-shared", "app_val_123456"),
            ("db1:proj-override", "proj_val_123456"),
            ("db1:app-excluded", "excluded_val_1234"),
            ("db1:proj-mcp-only", "proj_mcp_only_1234"),
            ("db1:app-mcp-only", "app_mcp_only_1234"),
        ] {
            store
                .set(account, "label", &SecretString::from(value.to_owned()))
                .unwrap();
        }

        let mut excluded = BTreeSet::new();
        excluded.insert("app-excluded".to_owned());

        let mut snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![
                make_env_record(
                    "app-shared",
                    "SHARED_TOK",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                make_env_record(
                    "proj-override",
                    "SHARED_TOK",
                    EnvScope::Project(1),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                make_env_record(
                    "app-excluded",
                    "EXCLUDED_TOK",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                make_env_record(
                    "proj-mcp-only",
                    "PROJ_MCP_ONLY",
                    EnvScope::Project(1),
                    Exposure::RemovedMcpOnly,
                    SecretState::Ready,
                ),
                make_env_record(
                    "app-mcp-only",
                    "APP_MCP_ONLY",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::RemovedMcpOnly,
                    SecretState::Ready,
                ),
                make_env_record(
                    "broken-rec",
                    "BROKEN_TOK",
                    EnvScope::Project(1),
                    Exposure::AgentAndSteps,
                    SecretState::NeedsValue,
                ),
                SecretRecord {
                    id: "int-pat".to_owned(),
                    name: "INTERNAL_SECRET".to_owned(),
                    kind: SecretKind::Internal {
                        purpose: InternalPurpose::Credential {
                            credential: CredentialKind::GitHubToken,
                        },
                    },
                    source: SecretSource::Keychain,
                    state: SecretState::Ready,
                    description: String::new(),
                    preview: None,
                    created_at: 0,
                    updated_at: 0,
                    last_used_at: None,
                    expires_on: None,
                },
            ],
            project_plain_env: BTreeMap::new(),
            project_excluded_app_secrets: BTreeMap::from([(1, excluded)]),
            settings: SecretsSettings::default(),
        };
        snap.project_plain_env.insert(
            1,
            BTreeMap::from([("PLAIN_VAR".to_owned(), "hello".to_owned())]),
        );

        let resolver = SecretResolver::new(store, snap);
        let mut cache = RunSecretsCache::new();

        // Project 1: project secret shadows app secret; excluded is stripped; broken fails-stop;
        // internal is never resolved via Env lookup and is stripped; "MCP servers only" secrets
        // (project and app) are stripped and never resolved.
        let res1 = resolver.resolve_for_execution(1, &mut cache, &CancellationToken::new());
        assert_eq!(
            res1.values["SHARED_TOK"].value.expose_secret(),
            "proj_val_123456"
        );
        assert_eq!(res1.values["PLAIN_VAR"].value.expose_secret(), "hello");
        assert!(!res1.values.contains_key("EXCLUDED_TOK"));
        assert!(res1.strip_from_child_env.contains("EXCLUDED_TOK"));
        assert!(res1.strip_from_child_env.contains("INTERNAL_SECRET"));
        assert!(!res1.values.contains_key("INTERNAL_SECRET"));
        for name in ["PROJ_MCP_ONLY", "APP_MCP_ONLY"] {
            assert!(!res1.values.contains_key(name), "{name}");
            assert!(res1.strip_from_child_env.contains(name), "{name}");
        }
        assert_eq!(
            res1.not_delivered,
            BTreeSet::from(["APP_MCP_ONLY".to_owned(), "PROJ_MCP_ONLY".to_owned()])
        );
        assert!(!res1.agent_and_steps_env().contains_key("PROJ_MCP_ONLY"));
        assert!(matches!(
            res1.failures.get("BROKEN_TOK"),
            Some(SecretFailure::NeedsValue { .. })
        ));
        assert_eq!(
            res1.agent_and_steps_secret_names(),
            BTreeSet::from(["SHARED_TOK".to_owned()])
        );

        // Project 2: receives App SHARED_TOK and App EXCLUDED_TOK (not excluded on project 2),
        // but still not the app secret saved as "MCP servers only".
        let res2 = resolver.resolve_for_execution(2, &mut cache, &CancellationToken::new());
        assert_eq!(
            res2.values["SHARED_TOK"].value.expose_secret(),
            "app_val_123456"
        );
        assert_eq!(
            res2.values["EXCLUDED_TOK"].value.expose_secret(),
            "excluded_val_1234"
        );
        assert!(!res2.values.contains_key("APP_MCP_ONLY"));
        assert!(res2.strip_from_child_env.contains("APP_MCP_ONLY"));
        assert_eq!(
            res2.not_delivered,
            BTreeSet::from(["APP_MCP_ONLY".to_owned()])
        );
        assert!(!res2.strip_from_child_env.contains("PROJ_MCP_ONLY"));
    }

    #[test]
    fn approval_gate_cache_clear_and_generation_invalidation() {
        let store = Arc::new(MemoryStore::new());
        store
            .set(
                "db1:s1",
                "s1",
                &SecretString::from("v1_secret_value".to_owned()),
            )
            .unwrap();
        let snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![make_env_record(
                "s1",
                "API_KEY",
                EnvScope::Project(1),
                Exposure::AgentAndSteps,
                SecretState::Ready,
            )],
            ..Default::default()
        };
        let resolver = SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snap);
        let mut run_cache = RunSecretsCache::new();
        let mut chat_cache = ChatSecretsCache::new();

        let res = resolver.resolve_for_execution(1, &mut run_cache, &CancellationToken::new());
        assert_eq!(
            res.values["API_KEY"].value.expose_secret(),
            "v1_secret_value"
        );
        assert!(!run_cache.is_empty());

        // Rotate in store
        store
            .set(
                "db1:s1",
                "s1",
                &SecretString::from("v2_rotated_value".to_owned()),
            )
            .unwrap();

        // Run cache returns cached v1 until cleared on ApprovalGate
        let res_cached =
            resolver.resolve_for_execution(1, &mut run_cache, &CancellationToken::new());
        assert_eq!(
            res_cached.values["API_KEY"].value.expose_secret(),
            "v1_secret_value"
        );

        run_cache.clear_and_zeroize();
        assert!(run_cache.is_empty());
        let res_fresh =
            resolver.resolve_for_execution(1, &mut run_cache, &CancellationToken::new());
        assert_eq!(
            res_fresh.values["API_KEY"].value.expose_secret(),
            "v2_rotated_value"
        );

        // Chat cache invalidates immediately on generation bump
        let _ = resolver.resolve_for_execution(1, &mut chat_cache, &CancellationToken::new());
        store
            .set(
                "db1:s1",
                "s1",
                &SecretString::from("v3_chat_rotated".to_owned()),
            )
            .unwrap();
        resolver.bump_generation();
        let res_chat =
            resolver.resolve_for_execution(1, &mut chat_cache, &CancellationToken::new());
        assert_eq!(
            res_chat.values["API_KEY"].value.expose_secret(),
            "v3_chat_rotated"
        );
    }

    type ManagerScript =
        dyn Fn(usize, &CancellationToken) -> Result<SecretString, SecretFailure> + Send + Sync;

    /// A manager whose every reference gets what `script` returns for the call's index (0 for the
    /// first call).
    struct ScriptedManager {
        id: ManagerId,
        calls: Arc<AtomicUsize>,
        script: Box<ManagerScript>,
    }

    impl SecretManager for ScriptedManager {
        fn id(&self) -> &ManagerId {
            &self.id
        }
        fn status(&self, _: &CancellationToken) -> ManagerStatus {
            ManagerStatus::Ready
        }
        fn resolve(
            &self,
            refs: &[&str],
            cancel: &CancellationToken,
        ) -> BTreeMap<String, Result<SecretString, SecretFailure>> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let result = (self.script)(call, cancel);
            refs.iter()
                .map(|r| ((*r).to_owned(), result.clone()))
                .collect()
        }
        fn validate_reference(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    /// The most anything that should be prompt may take, generous for a loaded CI machine.
    const PROMPTLY: Duration = Duration::from_secs(5);

    /// A clock that stands still until a test moves it.
    #[derive(Clone)]
    struct FakeClock(Arc<Mutex<Instant>>);

    impl FakeClock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Instant::now())))
        }

        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }

        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    /// A gate a manager call waits at until the test opens it.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        opened: Condvar,
    }

    impl Gate {
        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.opened.notify_all();
        }

        /// Waits for the gate to open, and fails if it doesn't within `PROMPTLY`.
        fn pass(&self) {
            let open = self.open.lock().unwrap();
            let (open, waited) = self
                .opened
                .wait_timeout_while(open, PROMPTLY, |open| !*open)
                .unwrap();
            drop(open);
            assert!(!waited.timed_out(), "the gate was never opened");
        }
    }

    /// A resolver for project 1 with one `LINEAR_TOKEN` secret read from a scripted "vault"
    /// manager, that manager's call counter, and the clock the resolver reads, which stands
    /// still unless moved.
    fn scripted_manager_resolver(
        script: impl Fn(usize, &CancellationToken) -> Result<SecretString, SecretFailure>
        + Send
        + Sync
        + 'static,
    ) -> (Arc<SecretResolver>, Arc<AtomicUsize>, FakeClock) {
        let calls = Arc::new(AtomicUsize::new(0));
        let mgr = Arc::new(ScriptedManager {
            id: "vault".to_owned(),
            calls: Arc::clone(&calls),
            script: Box::new(script),
        });
        let snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![SecretRecord {
                id: "vault-1".to_owned(),
                name: "LINEAR_TOKEN".to_owned(),
                kind: SecretKind::Env {
                    scope: EnvScope::Project(1),
                    exposure: Exposure::AgentAndSteps,
                },
                source: SecretSource::Manager {
                    manager: "vault".to_owned(),
                    reference: "secret/eng/linear".to_owned(),
                },
                state: SecretState::Ready,
                description: String::new(),
                preview: None,
                created_at: 0,
                updated_at: 0,
                last_used_at: None,
                expires_on: None,
            }],
            ..Default::default()
        };
        let clock = FakeClock::new();
        let resolver = {
            let clock = clock.clone();
            Arc::new(
                SecretResolver::new(Arc::new(MemoryStore::new()), snap)
                    .with_clock(move || clock.now()),
            )
        };
        resolver.register_custom_manager(mgr);
        (resolver, calls, clock)
    }

    fn secret_value(value: &str) -> Result<SecretString, SecretFailure> {
        Ok(SecretString::from(value.to_owned()))
    }

    fn resolved_token(out: &ResolvedSecrets) -> &str {
        out.values
            .get("LINEAR_TOKEN")
            .unwrap_or_else(|| panic!("LINEAR_TOKEN didn't resolve: {:?}", out.failures))
            .value
            .expose_secret()
    }

    /// Resolves project 1's secrets on a thread of its own, with `cancel`.
    fn resolve_in_background(
        resolver: &Arc<SecretResolver>,
        cancel: &CancellationToken,
    ) -> std::thread::JoinHandle<ResolvedSecrets> {
        let resolver = Arc::clone(resolver);
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            resolver.resolve_for_execution(1, &mut NoopSecretsCache, &cancel)
        })
    }

    /// Waits until `n` callers wait for the "vault" manager call under way.
    fn wait_for_waiters(resolver: &SecretResolver, n: usize) {
        let entry = Arc::clone(&resolver.single_flight.lock().unwrap()["vault"]);
        let flight = entry.lock_flight();
        let (flight, waited) = entry
            .waiting
            .wait_timeout_while(flight, PROMPTLY, |flight| flight.waiters < n)
            .unwrap();
        drop(flight);
        assert!(!waited.timed_out(), "{n} callers never waited");
    }

    #[test]
    fn single_flight_coalesces_concurrent_manager_calls() {
        let entered = Arc::new(Gate::default());
        let release = Arc::new(Gate::default());
        let (resolver, calls, _clock) = scripted_manager_resolver({
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            move |_, _| {
                entered.open();
                release.pass();
                secret_value("coalesced_secret_val")
            }
        });

        let leader = resolve_in_background(&resolver, &CancellationToken::new());
        entered.pass();
        let follower = resolve_in_background(&resolver, &CancellationToken::new());
        // The follower waits for the leader's call rather than making one of its own.
        wait_for_waiters(&resolver, 1);
        release.open();

        assert_eq!(
            resolved_token(&leader.join().unwrap()),
            "coalesced_secret_val"
        );
        assert_eq!(
            resolved_token(&follower.join().unwrap()),
            "coalesced_secret_val"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent runs should coalesce into 1 manager call"
        );
    }

    #[test]
    fn single_flight_never_reuses_a_failure() {
        let (resolver, calls, _clock) = scripted_manager_resolver(|call, _| {
            if call == 0 {
                Err(SecretFailure::ManagerLocked {
                    manager: "vault".to_owned(),
                    detail: "locked".to_owned(),
                })
            } else {
                secret_value("unlocked_secret_val")
            }
        });
        let resolve =
            || resolver.resolve_for_execution(1, &mut NoopSecretsCache, &CancellationToken::new());

        let locked = resolve();
        assert!(matches!(
            locked.failures.get("LINEAR_TOKEN"),
            Some(SecretFailure::ManagerLocked { .. })
        ));

        // Within the coalescing window (the clock stands still) the lock isn't reused: the
        // manager is asked again, and the value it then returns is shared.
        assert_eq!(resolved_token(&resolve()), "unlocked_secret_val");
        assert_eq!(resolved_token(&resolve()), "unlocked_secret_val");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn single_flight_reuses_values_only_within_the_coalescing_window() {
        let (resolver, calls, clock) =
            scripted_manager_resolver(|call, _| secret_value(&format!("call_{call}_secret_val")));
        let resolve =
            || resolver.resolve_for_execution(1, &mut NoopSecretsCache, &CancellationToken::new());

        assert_eq!(resolved_token(&resolve()), "call_0_secret_val");
        clock.advance(SINGLE_FLIGHT_COALESCE_WINDOW);
        assert_eq!(resolved_token(&resolve()), "call_0_secret_val");
        clock.advance(Duration::from_millis(1));
        assert_eq!(resolved_token(&resolve()), "call_1_secret_val");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn single_flight_follower_outlives_a_cancelled_leader() {
        let entered = Arc::new(Gate::default());
        let (resolver, calls, _clock) = scripted_manager_resolver({
            let entered = Arc::clone(&entered);
            move |call, cancel| {
                if call > 0 {
                    return secret_value("follower_secret_val");
                }
                let (cancelled, cancels) = std::sync::mpsc::channel();
                let _hook = cancel.on_cancel(move || {
                    let _ = cancelled.send(());
                });
                entered.open();
                cancels
                    .recv_timeout(PROMPTLY)
                    .expect("the leader was never cancelled");
                Err(SecretFailure::Cancelled)
            }
        });

        let leader_cancel = CancellationToken::new();
        let leader = resolve_in_background(&resolver, &leader_cancel);
        entered.pass();
        let follower = resolve_in_background(&resolver, &CancellationToken::new());
        wait_for_waiters(&resolver, 1);
        leader_cancel.cancel();

        let leader_out = leader.join().unwrap();
        assert_eq!(
            leader_out.failures.get("LINEAR_TOKEN"),
            Some(&SecretFailure::Cancelled)
        );
        let follower_out = follower.join().unwrap();
        assert_eq!(resolved_token(&follower_out), "follower_secret_val");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn cancelling_a_waiting_follower_wakes_it_at_once() {
        let entered = Arc::new(Gate::default());
        let release = Arc::new(Gate::default());
        let (resolver, calls, _clock) = scripted_manager_resolver({
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            move |_, _| {
                entered.open();
                release.pass();
                secret_value("leader_secret_val")
            }
        });

        let leader = resolve_in_background(&resolver, &CancellationToken::new());
        entered.pass();
        let follower_cancel = CancellationToken::new();
        let follower = resolve_in_background(&resolver, &follower_cancel);
        wait_for_waiters(&resolver, 1);
        // Nothing but the cancel's wake can end the follower's wait while the leader is held.
        follower_cancel.cancel();

        let follower_out = follower.join().unwrap();
        assert_eq!(
            follower_out.failures.get("LINEAR_TOKEN"),
            Some(&SecretFailure::Cancelled)
        );
        release.open();
        assert_eq!(resolved_token(&leader.join().unwrap()), "leader_secret_val");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn single_flight_releases_waiters_when_the_leader_panics() {
        let entered = Arc::new(Gate::default());
        let release = Arc::new(Gate::default());
        let (resolver, calls, _clock) = scripted_manager_resolver({
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            move |call, _| {
                if call == 0 {
                    entered.open();
                    release.pass();
                    panic!("manager panicked");
                }
                secret_value("after_panic_secret_val")
            }
        });

        let leader = resolve_in_background(&resolver, &CancellationToken::new());
        entered.pass();
        let follower_cancel = CancellationToken::new();
        let (done, finished) = std::sync::mpsc::channel();
        let follower = {
            let resolver = Arc::clone(&resolver);
            let cancel = follower_cancel.clone();
            std::thread::spawn(move || {
                let out = resolver.resolve_for_execution(1, &mut NoopSecretsCache, &cancel);
                let _ = done.send(());
                out
            })
        };
        wait_for_waiters(&resolver, 1);
        release.open();

        // A follower left waiting on a leader that never finished would only return once
        // cancelled, without a value.
        if finished.recv_timeout(PROMPTLY).is_err() {
            follower_cancel.cancel();
        }

        assert!(leader.join().is_err(), "the leader should have panicked");
        let follower_out = follower.join().unwrap();
        assert_eq!(resolved_token(&follower_out), "after_panic_secret_val");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_chat_cache_with_no_ttl_forgets_a_value_at_once() {
        let mut cache = ChatSecretsCache::with_ttl(Duration::ZERO);
        let now = Instant::now();
        cache.insert_at(
            "s1".to_owned(),
            SecretString::from("v1_secret_value".to_owned()),
            1,
            now,
        );
        assert!(cache.get_at("s1", 1, now).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn a_chat_cache_forgets_its_values_once_idle_for_its_ttl() {
        let ttl = CHAT_SECRETS_IDLE_TTL;
        let just_short = ttl - Duration::from_millis(1);
        let mut cache = ChatSecretsCache::with_ttl(ttl);
        let start = Instant::now();
        cache.insert_at(
            "s1".to_owned(),
            SecretString::from("v1_secret_value".to_owned()),
            1,
            start,
        );

        // Each hit is a use, so the idle time starts again from it.
        let read = start + just_short;
        assert_eq!(
            cache.get_at("s1", 1, read).unwrap().expose_secret(),
            "v1_secret_value"
        );
        let read = read + just_short;
        assert!(cache.get_at("s1", 1, read).is_some());
        assert!(cache.get_at("s1", 1, read + ttl).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn picked_secrets_resolve_by_id_and_sealed_ones_stay_sealed() {
        let store = Arc::new(MemoryStore::new());
        for (account, value) in [
            ("db1:app-key", "sk-or-0123456789"),
            ("db1:pat", "ghp_0123456789abcdef"),
            ("db1:op-auth", "ops_0123456789abcdef"),
        ] {
            store
                .set(account, "label", &SecretString::from(value.to_owned()))
                .unwrap();
        }
        let internal = |id: &str, purpose: InternalPurpose| SecretRecord {
            kind: SecretKind::Internal { purpose },
            ..make_env_record(
                id,
                id,
                EnvScope::Project(1),
                Exposure::AgentAndSteps,
                SecretState::Ready,
            )
        };
        let snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![
                make_env_record(
                    "app-key",
                    "OPENROUTER_API_KEY",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                make_env_record(
                    "not-delivered",
                    "OLD_MCP_TOKEN",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::RemovedMcpOnly,
                    SecretState::Ready,
                ),
                make_env_record(
                    "empty",
                    "EMPTY_KEY",
                    EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                internal(
                    "pat",
                    InternalPurpose::Credential {
                        credential: CredentialKind::GitHubToken,
                    },
                ),
                internal(
                    "vault-auth",
                    InternalPurpose::ManagerAuth {
                        manager: "vault".to_owned(),
                    },
                ),
            ],
            ..Default::default()
        };
        let resolver = SecretResolver::new(store, snap);
        let cancel = CancellationToken::new();
        let read = |id: &str| {
            resolver
                .resolve_picked(&id.to_owned(), &cancel)
                .map(|value| value.map(|value| value.expose_secret().to_owned()))
        };

        assert_eq!(
            read("app-key").unwrap().as_deref(),
            Some("sk-or-0123456789")
        );
        assert_eq!(
            read("pat").unwrap().as_deref(),
            Some("ghp_0123456789abcdef")
        );
        assert_eq!(read("deleted").unwrap(), None);
        assert!(matches!(
            read("vault-auth"),
            Err(SecretFailure::StoreUnavailable { .. })
        ));
        assert!(matches!(
            read("not-delivered"),
            Err(SecretFailure::StoreUnavailable { .. })
        ));
        assert!(matches!(
            read("empty"),
            Err(SecretFailure::NeedsValue { .. })
        ));
        assert!(resolver.drain_last_used_updates().contains_key("app-key"));

        cancel.cancel();
        assert!(matches!(read("app-key"), Err(SecretFailure::Cancelled)));
    }

    /// A store that notes each account read from it.
    struct CountingStore {
        store: MemoryStore,
        reads: Mutex<Vec<String>>,
    }

    impl SecretStore for CountingStore {
        fn status(&self) -> crate::StoreStatus {
            self.store.status()
        }
        fn get(&self, account_key: &str) -> Result<Option<SecretString>, SecretError> {
            self.reads.lock().unwrap().push(account_key.to_owned());
            self.store.get(account_key)
        }
        fn set(&self, key: &str, label: &str, value: &SecretString) -> Result<(), SecretError> {
            self.store.set(key, label, value)
        }
        fn update_label(&self, key: &str, label: &str) -> Result<(), SecretError> {
            self.store.update_label(key, label)
        }
        fn delete(&self, key: &str) -> Result<(), SecretError> {
            self.store.delete(key)
        }
        fn account_keys(&self, prefix: &str) -> Result<Vec<String>, SecretError> {
            self.store.account_keys(prefix)
        }
        fn is_memory(&self) -> bool {
            true
        }
    }

    /// A "vault" manager that notes each reference it's asked for and answers
    /// `value-of-<reference>`.
    #[derive(Default)]
    struct NotingManager {
        id: ManagerId,
        asked: Mutex<Vec<String>>,
    }

    impl SecretManager for NotingManager {
        fn id(&self) -> &ManagerId {
            &self.id
        }
        fn status(&self, _: &CancellationToken) -> ManagerStatus {
            ManagerStatus::Ready
        }
        fn resolve(
            &self,
            refs: &[&str],
            _: &CancellationToken,
        ) -> BTreeMap<String, Result<SecretString, SecretFailure>> {
            refs.iter()
                .map(|r| {
                    self.asked.lock().unwrap().push((*r).to_owned());
                    (
                        (*r).to_owned(),
                        Ok(SecretString::from(format!("value-of-{r}"))),
                    )
                })
                .collect()
        }
        fn validate_reference(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    /// Every value a resolver reads is kept in its handled secrets, under the secret's name or
    /// `internal`, until Bruk quits, even after the secret changes or goes, and other resolvers
    /// given the same keep adding to it. Nothing is read for it: a secret no one asked for is
    /// neither read from the Keychain or a secret manager nor kept (BRUK-145).
    #[test]
    fn every_value_read_is_kept_until_bruk_quits_and_nothing_is_read_for_it() {
        let store = Arc::new(CountingStore {
            store: MemoryStore::new(),
            reads: Mutex::default(),
        });
        for (account, value) in [
            ("db1:proj-key", "proj_key_0123456789"),
            ("db1:pat", "ghp_pat_0123456789abcd"),
            ("db1:picked", "sk-or-picked-0123456789"),
            ("db1:unread", "app_unread_0123456789"),
        ] {
            store
                .set(account, "label", &SecretString::from(value.to_owned()))
                .unwrap();
        }
        let unshared = || EnvScope::App {
            shared_with: Sharing::NoProjects,
        };
        let from_vault = |id: &str, name: &str, project: ProjectId, reference: &str| SecretRecord {
            source: SecretSource::Manager {
                manager: "vault".to_owned(),
                reference: reference.to_owned(),
            },
            ..make_env_record(
                id,
                name,
                EnvScope::Project(project),
                Exposure::AgentAndSteps,
                SecretState::Ready,
            )
        };
        let snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![
                make_env_record(
                    "proj-key",
                    "PROJ_KEY",
                    EnvScope::Project(1),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                from_vault("vault-linear", "LINEAR_TOKEN", 1, "secret/eng/linear"),
                from_vault("vault-other", "OTHER_TOKEN", 2, "secret/eng/other"),
                SecretRecord {
                    kind: SecretKind::Internal {
                        purpose: InternalPurpose::Credential {
                            credential: CredentialKind::GitHubToken,
                        },
                    },
                    ..make_env_record(
                        "pat",
                        "Work PAT",
                        EnvScope::Project(1),
                        Exposure::AgentAndSteps,
                        SecretState::Ready,
                    )
                },
                make_env_record(
                    "picked",
                    "PICKED_KEY",
                    unshared(),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
                make_env_record(
                    "unread",
                    "UNREAD_KEY",
                    unshared(),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                ),
            ],
            ..Default::default()
        };
        let handled = HandledSecrets::new();
        let resolver =
            SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snap.clone())
                .with_handled_secrets(Arc::clone(&handled));
        let manager = Arc::new(NotingManager {
            id: "vault".to_owned(),
            ..Default::default()
        });
        resolver.register_custom_manager(manager.clone());
        assert!(Arc::ptr_eq(&resolver.handled_secrets(), &handled));
        assert!(handled.redactor().is_empty());
        assert!(store.reads.lock().unwrap().is_empty());

        let cancel = CancellationToken::new();
        let run = resolver.resolve_for_execution(1, &mut RunSecretsCache::new(), &cancel);
        assert!(run.failures.is_empty(), "{:?}", run.failures);
        resolver
            .resolve_internal(&"pat".to_owned(), &cancel)
            .unwrap();
        resolver
            .resolve_picked(&"picked".to_owned(), &cancel)
            .unwrap()
            .unwrap();

        assert_eq!(
            handled.redact(
                "proj_key_0123456789 value-of-secret/eng/linear ghp_pat_0123456789abcd \
                 sk-or-picked-0123456789"
            ),
            "[secret:PROJ_KEY] [secret:LINEAR_TOKEN] [secret:internal] [secret:PICKED_KEY]"
        );
        // What nobody asked for was neither read nor kept.
        assert_eq!(
            *store.reads.lock().unwrap(),
            ["db1:proj-key", "db1:pat", "db1:picked"]
        );
        assert_eq!(*manager.asked.lock().unwrap(), ["secret/eng/linear"]);
        for unread in ["app_unread_0123456789", "value-of-secret/eng/other"] {
            assert_eq!(handled.redact(unread), unread);
        }

        // A value read again from a run's cache is still kept.
        let fresh = HandledSecrets::new();
        let cached = SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snap.clone())
            .with_handled_secrets(Arc::clone(&fresh));
        let mut cache = RunSecretsCache::new();
        cache.insert(
            "proj-key".to_owned(),
            SecretString::from("proj_key_cached_0123".to_owned()),
            cached.generation(),
        );
        cached.register_custom_manager(manager.clone());
        cached.resolve_for_execution(1, &mut cache, &cancel);
        assert_eq!(
            handled.redact("proj_key_cached_0123"),
            "proj_key_cached_0123"
        );
        assert_eq!(fresh.redact("proj_key_cached_0123"), "[secret:PROJ_KEY]");

        // A secret changed or deleted keeps its old value until Bruk quits; the new one is kept
        // once read.
        store
            .set(
                "db1:proj-key",
                "label",
                &SecretString::from("proj_key_rotated_0123".to_owned()),
            )
            .unwrap();
        let mut changed = snap;
        changed.records.retain(|rec| rec.id != "pat");
        resolver.update_snapshot(changed);
        resolver.resolve_for_execution(1, &mut RunSecretsCache::new(), &cancel);
        assert_eq!(
            handled.redact("proj_key_0123456789 proj_key_rotated_0123 ghp_pat_0123456789abcd"),
            "[secret:PROJ_KEY] [secret:PROJ_KEY] [secret:internal]"
        );

        // Another Bruk folder's resolver given the same keeps adding to it.
        let other = Arc::new(MemoryStore::new());
        other
            .set(
                "db2:key",
                "label",
                &SecretString::from("other_folder_0123456".to_owned()),
            )
            .unwrap();
        let next = SecretResolver::new(
            other,
            SecretsMetadataSnapshot {
                db_instance_id: "db2".to_owned(),
                records: vec![make_env_record(
                    "key",
                    "OTHER_KEY",
                    EnvScope::Project(1),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                )],
                ..Default::default()
            },
        )
        .with_handled_secrets(Arc::clone(&handled));
        next.resolve_for_execution(1, &mut RunSecretsCache::new(), &cancel);
        assert_eq!(
            handled.redact("other_folder_0123456 proj_key_0123456789"),
            "[secret:OTHER_KEY] [secret:PROJ_KEY]"
        );
    }

    /// What a secret manager reads of its own credentials while resolving (a command manager's
    /// variables) is kept too.
    #[cfg(unix)]
    #[test]
    fn what_a_secret_manager_reads_of_its_own_credentials_is_kept_too() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::TempDir::new().unwrap();
        let script = temp.path().join("vault");
        std::fs::write(&script, "#!/bin/sh\nprintf 'vault_value_0123456789'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(
                "db1:vault-auth",
                "label",
                &SecretString::from("hvs_vault_auth_0123456789".to_owned()),
            )
            .unwrap();
        let snap = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![SecretRecord {
                source: SecretSource::Manager {
                    manager: "vault".to_owned(),
                    reference: "secret/api".to_owned(),
                },
                ..make_env_record(
                    "api",
                    "API_TOKEN",
                    EnvScope::Project(1),
                    Exposure::AgentAndSteps,
                    SecretState::Ready,
                )
            }],
            settings: SecretsSettings {
                command_managers: vec![crate::CommandManagerConfig {
                    id: "vault".to_owned(),
                    name: "Vault".to_owned(),
                    program: script.display().to_string(),
                    args: vec!["{ref}".to_owned()],
                    timeout_secs: 30,
                    auth_env: BTreeMap::from([("VAULT_TOKEN".to_owned(), "vault-auth".to_owned())]),
                    not_found_pattern: None,
                    enabled: true,
                }],
            },
            ..Default::default()
        };
        let resolver = SecretResolver::new(store, snap);

        let run = resolver.resolve_for_execution(
            1,
            &mut RunSecretsCache::new(),
            &CancellationToken::new(),
        );
        assert_eq!(
            run.values["API_TOKEN"].value.expose_secret(),
            "vault_value_0123456789"
        );
        assert_eq!(
            resolver
                .handled_secrets()
                .redact("vault_value_0123456789 hvs_vault_auth_0123456789"),
            "[secret:API_TOKEN] [secret:internal]"
        );
    }
}
