use super::*;
use crate::storage::TwoStoreSecrets;
use factory_secrets::{MemoryStore, store::SecretError};

fn user() -> (TempDir, ProjectDatabase, Arc<MemoryStore>) {
    let (dir, mut db) = database();
    let store = Arc::new(MemoryStore::new());
    db.audit_keychain = Some(store.clone());
    (dir, db, store)
}

fn save(
    db: &ProjectDatabase,
    identity: bool,
    url: Option<&str>,
    value: &str,
) -> Result<AuditPreferences, StorageError> {
    db.save_audit_preferences(1, identity, url.map(str::to_owned), value.to_owned().into())
}

#[test]
fn personal_choices_are_independent_persistent_and_do_not_backfill() {
    let (dir, db, store) = user();
    // No checkout, origin, trust file or organization identity.
    let defaults = db.audit_preferences(1);
    assert!(defaults.editable && !defaults.git_identity && defaults.destination.is_none());
    record(&db).unwrap();
    save(&db, true, None, "").unwrap();
    record(&db).unwrap();
    let local = exported(&db);
    assert_eq!(local.len(), 4);
    assert!(!local[1].contains("Synthetic Author"));
    assert!(local[3].contains("Synthetic Author"));
    assert!(!local[3].contains("secret-command"));
    assert!(db.claim_audit_batch().unwrap().is_none());
    let receiver = Receiver::new();
    let url = Some(receiver.url.as_str());
    save(&db, false, url, "Bearer synthetic-only").unwrap();
    record(&db).unwrap();
    drop(db);
    let mut db = ProjectDatabase::open(dir.path().join("bruk.db")).unwrap();
    db.audit_keychain = Some(store);
    let active = db.audit_preferences(1);
    assert!(active.editable && !active.git_identity);
    assert_eq!(active.destination.as_deref(), url);
    let sent = receiver.collect(&db);
    let file = exported(&db);
    assert_eq!(file[..4], local);
    assert_eq!(sent, file[4..]);
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("personal/2"));
    assert!(!sent.concat().contains("Synthetic Author"));
    assert!(!sent.concat().contains("repository_id"));
    assert!(!file.concat().contains("synthetic-only"));
    assert!(!status(&db).contains("synthetic-only"));
    assert!(status(&db).contains("Receiver accepted 2"));
    save(&db, true, url, "").unwrap();
    record(&db).unwrap();
    assert!(receiver.collect(&db).concat().contains("Synthetic Author"));
    let db_bytes = fs::read(db.path().unwrap()).unwrap();
    assert!(!String::from_utf8_lossy(&db_bytes).contains("synthetic-only"));
}

#[test]
fn personal_delivery_stops_at_consent_changes_and_requires_a_new_key_for_a_new_receiver() {
    let (_dir, db, store) = user();
    let first = Receiver::new();
    let second = Receiver::new();
    let a = Some(first.url.as_str());
    let b = Some(second.url.as_str());
    for (url, token) in [
        (Some("http://external.test/v1/logs"), "Bearer a"),
        (Some("https://secret@external.test/v1/logs"), "Bearer a"),
        (a, ""),
        (a, "Bearer secret\r\nInjected: yes"),
    ] {
        assert!(save(&db, true, url, token).is_err());
    }
    assert!(store.keys().is_empty());
    save(&db, true, a, "Bearer old").unwrap();
    record(&db).unwrap();
    let batch = next(&db);
    assert!(batch.allowed(&db));
    let key = batch.credential();
    assert!(save(&db, false, b, "").is_err());
    assert!(batch.allowed(&db));
    store.inject_next_set_error(SecretError::Locked);
    assert!(save(&db, false, a, "Bearer different").is_err());
    assert!(batch.allowed(&db));
    save(&db, false, a, "").unwrap();
    assert!(!batch.allowed(&db));
    assert!(status(&db).contains("Paused"));
    release(&db);
    assert!(db.claim_audit_batch().unwrap().is_none());
    save(&db, true, a, "Bearer new").unwrap();
    assert!(store.get(&key).unwrap().is_none());
    assert!(!batch.allowed(&db));
    let rotated = next(&db);
    assert_eq!(rotated.records, batch.records);
    let (_, ack) = first.respond(&db, &rotated, "Bearer new", 200, "{}");
    assert!(matches!(ack, Response::Accepted));
    // A lost acknowledgement leaves the original records pending.
    save(&db, true, b, "Bearer synthetic-only").unwrap();
    assert!(!rotated.allowed(&db));
    release(&db);
    record(&db).unwrap();
    assert_eq!(second.collect(&db), exported(&db)[2..]);
    record(&db).unwrap();
    let last = next(&db);
    save(&db, false, None, "").unwrap();
    assert!(!last.allowed(&db));
    assert!(store.get(&last.credential()).unwrap().is_none());
    release(&db);
    record(&db).unwrap();
    assert!(db.claim_audit_batch().unwrap().is_none());
    assert!(status(&db).contains("Paused"));
    assert!(!exported(&db).last().unwrap().contains("Synthetic Author"));
}

#[test]
fn signed_settings_supersede_personal_consent_and_invalid_settings_block_it() {
    let (dir, db, store) = user();
    let receiver = Receiver::new();
    let url = Some(receiver.url.as_str());
    save(&db, true, url, "Bearer personal").unwrap();
    record(&db).unwrap();
    let personal = next(&db);
    let root = dir.path().join("Evidence");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("settings.json"), b"invalid").unwrap();
    assert!(!db.audit_preferences(1).editable);
    assert!(!personal.allowed(&db));
    assert!(save(&db, true, url, "Bearer another").is_err());
    record(&db).unwrap();
    assert!(!exported(&db).last().unwrap().contains("Synthetic Author"));

    let checkout = dir.path().join("checkout");
    enroll(&db, &checkout);
    let mut signed = signed_policy(&receiver.url, 2);
    signed["repositories"][0]["git_identity"] = json!(false);
    install(&db, &signed, 7);
    let prefs = db.audit_preferences(1);
    assert!(!prefs.editable && !prefs.git_identity);
    assert!(prefs.summary.contains("Managed by org@2"));
    assert!(save(&db, true, None, "").is_err());
    assert!(!personal.allowed(&db));
    release(&db);
    record(&db).unwrap();
    let managed = next(&db);
    assert!(managed.allowed(&db));
    assert!(managed.credential().starts_with("logs:"));
    assert!(store.get(&managed.credential()).unwrap().is_none());
    assert!(!managed.records.concat().contains("Synthetic Author"));
    git(
        &checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/other/test",
        ],
    );
    let defaults = db.audit_preferences(1);
    assert!(defaults.editable && defaults.destination.is_none() && !defaults.git_identity);
    assert!(!managed.allowed(&db));
    // A formerly managed run cannot be republished as personal evidence.
    save(&db, true, url, "Bearer personal").unwrap();
    record(&db).unwrap();
    assert!(
        db.audit_status("run")
            .unwrap()
            .summary
            .contains("Organization settings unavailable")
    );
    assert!(!exported(&db).last().unwrap().contains("Synthetic Author"));
}

#[test]
fn personal_receiver_keys_are_isolated_and_retired_on_delete_copy_and_reset() {
    let (dir, db, store) = user();
    let url = "https://example.org/v1/logs";
    save(&db, true, Some(url), "Bearer one").unwrap();
    let other = db
        .register_project("other", dir.path().join("other"), "main", "")
        .unwrap()
        .id;
    assert_eq!(db.audit_configuration(other), "Local only");
    db.save_audit_preferences(
        other,
        false,
        Some(url.into()),
        "Bearer two".to_owned().into(),
    )
    .unwrap();
    let first = settings(&db, 1).personal_credential.unwrap();
    let second = settings(&db, other).personal_credential.unwrap();
    assert_ne!(first, second);
    let workflow_keys = MemoryStore::new();
    db.delete_project(other).unwrap();
    store.inject_next_delete_error(SecretError::Locked);
    db.sweep_secret_tombstones(&workflow_keys, true).unwrap();
    assert!(store.get(&second).unwrap().is_some());
    db.sweep_secret_tombstones(&workflow_keys, true).unwrap();
    assert!(store.get(&second).unwrap().is_none());
    assert_eq!(
        store.get(&first).unwrap().unwrap().expose_secret(),
        "Bearer one"
    );

    let path = db.path().unwrap().to_owned();
    drop(db);
    let copy = dir.path().join("copy.db");
    fs::copy(&path, &copy).unwrap();
    let mut copied = ProjectDatabase::open(copy).unwrap();
    copied.audit_keychain = Some(store.clone());
    assert!(!copied.audit_preferences(1).editable);
    assert!(save(&copied, false, None, "").is_err());
    copied.confirm_database_cloned().unwrap();
    assert_eq!(copied.audit_configuration(1), "Local only");
    save(&copied, false, Some(url), "Bearer copy").unwrap();
    let copy_key = settings(&copied, 1).personal_credential.unwrap();
    let managed = format!(
        "logs:{}:{}",
        copied.ensure_db_instance_id().unwrap(),
        sha256(url)
    );
    store
        .set(&managed, "Managed", &"Bearer managed".to_owned().into())
        .unwrap();
    copied.delete_every_keychain_item(&workflow_keys).unwrap();
    assert!(store.get(&copy_key).unwrap().is_none());
    assert!(store.get(&managed).unwrap().is_some());
    assert!(store.get(&first).unwrap().is_some());
}
