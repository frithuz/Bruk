//! The opaque parts of a secret request never appear in an RPC error.
//! Match the method, store and mutation independently of the transport ID.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use factory_module_api::{CancelToken, Module, secret_provider::*};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{Offer, Peer, RpcError};

pub const FEATURE: &str = "secret.provider.v1";
const MAX_TIMEOUT_MS: u64 = 120_000;

// Serde also accepts singleton objects for unit variants and silently folds
// duplicate operations into a set. The protocol permits unique strings only.
fn operations(value: &Value) -> bool {
    value.as_array().is_some_and(|ops| {
        let mut seen = std::collections::BTreeSet::new();
        ops.iter()
            .all(|op| op.as_str().is_some_and(|s| seen.insert(s)))
    })
}

pub(crate) fn descriptor(raw: &Value) -> Result<ProviderDescriptor, RpcError> {
    let decl: ProviderDescriptor = object(raw)?;
    if !operations(&raw["operations"]) {
        return Err(RpcError::invalid());
    }
    decl.validate().map_err(|_| RpcError::invalid())?;
    Ok(decl)
}

pub(crate) fn read_descriptor<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<ProviderDescriptor>, D::Error> {
    descriptor(&Value::deserialize(input)?)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

fn object<T: DeserializeOwned>(value: &Value) -> Result<T, RpcError> {
    if !value.is_object() {
        return Err(RpcError::invalid());
    }
    T::deserialize(value).map_err(|_| RpcError::invalid())
}

fn permitted(
    decl: &ProviderDescriptor,
    op: Operation,
    store: Option<&str>,
) -> Result<(), ProviderError> {
    decl.validate()?;
    if !decl.operations.contains(&op) {
        return Err(ProviderError::Unsupported);
    }
    if store.is_none() != (op == Operation::Stores)
        || store.is_some_and(|id| {
            id.is_empty()
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
        })
    {
        return Err(ProviderError::Invalid);
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    interaction: Interaction,
    timeout_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Response<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<StatusRequest>,
    result: Result<T, ProviderError>,
}

fn checked<T>(result: Result<T, ProviderError>) -> Result<T, RpcError> {
    result.map_err(|_| RpcError::invalid())
}

/// SDK side. Hold only the registered handler and the negotiated limits.
/// No settings, picker or service handles are attached to these requests.
pub struct Handler {
    descriptor: ProviderDescriptor,
    provider: Arc<dyn SecretProvider>,
}

impl Handler {
    pub fn collect(module: &dyn Module, selected: &Offer) -> Result<Option<Self>, RpcError> {
        match (
            module.manifest().contributions.secret_provider,
            module.secret_provider(),
        ) {
            (None, None) => Ok(None),
            (Some(descriptor), Some(provider))
                if selected.features.iter().any(|f| f == FEATURE) =>
            {
                checked(descriptor.validate())?;
                Ok(Some(Self {
                    descriptor,
                    provider,
                }))
            }
            _ => Err(RpcError::invalid()),
        }
    }

    pub fn descriptor(&self) -> &ProviderDescriptor {
        &self.descriptor
    }

    pub fn dispatch(
        &self,
        method: &str,
        params: Value,
        cancel: &CancelToken,
    ) -> Result<Value, RpcError> {
        let op = match method {
            "secret.stores" => Operation::Stores,
            "secret.read" => Operation::Read,
            "secret.find" => Operation::Find,
            "secret.create" => Operation::Create,
            "secret.replace" => Operation::Replace,
            "secret.delete" => Operation::Delete,
            "secret.status" => Operation::Status,
            _ => return Err(RpcError::unknown()),
        };
        let call: Request = object(&params)?;
        if !(1..=MAX_TIMEOUT_MS).contains(&call.timeout_ms)
            || !params["interaction"].is_string()
            || (op == Operation::Status && !params["request"]["kind"].is_string())
            || (op == Operation::Stores
                && (params.get("store").is_some() || params.get("request").is_some()))
        {
            return Err(RpcError::invalid());
        }
        checked(permitted(&self.descriptor, op, call.store.as_deref()))?;
        let ctx = ProviderContext {
            cancel: cancel.clone(),
            deadline: Instant::now() + Duration::from_millis(call.timeout_ms),
            interaction: call.interaction,
        };
        ctx.check().map_err(|_| RpcError::cancelled())?;
        let store = call.store.as_deref().unwrap_or_default();
        let req = &call.request.unwrap_or(Value::Null);
        let stable = self.descriptor.stable_item_ids;
        let provider = &self.provider;
        let (operation, result) = match op {
            Operation::Stores => {
                let result = provider.stores(&ctx);
                if let Ok(stores) = &result {
                    checked(self.descriptor.validate_stores(stores))?;
                }
                (None, json!(result))
            }
            Operation::Read => {
                let batch = req.as_array().ok_or_else(RpcError::invalid)?;
                if batch.len() > MAX_BATCH || !batch.iter().all(Value::is_object) {
                    return Err(RpcError::invalid());
                }
                let batch =
                    Vec::<ReadRequest>::deserialize(req).map_err(|_| RpcError::invalid())?;
                checked(validate_reads(&batch))?;
                let result = provider.read(&ctx, store, &batch);
                if let Ok(rows) = &result {
                    checked(validate_results(&batch, rows))?;
                }
                (None, json!(result))
            }
            Operation::Find => {
                let req: FindRequest = object(req)?;
                checked(req.validate())?;
                let result = provider.find(&ctx, store, &req);
                if let Ok(page) = &result {
                    checked(page.validate(&req, stable))?;
                }
                (None, json!(result))
            }
            Operation::Create => {
                let req: CreateRequest = object(req)?;
                checked(req.validate())?;
                let result = provider.create(&ctx, store, &req);
                if let Ok(item) = &result {
                    checked(item.validate(stable))?;
                }
                (
                    Some(StatusRequest {
                        kind: MutationKind::Create,
                        operation_id: req.operation_id,
                    }),
                    json!(result),
                )
            }
            Operation::Replace => {
                let req: ReplaceRequest = object(req)?;
                checked(req.validate())?;
                let result = provider.replace(&ctx, store, &req);
                (
                    Some(StatusRequest {
                        kind: MutationKind::Replace,
                        operation_id: req.operation_id,
                    }),
                    json!(result),
                )
            }
            Operation::Delete => {
                let req: DeleteRequest = object(req)?;
                checked(req.validate())?;
                let result = provider.delete(&ctx, store, &req);
                (
                    Some(StatusRequest {
                        kind: MutationKind::Delete,
                        operation_id: req.operation_id,
                    }),
                    json!(result),
                )
            }
            Operation::Status => {
                let req: StatusRequest = object(req)?;
                checked(req.validate())?;
                let result = provider.status(&ctx, store, &req);
                if let Ok(status) = &result {
                    checked(status.validate(&req, stable))?;
                }
                (Some(req), json!(result))
            }
        };
        ctx.check().map_err(|_| RpcError::cancelled())?;
        let mut reply = json!({"result":result});
        if let Some(store) = call.store {
            reply["store"] = store.into();
        }
        if let Some(operation) = operation {
            reply["operation"] = json!(operation);
        }
        Ok(reply)
    }
}

// Discovery allows both unordered operation sets and omitted access errors.
// Check these shapes on the wire before accepting deserialized Store records.
fn discovery_shape(raw: &Value) -> bool {
    if raw.get("store").is_some() || raw.get("operation").is_some() {
        return false;
    }
    let result = &raw["result"];
    result["Err"].is_string()
        || result["Ok"].as_array().is_some_and(|stores| {
            stores.len() <= MAX_BATCH
                && stores.iter().all(|s| {
                    operations(&s["operations"]) && (s["error"].is_null() || s["error"].is_string())
                })
        })
}

/// Host side. Construct a fresh handler after each successful negotiation.
/// The live registry checks grants and per-store operations before dispatch.
pub struct RemoteProvider {
    peer: Peer,
    descriptor: ProviderDescriptor,
}

impl RemoteProvider {
    pub fn new(peer: Peer, descriptor: ProviderDescriptor) -> Self {
        Self { peer, descriptor }
    }

    fn call<T: DeserializeOwned + Serialize>(
        &self,
        ctx: &ProviderContext,
        op: Operation,
        store: Option<&str>,
        request: Option<Value>,
        operation: Option<StatusRequest>,
    ) -> Result<T, ProviderError> {
        permitted(&self.descriptor, op, store)?;
        ctx.check()?;
        let timeout = ctx
            .deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(MAX_TIMEOUT_MS));
        let request = Request {
            timeout_ms: (timeout.as_millis() as u64).max(1),
            interaction: ctx.interaction,
            store: store.map(str::to_owned),
            request,
        };
        let method = match op {
            Operation::Stores => "secret.stores",
            Operation::Read => "secret.read",
            Operation::Find => "secret.find",
            Operation::Create => "secret.create",
            Operation::Replace => "secret.replace",
            Operation::Delete => "secret.delete",
            Operation::Status => "secret.status",
        };
        let write = matches!(
            op,
            Operation::Create | Operation::Replace | Operation::Delete
        );
        let invalid = if write {
            ProviderError::UnknownOutcome
        } else {
            ProviderError::Invalid
        };
        let raw = self
            .peer
            .call(method, json!(request), &ctx.cancel, timeout)
            .map_err(|error| {
                if write {
                    ProviderError::UnknownOutcome
                } else if ctx.cancel.is_cancelled() {
                    ProviderError::Cancelled
                } else if error == RpcError::timeout() {
                    ProviderError::Timeout
                } else {
                    ProviderError::Unavailable
                }
            })?;
        ctx.check().map_err(|err| {
            if write {
                ProviderError::UnknownOutcome
            } else {
                err
            }
        })?;
        let reply: Response<T> = object(&raw).map_err(|_| invalid)?;
        // Reject positional arrays, extra fields and unit-variant aliases.
        // Sets in store descriptions are unordered, so validate their shape separately.
        if reply.store.as_deref() != store
            || reply.operation != operation
            || if op == Operation::Stores {
                !discovery_shape(&raw)
            } else {
                raw != json!(reply)
            }
        {
            return Err(invalid);
        }
        match reply.result {
            Err(
                ProviderError::Cancelled
                | ProviderError::Timeout
                | ProviderError::Unavailable
                | ProviderError::Invalid,
            ) if write => Err(ProviderError::UnknownOutcome),
            value => value,
        }
    }
}

fn mutation(kind: MutationKind, id: &str) -> Option<StatusRequest> {
    Some(StatusRequest {
        kind,
        operation_id: id.to_owned(),
    })
}

impl SecretProvider for RemoteProvider {
    fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        let stores: Vec<Store> = self.call(ctx, Operation::Stores, None, None, None)?;
        self.descriptor.validate_stores(&stores)?;
        Ok(stores)
    }
    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        validate_reads(requests)?;
        let results: Vec<ReadResult> = self.call(
            ctx,
            Operation::Read,
            Some(store),
            Some(json!(requests)),
            None,
        )?;
        validate_results(requests, &results)?;
        Ok(results)
    }
    fn find(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &FindRequest,
    ) -> Result<FindPage, ProviderError> {
        request.validate()?;
        let page: FindPage = self.call(
            ctx,
            Operation::Find,
            Some(store),
            Some(json!(request)),
            None,
        )?;
        page.validate(request, self.descriptor.stable_item_ids)?;
        Ok(page)
    }
    fn create(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        request.validate()?;
        let item: Candidate = self.call(
            ctx,
            Operation::Create,
            Some(store),
            Some(json!(request)),
            mutation(MutationKind::Create, &request.operation_id),
        )?;
        item.validate(self.descriptor.stable_item_ids)
            .map_err(|_| ProviderError::UnknownOutcome)?;
        Ok(item)
    }
    fn replace(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        self.call(
            ctx,
            Operation::Replace,
            Some(store),
            Some(json!(request)),
            mutation(MutationKind::Replace, &request.operation_id),
        )
    }
    fn delete(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &DeleteRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        self.call(
            ctx,
            Operation::Delete,
            Some(store),
            Some(json!(request)),
            mutation(MutationKind::Delete, &request.operation_id),
        )
    }
    fn status(
        &self,
        ctx: &ProviderContext,
        store: &str,
        request: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        request.validate()?;
        let status: MutationStatus = self.call(
            ctx,
            Operation::Status,
            Some(store),
            Some(json!(request)),
            Some(request.clone()),
        )?;
        status.validate(request, self.descriptor.stable_item_ids)?;
        Ok(status)
    }
}
