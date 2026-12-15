//! A checkpoint signs exactly the bytes stored in `body`. A consumer
//! never needs to reserialize untrusted input to verify a signature.
use super::{ProjectDatabase, StorageError};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use factory_workflow_runtime::audit::{Actor, sha256};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

    fn persistent(account: &str) -> Result<Self, StorageError> {
        if !account
            .strip_prefix("signing:")
            .is_some_and(|id| decode::<16>(id).is_some())
        {
            return Err(StorageError::Audit("Invalid signing key reference"));
        }
        let store = factory_secrets::store::audit_secret_store();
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
        self.audit_keychain = true;
    }

    pub(super) fn audit_key(&self) -> Result<&Key, StorageError> {
        if let Some(key) = self.audit_key.get() {
            return Ok(key);
        }
        // Never touch the login Keychain for previews or temporary profiles.
        let persistent =
            self.audit_keychain && self.profile.as_ref().is_some_and(|p| !p.is_fresh());
        let key = if persistent {
            let account: String =
                self.conn
                    .query_row("SELECT account FROM audit_key", [], |r| r.get(0))?;
            match Key::persistent(&account) {
                Ok(key) => key,
                Err(_) => {
                    // Do not silently claim continuity when Keychain is locked.
                    log::warn!("audit.signing temporary_key=true");
                    Key::new(&*Key::generate()?, true)
                }
            }
        } else {
            Key::new(&*Key::generate()?, false)
        };
        Ok(self.audit_key.get_or_init(|| key))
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
