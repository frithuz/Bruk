use super::{
    CancellationToken, Destination, ExposeSecret, PendingOutcome, ProjectDatabase, SecretOrigin,
    SecretRecord, SecretResolver, SecretString, Selection, TwoStoreSecrets,
};
use factory_module_api::secret_provider::*;
use factory_secrets::{
    ChatSecretsCache, CredentialKind, EnvScope, Exposure, InternalPurpose, MemoryStore,
    ProviderRegistry, RunSecretsCache, SecretKind, SecretStore, Sharing,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
};
use tempfile::tempdir;

#[derive(Default)]
struct Vault {
    writes: AtomicUsize,
    reads: AtomicUsize,
    checks: AtomicUsize,
    generation: AtomicU64,
    lost: AtomicBool,
    unsupported: AtomicBool,
    offline: AtomicBool,
    rotated: AtomicBool,
    status: Mutex<Option<MutationStatus>>,
    operations: Mutex<BTreeMap<String, (MutationKind, MutationStatus)>>,
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl Vault {
    fn candidate(reference: &str) -> Candidate {
        Candidate {
            reference: reference.into(),
            item_id: Some("parent".into()),
            label: "Deploy".into(),
            field: Some(if reference == "pin" { "PIN" } else { "Token" }.into()),
        }
    }
    fn commit(
        &self,
        id: &str,
        kind: MutationKind,
        status: MutationStatus,
    ) -> Result<(), ProviderError> {
        self.writes.fetch_add(1, SeqCst);
        assert!(
            self.operations
                .lock()
                .unwrap()
                .insert(id.into(), (kind, status))
                .is_none()
        );
        if let Some(action) = self.during.lock().unwrap().take() {
            action()
        }
        if self.lost.load(SeqCst) {
            Err(ProviderError::UnknownOutcome)
        } else {
            Ok(())
        }
    }
}
impl SecretProvider for Vault {
    fn stores(&self, _: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        use Operation::*;
        let mut write = vec![Stores, Read, Create, Replace, Delete];
        if !self.unsupported.load(SeqCst) {
            write.extend([Find, Status])
        }
        Ok([("work", write), ("team", vec![Read, Find])]
            .into_iter()
            .map(|(id, ops)| Store {
                id: id.into(),
                label: "Same name".into(),
                search: false,
                operations: ops.into_iter().collect(),
                error: None,
            })
            .collect())
    }
    fn read(
        &self,
        _: &ProviderContext,
        _: &str,
        refs: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        self.reads.fetch_add(1, SeqCst);
        Ok(refs
            .iter()
            .rev()
            .map(|r| ReadResult {
                id: r.id.clone(),
                result: match r.reference.as_str() {
                    "pin" => Ok("1234".into()),
                    "missing" => Err(ProviderError::Missing),
                    _ => Ok(if self.rotated.load(SeqCst) {
                        "new"
                    } else {
                        "dev"
                    }
                    .into()),
                },
            })
            .collect())
    }
    fn find(
        &self,
        _: &ProviderContext,
        _: &str,
        r: &FindRequest,
    ) -> Result<FindPage, ProviderError> {
        Ok(FindPage {
            candidates: vec![Self::candidate(&r.query)],
            next_cursor: None,
        })
    }
    fn create(
        &self,
        _: &ProviderContext,
        _: &str,
        r: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        let item = Self::candidate("primary");
        self.commit(
            &r.operation_id,
            MutationKind::Create,
            MutationStatus::Created(item.clone()),
        )?;
        Ok(item)
    }
    fn replace(
        &self,
        _: &ProviderContext,
        _: &str,
        r: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        self.commit(
            &r.operation_id,
            MutationKind::Replace,
            MutationStatus::Succeeded,
        )
    }
    fn delete(&self, _: &ProviderContext, _: &str, r: &DeleteRequest) -> Result<(), ProviderError> {
        assert_eq!(r.item_id, "parent");
        self.commit(
            &r.operation_id,
            MutationKind::Delete,
            MutationStatus::Succeeded,
        )
    }
    fn status(
        &self,
        _: &ProviderContext,
        store: &str,
        r: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        assert_eq!(store, "work");
        self.checks.fetch_add(1, SeqCst);
        let (kind, status) = self.operations.lock().unwrap()[&r.operation_id].clone();
        assert_eq!(kind, r.kind);
        Ok(self.status.lock().unwrap().clone().unwrap_or(status))
    }
}

struct Registry(Arc<Vault>);
impl ProviderRegistry for Registry {
    fn providers(&self) -> Vec<(String, String)> {
        vec![("test.vault".into(), "Vault".into())]
    }
    fn provider(&self, module: &str) -> Option<Arc<dyn SecretProvider>> {
        if module == "test.vault" && !self.0.offline.load(SeqCst) {
            Some(self.0.clone())
        } else {
            None
        }
    }
    fn generation(&self) -> u64 {
        self.0.generation.load(SeqCst)
    }
}
fn setup(db: &ProjectDatabase, vault: &Arc<Vault>) -> SecretResolver {
    let resolver = SecretResolver::new(
        Arc::new(MemoryStore::new()),
        db.build_secrets_metadata_snapshot(&Default::default())
            .unwrap(),
    );
    resolver.set_registry(Arc::new(Registry(vault.clone())));
    resolver
}
fn destination(r: &SecretResolver, store: &str) -> Destination {
    r.destinations()
        .into_iter()
        .find(|d| d.store.id == store)
        .unwrap()
}
fn select(r: &SecretResolver, store: &str, query: &str) -> Selection {
    r.find(
        &destination(r, store),
        FindRequest {
            query: query.into(),
            exact: true,
            cursor: None,
        },
        &CancellationToken::new(),
    )
    .unwrap()
    .candidates
    .remove(0)
}
fn app(name: &str) -> SecretRecord {
    SecretRecord::new_keychain(
        name,
        SecretKind::Env {
            scope: EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            exposure: Exposure::AgentAndSteps,
        },
        0,
    )
}
fn credential() -> SecretRecord {
    SecretRecord::new_keychain(
        "My sign-in",
        SecretKind::Internal {
            purpose: InternalPurpose::Credential {
                credential: CredentialKind::GitHubToken,
            },
        },
        0,
    )
}
fn value() -> SecretString {
    SecretString::from("synthetic-private-9!X4")
}

#[test]
fn linked_fields_protect_their_parent_across_scopes_without_inheriting_ownership() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db.register_project("api", "/work/api", "main", "").unwrap();
    let v = Arc::<Vault>::default();
    let r = setup(&db, &v);
    let work = destination(&r, "work");
    let owner = db
        .create_managed(&r, app("TOKEN"), &work, &value(), None)
        .unwrap();
    assert!(
        db.create_managed(&r, app("token"), &work, &value(), None)
            .is_err()
    );
    assert!(
        db.create_managed(&r, app("DENIED"), &destination(&r, "team"), &value(), None)
            .is_err()
    );
    let pin = db
        .link_secret(&r, credential(), &select(&r, "work", "pin"))
        .unwrap();
    let other = db
        .link_secret(&r, app("OTHER"), &select(&r, "team", "primary"))
        .unwrap();
    assert!(owner.binding.same_item(&pin.binding));
    assert!(!owner.binding.same_item(&other.binding));
    assert_eq!(v.reads.load(SeqCst), 0);
    assert!(db.delete_remote(&r, &owner).is_err());
    assert!(db.delete_remote(&r, &pin).is_err());
    let mut forged = pin.clone();
    forged.binding.origin = SecretOrigin::Managed;
    assert!(db.delete_remote(&r, &forged).is_err());
    assert!(db.replace_managed(&r, &pin, &value(), &[]).is_err());
    assert!(db.replace_managed(&r, &owner, &value(), &[]).is_err());
    assert_eq!(v.writes.load(SeqCst), 1);
    let next = db
        .replace_managed(&r, &owner, &value(), std::slice::from_ref(&pin))
        .unwrap();
    assert_eq!(next.id, owner.id);
    assert!(db.delete_remote(&r, &owner).is_err());
    v.offline.store(true, SeqCst);
    db.remove_local(&r, &next).unwrap();
    assert_eq!(db.get_secret(&pin.id).unwrap(), Some(pin.clone()));
    v.offline.store(false, SeqCst);
    let token = CancellationToken::new();
    assert_eq!(
        r.resolve_internal(&pin.id, &token).unwrap().expose_secret(),
        "1234"
    );
    assert_eq!(
        r.resolve_picked(&pin.id, &token)
            .unwrap()
            .unwrap()
            .expose_secret(),
        "1234"
    );
    let env = r.resolve_for_execution(project.id, &mut RunSecretsCache::new(), &token);
    assert_eq!(env.values.len(), 1);
    assert_eq!(env.values["OTHER"].value.expose_secret(), "dev");
    let renamed = db
        .relink_secret(&r, &pin, &select(&r, "work", "renamed"))
        .unwrap();
    assert_eq!(renamed.id, pin.id);
    assert!(renamed.is_github_token() && renamed.binding.same_item(&pin.binding));
    assert_eq!(renamed.binding.origin, SecretOrigin::Linked);
    db.remove_local(&r, &renamed).unwrap();
    assert_eq!(v.writes.load(SeqCst), 2);
}

#[test]
fn pending_operations_are_checked_by_identity_once_across_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("bruk.db");
    let v = Arc::<Vault>::default();
    v.lost.store(true, SeqCst);
    let pending = {
        let db = ProjectDatabase::open(&path).unwrap();
        let r = setup(&db, &v);
        let record = app("TOKEN");
        let id = record.id.clone();
        assert!(
            db.create_managed(&r, record, &destination(&r, "work"), &value(), None)
                .is_err()
        );
        assert!(r.resolve_picked(&id, &CancellationToken::new()).is_err());
        assert_eq!(v.reads.load(SeqCst), 0);
        assert_eq!(
            r.handled_secrets().redact(value().expose_secret()),
            "[secret:TOKEN]"
        );
        db.get_secret(&id).unwrap().unwrap()
    };
    let db = ProjectDatabase::open(&path).unwrap();
    let r = setup(&db, &v);
    let load = || db.get_secret(&pending.id).unwrap().unwrap();
    assert_eq!(pending, load());
    for (status, expected) in [
        (MutationStatus::Pending, PendingOutcome::Pending),
        (MutationStatus::Unknown, PendingOutcome::Unknown),
    ] {
        *v.status.lock().unwrap() = Some(status);
        db.reconcile_operations(&r).unwrap();
        assert_eq!(load().pending.unwrap().outcome, expected);
        assert!(db.replace_managed(&r, &load(), &value(), &[]).is_err());
    }
    *v.status.lock().unwrap() = None;
    db.reconcile_operations(&r).unwrap();
    db.reconcile_operations(&r).unwrap();
    assert_eq!(v.writes.load(SeqCst), 1);
    assert_eq!(v.checks.load(SeqCst), 3);
    let created = load();
    assert!(created.pending.is_none());
    assert_eq!(created.binding.reference, "primary");
    assert_eq!(created.binding.item_id.as_deref(), Some("parent"));
    assert_eq!(created.binding.origin, SecretOrigin::Managed);
    assert!(db.replace_managed(&r, &created, &value(), &[]).is_err());
    db.reconcile_operations(&r).unwrap();
    assert!(load().pending.is_none());
    assert!(db.delete_remote(&r, &load()).is_err());
    db.reconcile_operations(&r).unwrap();
    assert!(db.list_secrets().unwrap().is_empty());
    assert_eq!(v.writes.load(SeqCst), 3);
    assert_eq!(v.checks.load(SeqCst), 5);
    let bytes = std::fs::read(path).unwrap();
    assert!(!bytes.windows(4).any(|s| s == b"9!X4"));
}

#[test]
fn failure_requires_an_explicit_retry_and_unknown_results_never_authorize_writes() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let v = Arc::<Vault>::default();
    let r = setup(&db, &v);
    v.lost.store(true, SeqCst);
    let work = destination(&r, "work");
    assert!(
        db.create_managed(&r, app("FIRST"), &work, &value(), None)
            .is_err()
    );
    let first = || db.list_secrets().unwrap().remove(0);
    *v.status.lock().unwrap() = Some(MutationStatus::Failed);
    db.reconcile_operations(&r).unwrap();
    assert_eq!(first().pending.unwrap().outcome, PendingOutcome::Failed);
    db.reconcile_operations(&r).unwrap();
    assert_eq!(v.checks.load(SeqCst), 1);
    assert_eq!(v.writes.load(SeqCst), 1);
    assert!(db.replace_managed(&r, &first(), &value(), &[]).is_err());
    let manual = db
        .relink_secret(&r, &first(), &select(&r, "work", "primary"))
        .unwrap();
    assert_eq!(manual.binding.origin, SecretOrigin::Linked);
    assert!(db.delete_remote(&r, &manual).is_err());
    db.remove_local(&r, &manual).unwrap();
    v.unsupported.store(true, SeqCst);
    assert!(
        db.create_managed(&r, app("SECOND"), &work, &value(), None)
            .is_err()
    );
    db.reconcile_operations(&r).unwrap();
    db.abandon_operation(&r, &first()).unwrap();
    assert_eq!(v.writes.load(SeqCst), 3);
    assert_eq!(v.checks.load(SeqCst), 1);
    assert!(db.list_secrets().unwrap().is_empty());
}

#[test]
fn writes_release_the_database_and_cannot_restore_a_concurrently_removed_binding() {
    let db = Arc::new(Mutex::new(ProjectDatabase::open_in_memory().unwrap()));
    let v = Arc::<Vault>::default();
    let r = Arc::new(setup(&db.lock().unwrap(), &v));
    let (other, worker) = (db.clone(), r.clone());
    *v.during.lock().unwrap() = Some(Box::new(move || {
        let reserved = other.try_lock().unwrap().list_secrets().unwrap().remove(0);
        other.remove_local(&worker, &reserved).unwrap()
    }));
    assert!(
        db.create_managed(&r, app("TEST"), &destination(&r, "work"), &value(), None)
            .is_err()
    );
    db.reconcile_operations(&r).unwrap();
    assert!(db.lock().unwrap().list_secrets().unwrap().is_empty());
    assert_eq!(v.writes.load(SeqCst), 1);
    assert_eq!(v.checks.load(SeqCst), 0);
}

#[test]
fn failed_local_commit_preserves_the_intent_for_read_only_recovery() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let v = Arc::<Vault>::default();
    let r = setup(&db, &v);
    db.conn
        .execute_batch(
            "CREATE TRIGGER fail BEFORE UPDATE ON secrets BEGIN SELECT RAISE(ABORT,'test'); END;",
        )
        .unwrap();
    assert!(
        db.create_managed(&r, app("FIRST"), &destination(&r, "work"), &value(), None)
            .is_err()
    );
    let row = db.list_secrets().unwrap().remove(0);
    assert!(row.pending.is_some());
    db.conn.execute_batch("DROP TRIGGER fail").unwrap();
    db.reconcile_operations(&r).unwrap();
    assert!(db.get_secret(&row.id).unwrap().unwrap().pending.is_none());
    assert_eq!(v.writes.load(SeqCst), 1);
    assert_eq!(v.checks.load(SeqCst), 1);
}

#[test]
fn rotation_is_visible_across_turns_and_steps_and_old_queries_are_rejected() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let v = Arc::<Vault>::default();
    let r = setup(&db, &v);
    let stale = select(&r, "work", "pin");
    v.generation.fetch_add(1, SeqCst);
    assert!(db.link_secret(&r, app("FAIL"), &stale).is_err());
    for (name, reference) in [
        ("TOKEN", "primary"),
        ("PIN", "pin"),
        ("COPY", "primary"),
        ("BAD", "missing"),
    ] {
        db.link_secret(&r, app(name), &select(&r, "work", reference))
            .unwrap();
    }
    let mut run = RunSecretsCache::new();
    let mut chat = ChatSecretsCache::new();
    for (rotated, expected) in [(false, "dev"), (true, "new")] {
        v.rotated.store(rotated, SeqCst);
        for cache in [
            &mut run as &mut dyn factory_secrets::SecretsCache,
            &mut chat,
        ] {
            let out = r.resolve_for_execution(1, cache, &CancellationToken::new());
            assert_eq!(out.values["TOKEN"].value.expose_secret(), expected);
            assert_eq!(out.values["COPY"].value.expose_secret(), expected);
            assert_eq!(out.values["PIN"].value.expose_secret(), "1234");
            assert!(out.failures.contains_key("BAD"));
        }
    }
    assert_eq!(v.reads.load(SeqCst), 4);
    assert_eq!(v.writes.load(SeqCst), 0);
    let masked = r.handled_secrets().redact("dev new development");
    assert!(
        !masked.starts_with("dev") && !masked.contains(" new ") && masked.ends_with("development")
    );
    assert!(!format!("{:?}", r.snapshot()).contains("primary"));
    db.confirm_database_cloned().unwrap();
    assert!(db.list_secrets().unwrap().is_empty());
    assert!(db.reconcile_operations(&r).is_err());
}

#[test]
fn local_cleanup_retries_only_the_profiles_own_keychain_item() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let store = Arc::new(MemoryStore::new());
    let r = SecretResolver::new(
        store.clone(),
        db.build_secrets_metadata_snapshot(&Default::default())
            .unwrap(),
    );
    let keychain = destination(&r, "local");
    let created = db
        .create_managed(&r, app("LOCAL"), &keychain, &value(), None)
        .unwrap();
    let saved = db
        .replace_managed(&r, &created, &SecretString::from("abc"), &[])
        .unwrap();
    assert_eq!(
        r.resolve_picked(&saved.id, &CancellationToken::new())
            .unwrap()
            .unwrap()
            .expose_secret(),
        "abc"
    );
    db.mark_missing_keychain_items(&[(created.id.clone(), created.revision)])
        .unwrap();
    assert_eq!(
        db.get_secret(&saved.id).unwrap().unwrap().state,
        factory_secrets::SecretState::Ready
    );
    store.set("other:secret", "Other", &value()).unwrap();
    store.inject_next_delete_error(factory_secrets::SecretError::Locked);
    db.remove_local(&r, &saved).unwrap();
    assert_eq!(db.list_tombstones().unwrap().len(), 1);
    assert_eq!(db.sweep_secret_tombstones(store.as_ref(), true).unwrap(), 1);
    assert_eq!(store.keys(), ["other:secret"]);
    let private = format!("{}:module:sign-in", db.ensure_db_instance_id().unwrap());
    store.set(&private, "Private", &value()).unwrap();
    db.add_tombstone("secret", "other:secret").unwrap();
    db.add_tombstone("module:sign-in", &private).unwrap();
    assert_eq!(db.sweep_secret_tombstones(store.as_ref(), true).unwrap(), 0);
    assert!(store.get(&private).unwrap().is_some());
    assert!(store.get("other:secret").unwrap().is_some());
}
