//! Facts the host can attest to between journal writes. No generic
//! value/metadata bag from a workflow, module or transcript crosses here.
use factory_types::current_unix_millis;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub fn sha256(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: String,
    pub id: String,
    pub source: String,
    pub verification: String,
}

impl Actor {
    pub fn new(kind: &str, id: &str, source: &str, verification: &str) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
            source: source.into(),
            verification: verification.into(),
        }
    }

    pub fn unknown() -> Self {
        Self::new("unknown", "unknown", "unknown", "unknown")
    }

    pub fn service() -> Self {
        Self::new("service", "bruk", "runner", "observed")
    }

    /// Attribute to the effective OS account at decision time. Never trust
    /// $USER or export a machine UUID, account name or home directory.
    #[cfg(target_os = "macos")]
    pub fn local() -> Self {
        let mut host = [0u8; 16];
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        // SAFETY: gethostuuid writes a uuid_t (16 bytes) and only reads
        // the timeout during this call. geteuid has no preconditions.
        if unsafe { libc::gethostuuid(host.as_mut_ptr(), &timeout) } != 0 {
            return Self::unknown();
        }
        let uid = unsafe { libc::geteuid() };
        Self::account(host, uid)
    }

    #[cfg(any(target_os = "macos", test))]
    fn account(host: [u8; 16], uid: u32) -> Self {
        let mut identity = b"bruk.account.v1".to_vec();
        identity.extend_from_slice(&host);
        identity.extend_from_slice(&uid.to_be_bytes());
        Self::new("local", &sha256(identity), "macos.euid", "os_observed")
    }

    #[cfg(not(target_os = "macos"))]
    pub fn local() -> Self {
        Self::unknown()
    }
}

#[derive(Clone, Debug)]
pub struct Observation {
    pub time_ms: i64,
    pub actor: Actor,
    pub action: &'static str,
    pub target: &'static str,
    pub outcome: &'static str,
    pub fields: BTreeMap<&'static str, String>,
}

impl Observation {
    pub fn new(action: &'static str, target: &'static str, outcome: &'static str) -> Self {
        Self {
            time_ms: current_unix_millis(),
            actor: Actor::service(),
            action,
            target,
            outcome,
            fields: BTreeMap::new(),
        }
    }

    pub fn actor(mut self, actor: Actor) -> Self {
        self.actor = actor;
        self
    }

    /// Keys must be fixed by the host. Values are further allowlisted at
    /// the storage boundary, before either signing or delivery.
    pub fn field(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.fields.insert(key, value.into());
        self
    }
}

#[test]
fn local_reference_is_scoped_to_both_account_and_machine() {
    let account = Actor::account([1; 16], 501);
    assert_eq!(account, Actor::account([1; 16], 501));
    assert_ne!(account, Actor::account([1; 16], 502));
    assert_ne!(account, Actor::account([2; 16], 501));
    assert_ne!(account, Actor::unknown());
}
