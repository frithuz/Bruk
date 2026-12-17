# Offline vault

This is a synthetic test service. Use disposable values in an isolated profile.
The [Rust executable](../examples/vault.rs) uses only the public SDK, the
[declaration](module.json) and JSON. It needs no vendor account or network.

From a Bruk checkout, build a package and check it independently of the desktop.

```sh
out=$(mktemp -d)
python3 examples/native-module/package.py --example vault "$out"
node scripts/module-conformance.mjs "$out/acme.vault" \
  --scenario examples/native-module/vault/scenario.json
```

The [scenario](scenario.json) checks discovery, search, exact lookup, batched
reads, mutation receipts, rejected writes, private submission and simulated
browser sign-in. The checker answers host service calls with synthetic results.
The example uses the module's private credential store to stand in for a vault
when installed. Its data folder holds labels, IDs and receipts. The action log
records only operation names, destinations and operation IDs. Every mutation
and status request counts, including denied and duplicate requests.

## Try it in Bruk

Install the folder or ZIP from the temporary directory under **Settings › Modules**.
Review the executable and requested operations. In **Settings › Secrets**, choose
**Work** to store a new test item or search for `Deploy`. Choose **Shared** to
link by exact reference only. Both have an item named Deploy. Its token is
`deploy/token` (also found at `deploy/key`) and its PIN is `deploy/pin`. The two
fields have the same parent ID within a store. New items in Work get the same
pair of fields with their own ID. Sign out in the module pane, then use either
**Sign in with token** with a dummy credential or **Simulate browser sign-in**.

## Exercise interruptions

Create empty files with these names in the test profile's
`modules/acme.vault/data/` folder. Remove a file to end its effect. Recheck
the stores after changing their availability or operations.

| File | What happens |
| --- | --- |
| `rotated` | The next read of the original Deploy token returns `new` instead of `dev` or `team`. |
| `renamed` | The token field label becomes Key. Its identity stays the same. |
| `locked`, `signed-out` | Store discovery reports that access needs repair. Signing in clears `signed-out`. |
| `pause-read` | A read captures the old value, then waits for cancellation or release. Check `calls` before changing the selection. |
| `malformed` | A batch omits a result. The SDK rejects it. |
| `no-find`, `no-status` | Destinations withdraw lookup or reconciliation independently. |
| `drop-next` | The next mutation saves its receipt, removes this flag and exits before replying. Reconnect to query the receipt. |
| `pending`, `unknown` | Status temporarily reports a pending or unknown outcome. |
| `failed` | A mutation records a confirmed failure without changing an item. Combine with `drop-next` to test retry after inspection. |

A nonexistent reference exercises missing-item handling. Inspect `calls` for
one mutation and separate `status` calls with its original ID. A fixture process
exit that reopens the same profile can read `items.json` and the module's private
store again. New isolated sessions with their own memory store start empty.
