//! A vault module offers destinations for storing and linking secrets. Since API 0.11.
//! Only a person invoking a settings action may start authentication. Never prompt
//! from any of these methods, including when using a retained module context.

use crate::{CancelToken, secret::SecretString};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt, time::Instant};

pub const VERSION: u32 = 1;
pub const MAX_BATCH: usize = 256;
pub const MAX_PAGE: usize = 50;
pub const MAX_REFERENCE: usize = 2048;
pub const MAX_VALUE: usize = 65536;

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Stores,
    Read,
    Find,
    Create,
    Replace,
    Delete,
    Status,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderDescriptor {
    pub version: u32,
    pub operations: BTreeSet<Operation>,
    /// Every candidate identifies the parent independently of the field.
    pub stable_item_ids: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    /// Non-secret and stable across renames. Different accounts must have different IDs.
    pub id: String,
    pub label: String,
    pub operations: BTreeSet<Operation>,
    /// In addition to exact lookup, supports paged search.
    pub search: bool,
    /// None when accessible. Report Locked or SignInRequired rather than prompting.
    pub error: Option<ProviderError>,
}

#[derive(Clone, Debug)]
pub struct ProviderContext {
    pub cancel: CancelToken,
    pub deadline: Instant,
    pub interaction: Interaction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interaction {
    NonInteractive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ProviderError {
    #[error("Unlock the secret store.")]
    Locked,
    #[error("Sign in to the secret store in Settings › Modules.")]
    SignInRequired,
    #[error("The secret store denied access.")]
    Denied,
    #[error("The vault item or field is missing.")]
    Missing,
    #[error("Reconnect the secret store in Settings › Modules.")]
    Unavailable,
    #[error("The write could not be confirmed. Inspect the vault before continuing.")]
    UnknownOutcome,
    #[error("The secret store does not support this operation.")]
    Unsupported,
    #[error("The operation was cancelled.")]
    Cancelled,
    #[error("The secret store took too long to respond.")]
    Timeout,
    #[error("The secret store request or response is invalid.")]
    Invalid,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// Canonical opaque field locator. Must not confer access or contain credentials.
    pub reference: String,
    /// Stable for the parent across all fields, aliases and renames in this store.
    pub item_id: Option<String>,
    pub label: String,
    pub field: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub id: String,
    pub reference: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadResult {
    pub id: String,
    pub result: Result<SecretString, ProviderError>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindRequest {
    pub query: String,
    pub exact: bool,
    pub cursor: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindPage {
    pub candidates: Vec<Candidate>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    pub operation_id: String,
    /// Fresh Bruk key. Never overwrite an existing item by matching its label.
    pub item_key: String,
    pub label: String,
    pub value: SecretString,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceRequest {
    pub operation_id: String,
    pub reference: String,
    pub value: SecretString,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteRequest {
    pub operation_id: String,
    pub item_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationKind {
    Create,
    Replace,
    Delete,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusRequest {
    pub operation_id: String,
    pub kind: MutationKind,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MutationStatus {
    Created(Candidate),
    Succeeded,
    Failed,
    Pending,
    Unknown,
}

/// One handler per module. Return a typed failure, never provider error text.
/// Mutations must report UnknownOutcome whenever commit is possible but unproven.
pub trait SecretProvider: Send + Sync {
    fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError>;
    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError>;
    fn find(
        &self,
        _ctx: &ProviderContext,
        _store: &str,
        _request: &FindRequest,
    ) -> Result<FindPage, ProviderError> {
        Err(ProviderError::Unsupported)
    }
    fn create(
        &self,
        _ctx: &ProviderContext,
        _store: &str,
        _request: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        Err(ProviderError::Unsupported)
    }
    fn replace(
        &self,
        _ctx: &ProviderContext,
        _store: &str,
        _request: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }
    fn delete(
        &self,
        _ctx: &ProviderContext,
        _store: &str,
        _request: &DeleteRequest,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }
    /// Query the outcome by original operation ID in this destination. Never write,
    /// retry, or infer ownership from a label.
    fn status(
        &self,
        _ctx: &ProviderContext,
        _store: &str,
        _request: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

macro_rules! hide_payload {
    ($($ty:ty),+) => {
        $(impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($ty), "(<redacted>)"))
            }
        })+
    };
}
hide_payload!(
    Candidate,
    ReadRequest,
    FindRequest,
    FindPage,
    CreateRequest,
    ReplaceRequest,
    DeleteRequest
);

impl ProviderContext {
    pub fn new(cancel: CancelToken, deadline: Instant) -> Self {
        Self {
            cancel,
            deadline,
            interaction: Interaction::NonInteractive,
        }
    }
    pub fn check(&self) -> Result<(), ProviderError> {
        if self.cancel.is_cancelled() {
            Err(ProviderError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(ProviderError::Timeout)
        } else {
            Ok(())
        }
    }
}

fn require(condition: bool) -> Result<(), ProviderError> {
    condition.then_some(()).ok_or(ProviderError::Invalid)
}
fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.contains(char::is_control)
}
fn label(value: &str) -> bool {
    text(value, 512)
}
fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}
fn locator(value: &str) -> bool {
    text(value, MAX_REFERENCE)
        && !["https://", "http://", "data:", "bearer "]
            .iter()
            .any(|prefix| value.trim_start().to_ascii_lowercase().starts_with(prefix))
}
fn valid_value(value: &SecretString) -> bool {
    !value.is_empty() && value.expose().len() <= MAX_VALUE && !value.expose().contains('\0')
}

impl ProviderDescriptor {
    pub fn new(operations: impl IntoIterator<Item = Operation>, stable_item_ids: bool) -> Self {
        Self {
            version: VERSION,
            operations: operations.into_iter().collect(),
            stable_item_ids,
        }
    }
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(
            self.version == VERSION
                && self.operations.contains(&Operation::Stores)
                && self.operations.contains(&Operation::Read)
                && (!self.operations.contains(&Operation::Delete) || self.stable_item_ids),
        )
    }
    pub fn validate_stores(&self, stores: &[Store]) -> Result<(), ProviderError> {
        self.validate()?;
        let mut ids = BTreeSet::new();
        require(
            stores.len() <= MAX_BATCH
                && stores.iter().all(|s| {
                    valid_id(&s.id)
                        && ids.insert(&s.id)
                        && label(&s.label)
                        && s.operations.is_subset(&self.operations)
                        && s.supports(Operation::Read)
                        && (!s.search || s.supports(Operation::Find))
                }),
        )
    }
}
impl Store {
    pub fn supports(&self, op: Operation) -> bool {
        self.operations.contains(&op)
    }
}

impl Candidate {
    pub fn validate(&self, stable_item_ids: bool) -> Result<(), ProviderError> {
        require(
            locator(&self.reference)
                && label(&self.label)
                && self.item_id.as_deref().map_or(!stable_item_ids, locator)
                && self.field.as_deref().is_none_or(label),
        )
    }
}

pub fn validate_reads(requests: &[ReadRequest]) -> Result<(), ProviderError> {
    let mut ids = BTreeSet::new();
    require(
        !requests.is_empty()
            && requests.len() <= MAX_BATCH
            && requests
                .iter()
                .all(|r| valid_id(&r.id) && ids.insert(&r.id) && locator(&r.reference)),
    )
}
pub fn validate_results(
    requests: &[ReadRequest],
    results: &[ReadResult],
) -> Result<(), ProviderError> {
    validate_reads(requests)?;
    let mut waiting = requests.iter().map(|r| &r.id).collect::<BTreeSet<_>>();
    require(
        results.len() == requests.len()
            && results
                .iter()
                .all(|r| waiting.remove(&r.id) && r.result.as_ref().map_or(true, valid_value)),
    )
}

impl FindRequest {
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(
            text(&self.query, MAX_REFERENCE)
                && self
                    .cursor
                    .as_ref()
                    .is_none_or(|c| !self.exact && text(c, MAX_REFERENCE)),
        )
    }
}

impl FindPage {
    pub fn validate(
        &self,
        request: &FindRequest,
        stable_item_ids: bool,
    ) -> Result<(), ProviderError> {
        let limit = if request.exact { 1 } else { MAX_PAGE };
        let mut refs = BTreeSet::new();
        require(
            self.candidates.len() <= limit
                && self.next_cursor.as_ref().is_none_or(|c| {
                    !request.exact && text(c, MAX_REFERENCE) && Some(c) != request.cursor.as_ref()
                })
                && self
                    .candidates
                    .iter()
                    .all(|c| refs.insert(&c.reference) && c.validate(stable_item_ids).is_ok()),
        )
    }
}

impl CreateRequest {
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(
            valid_id(&self.operation_id)
                && valid_id(&self.item_key)
                && label(&self.label)
                && valid_value(&self.value),
        )
    }
}

impl ReplaceRequest {
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(
            valid_id(&self.operation_id) && locator(&self.reference) && valid_value(&self.value),
        )
    }
}

impl DeleteRequest {
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(valid_id(&self.operation_id) && locator(&self.item_id))
    }
}

impl StatusRequest {
    pub fn validate(&self) -> Result<(), ProviderError> {
        require(valid_id(&self.operation_id))
    }
}

impl MutationStatus {
    pub fn validate(
        &self,
        request: &StatusRequest,
        stable_item_ids: bool,
    ) -> Result<(), ProviderError> {
        match self {
            Self::Created(item) if request.kind == MutationKind::Create => {
                item.validate(stable_item_ids)
            }
            Self::Created(_) => Err(ProviderError::Invalid),
            Self::Succeeded => require(request.kind != MutationKind::Create),
            Self::Failed | Self::Pending | Self::Unknown => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApiVersion, ModuleId, ModuleManifest};
    use Operation::*;

    struct Reader;
    impl SecretProvider for Reader {
        fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
            ctx.check()?;
            Ok(vec![Store {
                id: "work".into(),
                label: "Work".into(),
                operations: [Read].into(),
                search: false,
                error: None,
            }])
        }
        fn read(
            &self,
            ctx: &ProviderContext,
            _: &str,
            requests: &[ReadRequest],
        ) -> Result<Vec<ReadResult>, ProviderError> {
            ctx.check()?;
            Ok(requests
                .iter()
                .map(|r| ReadResult {
                    id: r.id.clone(),
                    result: Err(ProviderError::Missing),
                })
                .collect())
        }
    }
    fn context() -> ProviderContext {
        ProviderContext::new(
            CancelToken::new(),
            Instant::now() + std::time::Duration::from_secs(3),
        )
    }
    #[test]
    fn only_a_valid_declaration_on_a_recent_module_can_offer_a_store() {
        let manifest = ModuleManifest::new(ModuleId::new("my.vault").unwrap(), "Vault", "1");
        let mut descriptor = ProviderDescriptor::new([Stores, Read, Delete], false);
        assert!(descriptor.validate().is_err());
        descriptor.stable_item_ids = true;
        let good = manifest.with_secret_provider(descriptor.clone());
        good.validate().unwrap();
        assert!(!good.contributions.is_empty());
        assert!(
            good.with_api_version(ApiVersion::new(0, 10))
                .validate()
                .is_err()
        );
        descriptor.operations.remove(&Read);
        assert!(descriptor.validate().is_err());
        descriptor.operations.insert(Read);
        descriptor.version += 1;
        assert!(descriptor.validate().is_err());
    }
    #[test]
    fn read_only_providers_can_narrow_operations_and_never_need_mutations() {
        let ctx = context();
        let decl = ProviderDescriptor::new([Stores, Read], false);
        let mut stores = Reader.stores(&ctx).unwrap();
        decl.validate_stores(&stores).unwrap();
        stores.push(stores[0].clone());
        assert!(decl.validate_stores(&stores).is_err());
        stores[1].id = "other".into();
        stores[1].operations.insert(Create);
        assert!(decl.validate_stores(&stores).is_err());
        let request = CreateRequest {
            operation_id: "op".into(),
            item_key: "key".into(),
            label: "An item".into(),
            value: "pin".into(),
        };
        assert_eq!(
            Reader.create(&ctx, "work", &request),
            Err(ProviderError::Unsupported)
        );
        assert!(!format!("{request:?}").contains("pin"));
        let request = ReadRequest {
            id: "1".into(),
            reference: "hidden".into(),
        };
        assert!(!format!("{request:?}").contains("hidden"));
        let requests = [request];
        let results = Reader.read(&ctx, "work", &requests).unwrap();
        validate_results(&requests, &results).unwrap();
        assert!(validate_results(&requests, &[]).is_err());
        assert!(
            validate_results(
                &requests,
                &[ReadResult {
                    id: "2".into(),
                    result: Ok("p".into())
                }]
            )
            .is_err()
        );
        ctx.cancel.cancel();
        assert_eq!(Reader.stores(&ctx), Err(ProviderError::Cancelled));
    }
    #[test]
    fn recovery_requires_evidence_matching_the_mutation_kind() {
        let mut request = StatusRequest {
            kind: MutationKind::Create,
            operation_id: "op".into(),
        };
        let mut item = Candidate {
            reference: "opaque".into(),
            item_id: None,
            label: "Work".into(),
            field: Some("Field".into()),
        };
        assert!(MutationStatus::Succeeded.validate(&request, true).is_err());
        assert!(
            MutationStatus::Created(item.clone())
                .validate(&request, true)
                .is_err()
        );
        item.item_id = Some("parent".into());
        let status = MutationStatus::Created(item);
        status.validate(&request, true).unwrap();
        request.kind = MutationKind::Delete;
        assert!(status.validate(&request, true).is_err());
        MutationStatus::Succeeded.validate(&request, true).unwrap();
    }
}
