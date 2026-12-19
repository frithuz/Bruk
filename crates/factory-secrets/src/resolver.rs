//! Authorized reads from the active profile. Every caller resolves against a
//! metadata snapshot and releases all database locks before entering a provider.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use secrecy::SecretString;

use factory_types::{ProjectId, current_unix_seconds};

use super::{
    CancellationToken, EnvScope, Exposure, HandledSecrets, KEYCHAIN_MODULE, KeychainModule,
    SecretFailure, SecretId, SecretKind, SecretRecord, SecretRedactor, SecretState, SecretStore,
    SecretsSettings, providers::*,
};
use factory_module_api::secret_provider::*;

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
/// hold the SQLite database lock during provider calls.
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

type ReadValue = Result<SecretString, ProviderError>;

#[derive(Default)]
struct Flight {
    result: Mutex<Option<ReadValue>>,
    cancelled: AtomicBool,
    cv: Condvar,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FlightKey {
    module: String,
    store: String,
    generation: u64,
    epoch: u64,
}

pub fn provider_context(cancel: &CancellationToken) -> ProviderContext {
    ProviderContext::new(cancel.clone(), Instant::now() + Duration::from_secs(30))
}

fn missing(rec: &SecretRecord) -> SecretFailure {
    SecretFailure::NeedsValue {
        secret_id: rec.id.clone(),
        name: rec.name.clone(),
    }
}

fn problem(rec: &SecretRecord, error: ProviderError) -> SecretFailure {
    if error == ProviderError::Cancelled {
        return SecretFailure::Cancelled;
    }
    SecretFailure::Provider {
        secret_id: rec.id.clone(),
        name: rec.name.clone(),
        module: rec.binding.module.clone(),
        error,
    }
}

/// Off-UI-thread secret resolver shared across workflow runs, chat turns, and GitHub sync jobs.
pub struct SecretResolver {
    store: Arc<dyn SecretStore>,
    snapshot: RwLock<Arc<SecretsMetadataSnapshot>>,
    registry: RwLock<Option<Arc<dyn ProviderRegistry>>>,
    generation: AtomicU64,
    single_flight: Mutex<BTreeMap<(FlightKey, String), Arc<Flight>>>,
    active_operations: Mutex<BTreeSet<String>>,
    pending_last_used: Mutex<BTreeMap<SecretId, i64>>,
    pending_needs_value: Mutex<BTreeSet<(SecretId, u64)>>,
    /// Every value read, kept until Bruk quits.
    handled: Arc<HandledSecrets>,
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
            registry: RwLock::new(None),
            generation: AtomicU64::new(1),
            single_flight: Mutex::new(BTreeMap::new()),
            active_operations: Mutex::default(),
            pending_last_used: Mutex::new(BTreeMap::new()),
            pending_needs_value: Mutex::new(BTreeSet::new()),
            handled: HandledSecrets::new(),
        }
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
    /// secrets, a GitHub token, a secret picked for a module, and other credentials. Each stays, even after its secret changes or goes, until Bruk quits.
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

    /// Usage timestamps and the preferred store for future creates do not
    /// change an existing grant. Flushing them must not cancel unrelated reads.
    pub fn update_snapshot(&self, snapshot: SecretsMetadataSnapshot) {
        let mut old = self
            .snapshot
            .write()
            .expect("resolver snapshot lock poisoned");
        if old.db_instance_id != snapshot.db_instance_id
            || old.project_plain_env != snapshot.project_plain_env
            || old.project_excluded_app_secrets != snapshot.project_excluded_app_secrets
            || old.records.len() != snapshot.records.len()
            || old.records.iter().zip(&snapshot.records).any(|(a, b)| {
                a.id != b.id
                    || a.revision != b.revision
                    || a.state != b.state
                    || a.kind != b.kind
                    || a.name != b.name
                    || a.binding != b.binding
                    || a.pending != b.pending
            })
        {
            self.bump_generation();
        }
        *old = Arc::new(snapshot);
    }

    pub fn snapshot(&self) -> Arc<SecretsMetadataSnapshot> {
        Arc::clone(
            &self
                .snapshot
                .read()
                .expect("resolver snapshot lock poisoned"),
        )
    }

    /// Hold this guard from before reserving a mutation through its last local
    /// transaction. A concurrent reconnect must not check a still-live call.
    pub fn claim_operation(&self, id: &str) -> Option<impl Drop + '_> {
        struct Claim<'a>(&'a Mutex<BTreeSet<String>>, String);
        impl Drop for Claim<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap().remove(&self.1);
            }
        }
        self.active_operations
            .lock()
            .unwrap()
            .insert(id.into())
            .then(|| Claim(&self.active_operations, id.into()))
    }

    pub fn set_registry(&self, registry: Arc<dyn ProviderRegistry>) {
        *self.registry.write().unwrap() = Some(registry);
        self.bump_generation();
    }

    fn registry(&self) -> Option<Arc<dyn ProviderRegistry>> {
        self.registry.read().unwrap().clone()
    }

    pub fn provider_generation(&self) -> u64 {
        self.registry().map_or(0, |r| r.generation())
    }

    pub fn provider(&self, module: &str) -> Result<Arc<dyn SecretProvider>, ProviderError> {
        if let Some(reg) = self.registry() {
            return reg.provider(module).ok_or(ProviderError::Unavailable);
        }
        // Before startup, and for isolated headless clients, use the same
        // built-in implementation. Never redirect a missing registration.
        if module == KEYCHAIN_MODULE {
            Ok(Arc::new(KeychainModule::new(
                self.store(),
                self.snapshot().db_instance_id.clone(),
            )))
        } else {
            Err(ProviderError::Unavailable)
        }
    }

    pub fn inventory(&self) -> Vec<(String, String)> {
        self.registry().map_or_else(
            || vec![(KEYCHAIN_MODULE.to_owned(), "Keychain".into())],
            |r| r.providers(),
        )
    }

    pub fn destinations(&self) -> Vec<Destination> {
        let providers = self.inventory();
        let mut out = Vec::new();
        for (module, module_label) in providers {
            if let Ok(stores) = self
                .provider(&module)
                .and_then(|p| p.stores(&provider_context(&CancellationToken::new())))
            {
                out.extend(stores.into_iter().map(|store| Destination {
                    module: module.clone(),
                    module_label: module_label.clone(),
                    store,
                }));
            }
        }
        out
    }

    pub fn authorized_provider(
        &self,
        module: &str,
        store: &str,
        op: Operation,
        ctx: &ProviderContext,
    ) -> Result<(Arc<dyn SecretProvider>, Store), ProviderError> {
        ctx.check()?;
        let p = self.provider(module)?;
        let live = p
            .stores(ctx)?
            .into_iter()
            .find(|s| s.id == store)
            .ok_or(ProviderError::Unavailable)?;
        if let Some(e) = live.error {
            return Err(e);
        }
        if !live.supports(op) {
            return Err(ProviderError::Unsupported);
        }
        ctx.check()?;
        Ok((p, live))
    }

    pub fn find(
        &self,
        dest: &Destination,
        request: FindRequest,
        cancel: &CancellationToken,
    ) -> Result<SelectionPage, String> {
        let search = || -> Result<SelectionPage, ProviderError> {
            let profile = self.snapshot().db_instance_id.clone();
            let generation = (self.generation(), self.provider_generation());
            let ctx = provider_context(cancel);
            request.validate()?;
            let (provider, live) =
                self.authorized_provider(&dest.module, &dest.store.id, Operation::Find, &ctx)?;
            if !request.exact && !live.search {
                return Err(ProviderError::Unsupported);
            }
            let page = provider.find(&ctx, &live.id, &request)?;
            ctx.check()?;
            page.validate(&request, live.supports(Operation::Delete))?;
            if generation != (self.generation(), self.provider_generation()) {
                return Err(ProviderError::Cancelled);
            }
            Ok(SelectionPage {
                candidates: page
                    .candidates
                    .into_iter()
                    .map(|candidate| Selection {
                        destination: dest.clone(),
                        candidate,
                        profile: profile.clone(),
                        generation,
                        cancel: SelectionGuard(Arc::new(cancel.clone())),
                    })
                    .collect(),
                next: page.next_cursor,
            })
        };
        search().map_err(|e| e.to_string())
    }

    pub fn validate_selection(&self, selection: &Selection) -> Result<(), ProviderError> {
        if selection.cancel.0.is_cancelled()
            || selection.profile != self.snapshot().db_instance_id
            || selection.generation != (self.generation(), self.provider_generation())
        {
            return Err(ProviderError::Cancelled);
        }
        Ok(())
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
    pub fn drain_needs_value_downgrades(&self) -> Vec<(SecretId, u64)> {
        let mut guard = self
            .pending_needs_value
            .lock()
            .expect("needs_value lock poisoned");
        std::mem::take(&mut *guard).into_iter().collect()
    }

    // Protect even a late result. Only successful, current reads count as usage.
    fn protect_read(&self, rec: &SecretRecord, value: &SecretString) {
        let label = match rec.kind {
            SecretKind::Env { .. } => rec.name.as_str(),
            SecretKind::Internal { .. } => "internal",
        };
        self.handled.add(label, value);
    }

    fn record_needs_value_downgrade(&self, id: &str, revision: u64) {
        if self
            .pending_needs_value
            .lock()
            .expect("needs_value lock poisoned")
            .insert((id.to_owned(), revision))
        {
            log::info!(target: "bruk::secrets", "secrets.needs_value secret_id={id} reason=keychain_item_missing");
        }
    }

    /// Call on a worker. Only local Keychain values can outlive a step or turn.
    pub fn resolve_for_execution(
        &self,
        project: ProjectId,
        cache: &mut dyn SecretsCache,
        cancel: &CancellationToken,
    ) -> ResolvedSecrets {
        self.resolve_env(project, cache, cancel, |_| true)
    }

    /// A single server's tool list only needs its own substitutions. Avoid touching
    /// unrelated vault entries or prompting for access to other credentials.
    pub fn resolve_for_mcp(
        &self,
        project: ProjectId,
        names: &[String],
        cancel: &CancellationToken,
    ) -> ResolvedSecrets {
        self.resolve_env(project, &mut ChatSecretsCache::new(), cancel, |name| {
            names.iter().any(|n| n.eq_ignore_ascii_case(name))
        })
    }

    fn resolve_env(
        &self,
        project: ProjectId,
        cache: &mut dyn SecretsCache,
        cancel: &CancellationToken,
        needed: impl Fn(&str) -> bool,
    ) -> ResolvedSecrets {
        let current_gen = self.generation();
        let snap = self.snapshot();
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
        for name in target_names.into_iter().filter(|name| needed(name)) {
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

        let records: Vec<_> = records_to_resolve.iter().map(|(_, rec, _)| *rec).collect();
        let results = self.read_authorized(&snap, current_gen, &records, cache, cancel);
        for (name, rec, is_app_scoped) in records_to_resolve {
            match &results[&rec.id] {
                Ok(value) => {
                    out.values.insert(
                        name,
                        ResolvedValue {
                            value: value.clone(),
                            origin: ValueOrigin::Secret {
                                secret_id: rec.id.clone(),
                                is_app_scoped,
                            },
                        },
                    );
                }
                Err(e) => {
                    if matches!(e, SecretFailure::NeedsValue { .. })
                        && rec.state == SecretState::Ready
                    {
                        out.needs_value_downgrades.push(rec.id.clone())
                    }
                    out.failures.insert(name, e.clone());
                }
            }
        }
        for resolved_name in out.values.keys() {
            out.strip_from_child_env.remove(resolved_name);
        }
        out
    }

    /// Only the references selected by the caller's authorization pass get here.
    fn read_authorized(
        &self,
        snap: &SecretsMetadataSnapshot,
        generation: u64,
        records: &[&SecretRecord],
        cache: &mut dyn SecretsCache,
        cancel: &CancellationToken,
    ) -> BTreeMap<String, Result<SecretString, SecretFailure>> {
        let epoch = self.provider_generation();
        // Live handles can be revoked independently of the execution cache.
        let isolated = self.registry().is_none();
        let mut out = BTreeMap::new();
        let mut groups = BTreeMap::<(&str, &str), Vec<&SecretRecord>>::new();
        for &rec in records {
            let b = &rec.binding;
            if snap.records.iter().any(|r| {
                r.pending
                    .as_ref()
                    .is_some_and(|p| p.outcome != PendingOutcome::Failed)
                    && (r.id == rec.id || r.binding.same_item(b))
            }) {
                out.insert(
                    rec.id.clone(),
                    Err(problem(rec, ProviderError::UnknownOutcome)),
                );
            } else if rec.state == SecretState::NeedsValue {
                out.insert(rec.id.clone(), Err(missing(rec)));
            } else if isolated
                && b.is_keychain()
                && let Some(value) = cache.get(&rec.id, generation)
            {
                out.insert(rec.id.clone(), Ok(value));
            } else {
                groups.entry((&b.module, &b.store)).or_default().push(rec)
            }
        }
        for ((module, store), group) in groups {
            let refs: BTreeSet<_> = group.iter().map(|r| r.binding.reference.as_str()).collect();
            let mut values = BTreeMap::new();
            for chunk in refs.into_iter().collect::<Vec<_>>().chunks(MAX_BATCH) {
                let key = FlightKey {
                    module: module.into(),
                    store: store.into(),
                    generation,
                    epoch,
                };
                values.extend(self.read_batch(key, chunk, cancel));
            }
            for rec in group {
                let result = values[&rec.binding.reference].clone();
                if let Ok(v) = &result {
                    self.protect_read(rec, v);
                }
                let result = match result {
                    Ok(v) => Ok(v),
                    Err(ProviderError::Missing) if rec.binding.is_keychain() => {
                        if self.generation() == generation
                            && self.provider_generation() == epoch
                            && !cancel.is_cancelled()
                        {
                            self.record_needs_value_downgrade(&rec.id, rec.revision)
                        }
                        Err(missing(rec))
                    }
                    Err(e) => Err(problem(rec, e)),
                };
                out.insert(rec.id.clone(), result);
            }
        }
        for &rec in records {
            if cancel.is_cancelled() {
                out.insert(rec.id.clone(), Err(SecretFailure::Cancelled));
            } else if generation != self.generation()
                || epoch != self.provider_generation()
                || self.snapshot().db_instance_id != snap.db_instance_id
            {
                out.insert(
                    rec.id.clone(),
                    Err(problem(rec, ProviderError::Unavailable)),
                );
            } else if let Some(Ok(value)) = out.get(&rec.id) {
                self.pending_last_used
                    .lock()
                    .unwrap()
                    .insert(rec.id.clone(), current_unix_seconds());
                if isolated && rec.binding.is_keychain() {
                    cache.insert(rec.id.clone(), value.clone(), generation);
                }
            }
        }
        out
    }

    fn read_batch(
        &self,
        key: FlightKey,
        refs: &[&str],
        cancel: &CancellationToken,
    ) -> BTreeMap<String, ReadValue> {
        let mut mine = Vec::new();
        let mut all = Vec::new();
        let mut pending = self.single_flight.lock().unwrap();
        for &reference in refs {
            let k = (key.clone(), reference.to_owned());
            let entry = pending.entry(k.clone()).or_insert_with(|| {
                let flight = Arc::<Flight>::default();
                mine.push((k, flight.clone()));
                flight
            });
            all.push((reference, entry.clone()));
        }
        drop(pending);
        let ctx = provider_context(cancel);
        if !mine.is_empty() {
            let requests: Vec<_> = mine
                .iter()
                .map(|((_, reference), _)| ReadRequest {
                    id: crate::new_secret_id(),
                    reference: reference.clone(),
                })
                .collect();
            let perform = || -> Result<_, ProviderError> {
                let stale = || {
                    key.generation != self.generation() || key.epoch != self.provider_generation()
                };
                if stale() {
                    return Err(ProviderError::Unavailable);
                }
                let (p, _) =
                    self.authorized_provider(&key.module, &key.store, Operation::Read, &ctx)?;
                if stale() {
                    return Err(ProviderError::Unavailable);
                }
                let results = p.read(&ctx, &key.store, &requests)?;
                ctx.check()?;
                validate_results(&requests, &results)?;
                Ok(results
                    .into_iter()
                    .map(|r| (r.id, r.result.map(|v| SecretString::from(v.into_inner()))))
                    .collect::<BTreeMap<_, _>>())
            };
            // Never strand waiters when an in-process module panics.
            let results = std::panic::catch_unwind(std::panic::AssertUnwindSafe(perform))
                .unwrap_or(Err(ProviderError::Unavailable));
            let mut pending = self.single_flight.lock().unwrap();
            for ((k, flight), request) in mine.into_iter().zip(requests) {
                let value = match &results {
                    Ok(values) => values[&request.id].clone(),
                    Err(e) => Err(*e),
                };
                pending.remove(&k);
                flight
                    .cancelled
                    .store(cancel.is_cancelled(), Ordering::Release);
                *flight.result.lock().unwrap() = Some(value);
                flight.cv.notify_all();
            }
        }
        let mut out = BTreeMap::new();
        for (reference, flight) in all {
            let waiter = flight.clone();
            let _hook = cancel.on_cancel(move || {
                drop(waiter.result.lock().unwrap());
                waiter.cv.notify_all();
            });
            let mut result = flight.result.lock().unwrap();
            while result.is_none() && ctx.check().is_ok() {
                result = flight
                    .cv
                    .wait_timeout(
                        result,
                        ctx.deadline.saturating_duration_since(Instant::now()),
                    )
                    .unwrap()
                    .0;
            }
            let value = result.clone().unwrap_or(Err(ProviderError::Timeout));
            drop(result);
            if matches!(value, Err(ProviderError::Cancelled))
                && ctx.check().is_ok()
                && !cancel.is_cancelled()
            {
                // A cancelled leader cannot cancel other callers. Do not retry
                // provider cancellations or failures on the leader's own behalf.
                if flight.cancelled.load(Ordering::Acquire) {
                    out.extend(self.read_batch(key.clone(), &[reference], cancel));
                    continue;
                }
            }
            out.insert(reference.to_owned(), value);
        }
        out
    }
    pub fn resolve_internal(
        &self,
        id: &SecretId,
        cancel: &CancellationToken,
    ) -> Result<SecretString, SecretFailure> {
        if cancel.is_cancelled() {
            return Err(SecretFailure::Cancelled);
        }
        let current_gen = self.generation();
        let snap = self.snapshot();
        let Some(rec) = snap.find_by_id(id) else {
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
        self.read_authorized(&snap, current_gen, &[rec], &mut NoopSecretsCache, cancel)
            .remove(id)
            .unwrap()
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
        let current_gen = self.generation();
        let snap = self.snapshot();
        let Some(rec) = snap.find_by_id(id) else {
            return Ok(None);
        };
        if !rec.is_pickable() {
            return Err(SecretFailure::StoreUnavailable {
                detail: format!("secret '{}' can't be picked for a module", rec.name),
            });
        }
        self.read_authorized(&snap, current_gen, &[rec], &mut NoopSecretsCache, cancel)
            .remove(id)
            .unwrap()
            .map(Some)
    }
}

#[cfg(test)]
mod flights;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CredentialKind, InternalPurpose, MemoryStore, SecretBinding, Sharing};
    use secrecy::ExposeSecret;
    pub(super) fn make_env_record(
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
            binding: SecretBinding::keychain(id),
            state,
            description: String::new(),
            revision: 0,
            pending: None,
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
                    binding: SecretBinding::keychain("int-pat"),
                    state: SecretState::Ready,
                    description: String::new(),
                    revision: 0,
                    pending: None,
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

        // MCP discovery reads only referenced names, with the same scoping as a turn.
        let discovery = resolver.resolve_for_mcp(
            1,
            &[
                "shared_tok".into(),
                "EXCLUDED_TOK".into(),
                "PROJ_MCP_ONLY".into(),
            ],
            &CancellationToken::new(),
        );
        assert_eq!(discovery.values.len(), 1);
        assert_eq!(
            discovery.values["SHARED_TOK"].value.expose_secret(),
            "proj_val_123456"
        );
        assert!(discovery.failures.is_empty());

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
}
