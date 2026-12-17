# Secret providers

A provider lets people [save or link a secret](../projects/secrets.md) in a store
they choose. One module can expose multiple accounts or vaults. Bruk keeps a
profile-local binding from its secret ID to your module, store and opaque field
reference. It handles project overrides, sharing, expiry, credential eligibility
and picker permissions. Your module owns account setup and vault behavior.

## Try the offline provider

Start with the [Rust example](../../examples/native-module/examples/vault.rs),
its [package manifest](../../examples/native-module/vault/module.json) and its
[conformance scenario](../../examples/native-module/vault/scenario.json).
In a Bruk checkout with the JavaScript dependencies installed, run the example
independently of Bruk.

```sh
out=$(mktemp -d)
python3 examples/native-module/package.py --example vault "$out"
node scripts/module-conformance.mjs "$out/acme.vault" \
  --scenario examples/native-module/vault/scenario.json
```

For a desktop test, install the ZIP in a disposable profile. Try a new item in
**Work** and an exact link to `deploy/pin` in **Shared**. The
[fixture controls](../../examples/native-module/vault/README.md) simulate
rotation, missing or locked items, delayed reads and a process exit between
committing a write and acknowledging it. Use synthetic credentials throughout.

## Declare the provider

Use module API 0.11 or later. Add `secret.provider.v1` to **both** `features`
and `required_features` in the package and the hello response. Include the
following object in `manifest.contributions` and repeat it in the `module.init`
result. This read-only example lets people link an existing field.

```json
{
  "secret_provider": {
    "version": 1,
    "operations": ["stores", "read", "find"],
    "stable_item_ids": true
  }
}
```

In Rust use `ModuleManifest::with_secret_provider` with a
`ProviderDescriptor`. Return your handler from `Module::secret_provider`
and pass the feature in both lists to `factory_module_sdk::run_with_features`.
The SDK exports the [provider API](../../crates/factory-module-api/src/secret_provider.rs)
under `api::secret_provider`. Bruk reserves `bruk.keychain` for the built-in provider.

Declare only the operations you implement. The profile's approval covers
individual operations. Adding write or delete access requires a new review.
Each live destination may narrow the declaration. Registration does not read
a vault or grant the module access to other secrets. **A chosen provider handles
plaintext.** A native program runs with the user's OS privileges, so package
review and trust in the developer matter.

## Store and item identity

Return the same non-secret store ID across renames and restarts. Assign a
different ID to every distinct account or destination. IDs are 1 to 256 ASCII
letters, digits or `_.:-`. A changed default affects future choices only.

Return a `Candidate` from creation and one per exact field in a lookup.

```json
{
  "reference": "deploy/token",
  "item_id": "deploy",
  "label": "Deploy",
  "field": "Token"
}
```

- `reference` is the canonical locator used for reading or replacing that
  field. Canonicalize aliases inside the provider. Never include a credential
  or bearer link. Bruk treats the string as opaque.
- `item_id` identifies the parent within this store independently of its label
  or field. Keep it stable across renames. For example, `deploy/pin` also
  belongs to `deploy`. Require that identity on **every** candidate when
  declaring `stable_item_ids`. Set it to `null` when unavailable and omit
  delete support.
- Use safe human-readable labels. Use `null` for a missing field label.
  Keep names free of secret fragments. Labels are limited to 512 bytes.
  Item IDs and field references are limited to 2,048 bytes.

A managed binding comes from a confirmed creation. Selecting a candidate by
hand always creates a link, even when recovering a lost reply. Multiple links
can point to one item. Bruk warns before replacing a managed value that has
known dependents and blocks remote deletion while another binding in this
profile uses the parent. This protection cannot cover other profiles or apps.
Unlinking or removing a binding locally leaves the vault and the ownership
of surviving links unchanged.

## Handle requests

See the [wire examples](../../protocol/1.0/examples/secret-provider.ndjson)
and [JSON schema](../../protocol/1.0/rpc.schema.json). Each method below takes
`interaction: "non_interactive"` and a remaining `timeout_ms` of 1 to 120,000.
Except for discovery, include `store` and put the method's argument in
`request`. Observe `ProviderContext.cancel` and `deadline`, including during
network waits. Disconnection revokes the handler.

| Method | Request and result |
| --- | --- |
| `secret.stores` | Required. Return at most 256 destinations with ID, label, supported operations, `search` and optional access error. List metadata without reading items. |
| `secret.read` | Required. Accept 1 to 256 entries with unique `id` and precise `reference`. Return one `{id, result}` per entry, in any order. Each result is `{"Ok":"value"}` or `{"Err":"missing"}`, for example. Fetch the current value on each call. |
| `secret.find` | For `exact: true`, resolve `query` to at most one candidate. With `search: true`, also accept `exact: false` and an optional opaque `cursor`. Return at most 50 candidates and a fresh `next_cursor`, or `null` at the end. Never return a value. |
| `secret.create` | Use the new `item_key`, `label` and protected `value` to create a fresh item. Return its candidate. Never overwrite a same-named item. |
| `secret.replace` | Update the existing `reference` with the supplied `value`. Return `null` on success. |
| `secret.delete` | Delete by stable parent `item_id` only. Requires `stable_item_ids: true`. Return `null` on success. |
| `secret.status` | Read a receipt for the original `operation_id` and `kind` (`create`, `replace` or `delete`). Works independently of lookup. Never accept a value, mutate or prompt here. |

For an RPC success, return an object with a `result` containing exactly one
of `Ok` or `Err`. Echo the requested store. For mutations and status, also
echo the original operation ID and kind under `operation`. For example, the
following JSON-RPC result confirms an earlier creation.

```json
{
  "store": "work",
  "operation": {"operation_id": "first", "kind": "create"},
  "result": {"Ok": {"created": {
    "reference": "deploy/token", "item_id": "deploy", "label": "Deploy", "field": "Token"
  }}}
}
```

Use the typed failures `locked`, `sign_in_required`, `denied`, `missing`,
`unavailable`, `unknown_outcome`, `unsupported`, `cancelled`, `timeout` and
`invalid`. Don't return upstream error text. Use `SecretString` for nonempty
values of at most 65,536 bytes without NUL. Keep entire replies within the
[protocol frame limit](protocol.md).

## Recover uncertain writes

Create, replace and delete each receive a fresh `operation_id`. Record
receipts durably against the store, kind and ID. If commit is possible but
unconfirmed, report `unknown_outcome`. After a restart or reconnect Bruk
can query `status` on the original destination. A check receives no value.

| Outcome | What to return | What Bruk can do |
| --- | --- | --- |
| Confirmed success | `{"created": candidate}` for creation, `"succeeded"` for replace or delete | Apply the confirmed change once. Only a proven creation grants managed ownership. |
| Confirmed failure | `"failed"` | Offer the user a fresh attempt. |
| Pending | `"pending"` | Keep affected work on hold. |
| Unknown | `"unknown"` | Offer inspection and local abandonment. |

Without status support, the user can inspect the vault and abandon the
operation locally. Abandonment makes no claim about the remote result. If
lookup is available the person can choose a field to link. Never infer a
receipt from a name or automatically repeat an uncertain write.

## Sign-in and privacy

Offer [private input or a browser action](settings-panes.md#private-sign-in-actions)
in Settings › Modules. Only a deliberate user action may start authentication.
Keep registration offline. If authentication is needed during discovery,
reads or recovery, return a locked or signed-out status. With `Capability::Secrets`, store private credentials under
your own names through `ctx.secrets()` in the profile's OS store. A provider
cannot call `get_picked`, even through a retained context.

Keep values, private input, raw frames, references, queries and service
errors out of logs, reports, labels, settings and telemetry. Bruk suppresses
sensitive payloads and masks structured secret fields at any length. In
free-form text it masks known values of eight or more characters anywhere.
Shorter values are masked when standalone, including across stream chunks.
A short value embedded in a larger word may remain visible.
