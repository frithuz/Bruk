//! A checkpoint signs exactly the bytes stored in `body`. A consumer
//! never needs to reserialize untrusted input to verify a signature.
use super::{ProjectDatabase, StorageError};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use factory_workflow_runtime::audit::{Actor, sha256};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use zeroize::Zeroizing;

pub(super) const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub(crate) struct Key {
    signing: SigningKey,
    pub id: String,
    pub temporary: bool,
}

fn encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a String");
    }
    text
}

fn decode<const N: usize>(input: &str) -> Option<[u8; N]> {
    if input.len() != 2 * N || !input.is_ascii() {
        return None;
    }
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&input[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

impl Key {
    pub(super) fn new(seed: &[u8; 32], temporary: bool) -> Self {
        let signing = SigningKey::from_bytes(seed);
        Self {
            id: sha256(signing.verifying_key().as_bytes()),
            signing,
            temporary,
        }
    }

    fn generate() -> Result<Zeroizing<[u8; 32]>, StorageError> {
        let mut seed = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *seed)
            .map_err(|_| StorageError::Audit("Cannot create a signing key"))?;
        Ok(seed)
    }

    fn persistent(
        store: &dyn factory_secrets::SecretStore,
        account: &str,
    ) -> Result<Self, StorageError> {
        if let Some(secret) = store.get(account)? {
            let seed = Zeroizing::new(
                decode(secret.expose_secret()).ok_or(StorageError::Audit("Invalid signing key"))?,
            );
            return Ok(Self::new(&seed, false));
        }
        let seed = Self::generate()?;
        let secret = SecretString::from(encode(&*seed));
        store.set(account, "Bruk workflow evidence signing key", &secret)?;
        Ok(Self::new(&seed, false))
    }

    pub(super) fn sign(&self, value: &impl Serialize) -> Result<Signed, StorageError> {
        let body = serde_json::to_string(value)?;
        let signature: Signature = self.signing.sign(body.as_bytes());
        Ok(Signed {
            body,
            signature: encode(&signature.to_bytes()),
            public_key: encode(self.signing.verifying_key().as_bytes()),
        })
    }
}

impl ProjectDatabase {
    /// Only persistent desktop profiles use the platform secret store.
    /// Memory-only test and demo sessions cannot touch the login Keychain.
    pub fn enable_audit_keychain(&mut self) {
        self.audit_keychain = Some(factory_secrets::store::audit_secret_store());
    }

    pub(in crate::storage) fn audit_signing_account(&self) -> Result<String, StorageError> {
        let account: String = self
            .conn
            .query_row("SELECT account FROM audit_key", [], |r| r.get(0))?;
        if !account
            .strip_prefix("signing:")
            .is_some_and(|id| decode::<16>(id).is_some())
        {
            return Err(StorageError::Audit("Invalid signing key reference"));
        }
        Ok(account)
    }

    pub(super) fn audit_key(&self) -> Result<Arc<Key>, StorageError> {
        if let Some(key) = &*self.audit_key.borrow() {
            return Ok(key.clone());
        }
        let key = if let Some(store) = &self.audit_keychain {
            // Until the user identifies a move vs a copy, never access
            // the source profile's Keychain item.
            if self.check_database_path_change()?.is_some() {
                Key::new(&*Key::generate()?, true)
            } else {
                match Key::persistent(store.as_ref(), &self.audit_signing_account()?) {
                    Ok(key) => key,
                    Err(_) => {
                        log::warn!("audit.signing temporary_key=true");
                        Key::new(&*Key::generate()?, true)
                    }
                }
            }
        } else {
            Key::new(&*Key::generate()?, false)
        };
        let key = Arc::new(key);
        self.audit_key.replace(Some(key.clone()));
        Ok(key)
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    pub format: String,
    pub event_id: String,
    pub project_id: u64,
    pub run_id: String,
    pub sequence: u64,
    pub previous: String,
    pub key_id: String,
    pub time_ms: i64,
    pub recorded_ms: i64,
    pub configuration: String,
    pub actor: Actor,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub fields: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Signed {
    pub body: String,
    pub signature: String,
    pub public_key: String,
}

impl Signed {
    pub(super) fn verify(&self, id: &str) -> bool {
        let (Some(public), Some(signature)) = (decode(&self.public_key), decode(&self.signature))
        else {
            return false;
        };
        sha256(public) == id
            && VerifyingKey::from_bytes(&public).is_ok_and(|key| {
                key.verify_strict(self.body.as_bytes(), &Signature::from_bytes(&signature))
                    .is_ok()
            })
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub event: String,
    pub checkpoint: Signed,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    format: String,
    run_id: String,
    key_id: String,
    first: u64,
    last: u64,
    count: u64,
    pub head: String,
    pub state: String,
    pub outcome: Option<String>,
}

impl Record {
    pub(super) fn create(
        key: &Key,
        event: &Event,
        state: &str,
        outcome: Option<&str>,
    ) -> Result<(String, String), StorageError> {
        let bytes = serde_json::to_string(event)?;
        let head = sha256(&bytes);
        let checkpoint = key.sign(&Checkpoint {
            format: "bruk.checkpoint.v1".into(),
            run_id: event.run_id.clone(),
            key_id: key.id.clone(),
            first: 1,
            last: event.sequence,
            count: event.sequence,
            head: head.clone(),
            state: state.into(),
            outcome: outcome.map(str::to_owned),
        })?;
        Ok((
            serde_json::to_string(&Self {
                event: bytes,
                checkpoint,
            })?,
            head,
        ))
    }

    pub(super) fn verified(input: &str, run: &str, seq: u64) -> Option<(Event, Checkpoint)> {
        let record: Self = serde_json::from_str(input).ok()?;
        let cp: Checkpoint = serde_json::from_str(&record.checkpoint.body).ok()?;
        let event: Event = serde_json::from_str(&record.event).ok()?;
        (cp.format == "bruk.checkpoint.v1"
            && event.format == "bruk.event.v1"
            && cp.first == 1
            && cp.last == seq
            && cp.count == seq
            && event.sequence == seq
            && cp.run_id == run
            && event.run_id == run
            && cp.key_id == event.key_id
            && sha256(&record.event) == cp.head
            && record.checkpoint.verify(&cp.key_id)
            && serde_json::to_string(&record).ok()? == input)
            .then_some((event, cp))
    }
}

#[test]
fn copied_profiles_and_reset_never_reuse_or_delete_the_source_signer() {
    use crate::TwoStoreSecrets;
    let tmp = tempfile::tempdir().unwrap();
    let keys = Arc::new(factory_secrets::MemoryStore::new());
    let open = |name: &str| {
        let mut db = ProjectDatabase::open(tmp.path().join(name)).unwrap();
        db.audit_keychain = Some(keys.clone());
        db
    };
    let source = open("source.db");
    source.ensure_db_instance_id().unwrap();
    let original = source.audit_key().unwrap();
    let src = source.audit_signing_account().unwrap();
    drop(source);
    std::fs::copy(tmp.path().join("source.db"), tmp.path().join("copy.db")).unwrap();
    let other = open("copy.db");
    assert!(other.audit_key().unwrap().temporary);
    assert_eq!(keys.len(), 1);
    other.confirm_database_cloned().unwrap();
    assert_ne!(other.audit_signing_account().unwrap(), src);
    assert_ne!(other.audit_key().unwrap().id, original.id);
    assert_eq!(keys.len(), 2);
    other
        .delete_every_keychain_item(&factory_secrets::MemoryStore::new())
        .unwrap();
    assert_eq!(keys.keys(), [src]);
    let source = open("source.db");
    assert_eq!(source.audit_key().unwrap().id, original.id);
    drop(source);
    std::fs::rename(tmp.path().join("source.db"), tmp.path().join("moved.db")).unwrap();
    let moved = open("moved.db");
    assert!(moved.audit_key().unwrap().temporary);
    moved.confirm_database_moved().unwrap();
    assert_eq!(moved.audit_key().unwrap().id, original.id);
}
