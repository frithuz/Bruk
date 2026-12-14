# Verifying an interrupted operation

A service can accept a request just before Bruk exits. Repeating it could post the same message
twice. Offer a verifier only when the provider can prove what happened to the original request.
Workflow authors keep the same YAML. A module can omit the verifier and work normally.

## What Bruk can recover

| Work | Evidence available after restart |
|---|---|
| `bruk.gate` | Bruk restores a committed answer, including a request for changes. An unanswered gate still waits. |
| `composite/…` | The saved child machine supplies its declared result once complete. Active children keep their own pending work. |
| `module/…` | A handler may implement `operation_verifier`. OpenRouter model calls currently have no verifier. |
| `bruk.comment` | A tracker may implement `comment_for_operation` and `comment_verifier`. The GitHub and It's a Plan adapters have no exact comment receipt lookup. Text matches are insufficient. |
| `bruk.status` and labels | Unknown. A matching current status cannot prove which request set it or whether every update succeeded. |
| Shell, Git and agent operations | Unknown without a saved result. Process exit, changed files, a branch or an agent transcript alone cannot recover an exact outcome. |

A result already saved by Bruk needs no provider lookup. When an external operation has an
outstanding dispatch, the operator chooses **Recover Run** to check access and look up evidence.
The lookup does no work on the chart's behalf.

## Evidence for one operation

Bruk records an opaque `OperationId` before dispatch. It binds the run, qualified invocation,
attempt, operation and destination. Use the same ID on the original provider request and its durable
receipt. Ensure the reader checks the original account and target, including any service-specific
destination known only to your module. Never store credentials or request bodies in correlation
data or diagnostics. A chart retry receives a different ID.

An `Evidence` contains the receipt's operation ID and a `Verification` outcome.

| Outcome | Evidence required |
|---|---|
| `Completed(output)` | The exact original result object. Include every declared field, including optional ports, with the correct JSON types. A negative answer and a nonzero exit are still completed data. |
| `Failed(error)` | Proof of the original execution error. Return a JSON object with a nonempty `message` and an optional string `code`. A lookup failure says nothing about the original error. |
| `NeverExecuted` | Affirmative evidence the original request never ran, such as a durable rejection before dispatch. An empty search or expired receipt is insufficient. |
| `Unknown` | No lookup support, missing, inaccessible, partial or ambiguous evidence, or a mismatched identity. Returning `Ok(None)` or a lookup error also leaves the operation uncertain. |

Bruk checks the receipt ID and result shape. An operation that reported usage can provide it
with `Evidence::with_usage`. Leave usage off `NeverExecuted`. When information is missing,
return `Ok(None)`. Substituting default outputs can send a guard down the wrong path.

## Example for a chat module

Suppose the [chat handler](step-types.md#register-a-handler) uses a service that records the
request ID with its result. During `execute`, send `request.operation_id` to the service. For a
client supporting `--request-id`, extend the process specification before calling `run`.

```rust
let spec = match request.operation_id {
    Some(id) => spec.with_args(["--request-id".to_owned(), id.to_string()]),
    None => spec,
};
```

Keep the reader separate from the posting client. In this example, `read` is a read-only lookup
of the provider's durable receipts. It returns a `Posted` only for a confirmed post to the
original account and channel. The reader gets neither an execution request nor a module context.

```rust
use factory_module_api::{
    CancelToken, ModuleError,
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use serde_json::json;

struct Posted {
    id: OperationId,
    summary: String,
    message_id: String,
}

struct Receipts<F> {
    read: F,
}

impl<F> OperationVerifier for Receipts<F>
where
    F: Fn(OperationId, &CancelToken) -> Result<Option<Posted>, ModuleError> + Send + Sync,
{
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let Some(post) = (self.read)(id, cancel)? else {
            return Ok(None);
        };
        if post.id != id {
            return Ok(None);
        }
        let output = json!({
            "status": "completed",
            "exit_code": 0,
            "output": post.summary,
            "message_id": post.message_id
        });
        Ok(Some(Evidence::new(post.id, Verification::Completed(output))))
    }
}
```

Give `PostUpdate` a `receipts: Arc<dyn OperationVerifier>` field, supply the reader when
constructing the handler and add this method to its `WorkflowStepHandler` implementation.

```rust
fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
    Some(self.receipts.as_ref())
}
```

For a tracker, override `IssueSourceProvider::comment_for_operation` to send the ID and
`comment_verifier` to expose the reader. Return the original `bruk.comment` result
(`status`, `exit_code` and `output`). The host tests cover
[a lost comment acknowledgement](../../crates/factory-modules/src/issues_tests.rs) and
[module step verification](../../crates/factory-modules/src/steps_tests.rs).

## Offering a verifier from a local module

Add `"operation.verify"` to the package's `features` array. For the Rust SDK, expose
the reader through the trait methods above and start your module with
`factory_module_sdk::run_with_features(module, &["operation.verify"], &[])`.
The SDK registers the IDs that support lookup when the two sides negotiate the feature.
Keep using ordinary execution methods on hosts without it.

For the [direct protocol](protocol.md), return `step_verifiers` or `comment_verifiers`
in `module.init` only for registered handlers with a reader. Bruk sends `step.verify` or
`issues.verify` with exactly two parameters. The `id` is your step type or issue source
ID. The `operation_id` is the same 32-byte array you received in `step.execute` or
`issues.comment_for_operation`. The lookup gets no execution request, environment
token, credential selection or log callback. Do not issue the original write here.

Return `null` for missing evidence. Otherwise return the receipt's own `operation_id`
and `outcome`. A completed step with a text output port named `reference` could return
this outcome inside its receipt.

```json
{"Completed":{"status":"completed","exit_code":0,"output":"Posted","reference":"r-1"}}
```

Use the original workflow output fields, including every declared port. A missing field,
a different operation ID or an unavailable module cannot establish that the first request
failed. Bruk can restart a module automatically, but only **Recover Run** asks for evidence.

## Operator decisions

- **Verified post.** Choose **Recover Run**. If the provider returns the original post and all
  other operations are resolved, choose **Continue**. The chart receives the saved message ID
  through `invoke.onDone` once. Bruk does not post again. A verified execution error follows
  `invoke.onError`. An operation proven never executed can run on continuation.
- **Uncertain post.** Inspect the provider and assess the impact of a duplicate. If repeating
  the action is acceptable, choose **Retry…** for that operation and then **Confirm Retry**.
  Bruk records the decision and gives the replacement a fresh identity. Resolve each uncertain
  operation, including those in other lanes, before choosing **Continue**. Choose **Stop Run**
  if a duplicate is unacceptable. Stopping does not undo work already accepted by the service.
