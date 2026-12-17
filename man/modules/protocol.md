# Native module protocol 1.0

A native module can be written in any language. Bruk inspects its static manifest before
launch. The executable runs with the signed-in user's privileges. Bruk checks access to
[its services](host-services.md) and decides agent permissions. The operating system gives
the program the same file and network access it gives any other program you run.

The [manifest schema](../../protocol/1.0/manifest.schema.json),
[frame schema](../../protocol/1.0/rpc.schema.json) and
[workflow record schema](../../examples/workflow-events/schema.json)
use JSON Schema 2020-12. Resolve references
between these files locally. Their IDs identify the schemas and don't require a network lookup.
Run `pnpm lint:protocol` in a checkout with dependencies installed to check the
[examples](../../protocol/1.0/examples/requests.ndjson) and
[deliberately invalid frames](../../protocol/1.0/examples/invalid.ndjson).
Each example line stands alone. A schema checks structure. Bruk also checks the negotiated
version, current state, granted access, references, field values and contribution-specific rules.

## Framing and requests

Read stdin and write stdout as UTF-8, one complete JSON-RPC 2.0 object followed by LF. Escape
line breaks inside strings. Flush each frame. Keep stdout free of banners and diagnostics, and
send diagnostics to stderr. Bruk drains stderr separately. Never include credentials in diagnostics
or log wire traffic. There are no batches, blank lines or partial final frames.

Either peer can call the other. A request has `jsonrpc: "2.0"`, a positive integer `id` up to
9,007,199,254,740,991, a `method` and an object `params`, even when empty. Allocate increasing
IDs independently in each direction. A callback is a request with its own ID. The reply echoes
the ID and contains exactly one of `result` (use `null` for success with no value) and `error`.
Match it to the originating method before checking the result. For example, validate the
`module.hello` result against `#/$defs/helloResult` in the frame schema and the `module.init`
result against `#/$defs/initResult`. Never reuse an ID on a connection or deliver duplicate,
unknown or late replies to another call.

Keep the reader available during every call, including a permission question. Requests can
finish in any order. Send events, pipe chunks and progress for each stream in order, waiting
for acknowledgement of each before sending the next on that stream. Finish callbacks before
completing the operation. A pending permission request must still allow steering, cancellation
and other sessions to proceed.

- Limit a frame to 8 MiB excluding LF and pending requests to 64 per direction. Apply backpressure
  with bounded queues, reject excess work or disconnect a stalled peer. Never drop a stream chunk
  and continue. Bound input before parsing and reject malformed UTF-8, invalid JSON and oversize
  frames by closing the connection.
- Set a deadline for each call. Allow seconds for startup and shutdown and a separate, longer
  deadline for interactive work such as sign-in. The caller may cancel at any time with the
  notification `{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":6}}`. Its ID names
  the original request in the same direction. The notification gets no response. Stop dependent
  work and answer the original request once. Ignore cancellation after completion.
  Once the module is live, Bruk closes the connection if a dispatched call misses its
  deadline or a cancelled request goes unanswered for ten seconds. An error reply reporting
  a timeout in an upstream service still counts as a reply.
- An error has an integer `code`, a safe `message` and optional `data` for the method's typed
  error. Use `-32601` for unknown methods, `-32602` for invalid arguments or handles, `-32603`
  for internal errors and `-32800` for cancellation. A lost reply, cancellation or timeout
  leaves side effects uncertain. Never resubmit on reconnect.

## Before registration

1. Bruk checks the package, enabled state and approval. It sends
   [module.hello](../../protocol/1.0/examples/hello.json) with its highest protocol version,
   highest supported module API and available features. Return the
   [live declaration](../../protocol/1.0/examples/hello-result.json). The protocol, supported
   features, required features and manifest must match the reviewed declaration, including the
   package version, capabilities and contributions. No service calls are allowed yet.
2. Both sides compute the same selection. Protocol majors must agree. Use the lower minor,
   so 1.2 and 1.0 speak 1.0. Select the manifest's API version if its major matches Bruk's
   and its minor is at most Bruk's. The SDK release, package version and app version do not
   enter either comparison. Take the intersection of feature lists in host order. Reject
   a missing required feature. Omitted module feature lists are empty. Ignore unknown additive
   metadata on offers, but reject unknown capabilities and unexpected fields in access requests.
   An empty or omitted network host list means any host.
3. Bruk sends the selection and host information in
   [module.init](../../protocol/1.0/examples/init.json). Check the selection before initializing
   once and using services. Return the [registration](../../protocol/1.0/examples/init-result.json)
   with descriptors by kind, booleans for handlers and the optional [definition bundle](definitions.md#sending-definitions-from-a-local-package). Omitted
   lists are empty and omitted flags are false. Bruk checks every ID against the manifest,
   rejects collisions and publishes the whole registration together.

## Calling a contribution

See the [complete declaration](../../protocol/1.0/examples/contributions.json) and the
[invalid menu example](../../protocol/1.0/examples/invalid-contributions.json). Method arguments
use the API's JSON field names. A named provider or step takes its local ID in `params.id`.
Send request structures under `request`. Context, cancellation tokens and callback objects
stay with their owners. Return the method's JSON success value directly.

| Contribution | Manifest field | Methods or registration data |
| --- | --- | --- |
| [Secret provider](secret-providers.md) | `secret_provider` | `secret.stores`, `secret.read`, optional `secret.find`, `secret.create`, `secret.replace`, `secret.delete`, `secret.status` |
| [Agent provider](agent-providers/README.md) | `agent_providers` | `agent.status`, `agent.install_or_update`, `agent.sign_in`, `agent.open_session` and the other `agent.*` methods in the schema |
| [Sidebar section](views.md) | `sidebar_sections` | References a declared view, drawn with `view.render_view` |
| [Toolbar item](commands.md) | `toolbar_items` | Button or menu targeting declared commands |
| Run tab | `run_tabs` | View in the open run |
| Inspector panel | `inspector_panels` | View filtered by step kinds |
| [Workflow step](step-types.md) | `step_types` | `step.settings_schema`, `step.execute`, optional `step.verify` |
| Status bar item | `statusbar_items` | Text with an optional command or view popover |
| Command | `commands` | `command.run_command` |
| [Color theme](themes.md) | `themes` | Light and dark palettes in the manifest. No handler or registration data. |
| [Settings pane](settings-panes.md) | `settings_pane` | `settings.settings_schema`, `settings.validate_settings`, `settings.invoke_setting_action` and [`settings.invoke_private_action`](settings-panes.md#private-sign-in-actions) |
| Menu item | `menu_items` | Target command in View, Project, Workflow or Run |
| [Agent definitions](definitions.md) | `definitions.agents` | Named sources in the init result |
| Composites, workflows and skills | `definitions.composites`, `.workflows`, `.skills` | Named sources in the init result |
| [Issue and pull request source](issue-sources.md) | `issue_sources` | `issues.list_issues`, `issues.list_pull_requests`, mutations and optional `issues.verify` |

For a settings pane, return the schema from `settings.settings_schema`. Validation receives
`values` and returns an array of field problems, empty on success. The
`settings.invoke_setting_action` request includes `action_id` and `values`. Return `"ok"`,
`"refresh_schema"` or `"refresh_status"`. The last two ask Bruk to read the pane again.

For `command.run_command`, read `command`, `source` and `context` under `request`. Sources are
`palette`, `shortcut`, `menu`, `toolbar` and `status_bar`. Return an object with an optional
`message` for the status line. Different commands may run concurrently. Use the cancellation
token for the individual invocation. Bruk allows up to two minutes for a command or action.

A status bar popover opens a declared view. For `view.render_view`, read `view` and `context`
under `request` and return a view document within five seconds. Bruk dispatches controls
through `view.on_view_action` with `view_id`, `action_id`, `value` and `context` under `request`.
Return an object with an optional replacement `document` and an optional `message`. If you
omit the document, Bruk requests a fresh one.

For [verification](verification.md), negotiate `operation.verify` and list the eligible IDs
under `step_verifiers` or `comment_verifiers`. A lookup takes the provider or step ID and
the original 32-byte `operation_id` as a JSON array of bytes. Only read existing evidence for
that exact operation. Return `null` when there is none, or the receipt's own ID and outcome as
`#/$defs/evidence`. An empty search cannot prove `NeverExecuted`. Only the operator can
authorize retrying uncertain work.

For [secret providers](secret-providers.md), negotiate `secret.provider.v1`
and return the same version, operation list and item identity guarantee in
the registration. The [wire examples](../../protocol/1.0/examples/secret-provider.ndjson)
pair each method with a response. Validate every reply against the original
request. A transport error after a mutation leaves its outcome unconfirmed.

For [artifact exporters](artifact-exporters.md), negotiate `artifact.export.v1`
and echo `artifact_exporter` in `module.init`. Implement `artifact.destination`,
`artifact.export` and `artifact.restore`. Only an export with a reader permits
`callback.artifact_read`. The handle expires with the delivery.

For [OpenTelemetry exporters](exporters.md), negotiate `telemetry.export.v1`
and echo the signal declaration in `module.init`. Implement
`telemetry.destination`, `telemetry.export`, `telemetry.flush` and
`telemetry.shutdown`. Only register `telemetry.link` when offering links.
The [relay scenario](../../examples/native-module/relay/scenario.json) shows
the request objects and replies.

For [workflow Logs](exporters.md#accept-workflow-logs), require and negotiate
`telemetry.export.v2` and register `logs: true` on the version 2 declaration.
Use `telemetry.logs`, `telemetry.flush_logs` and `telemetry.shutdown_logs`.
Trace and metric callbacks still use version 1 batches for those signals.

## Agent account calls

With API 0.9, register [account methods](agent-providers/README.md#account-lifecycle)
in each provider descriptor's `account_methods` array. Each object gives the method
`id`, `independent` boolean and `ownership` (`managed`, `linked`, `shared` or `unknown`).
The optional `login_environment` array on the descriptor or method lists names of
project variables and secrets that could override the selected login.

Bruk adds `account_id`, `automatic` and `pick_context` beside the provider `id` in
`agent.status`, `agent.settings_schema`, `agent.invoke_setting_action`, `agent.sign_in`,
`agent.sign_out`, `agent.forget_secrets` and `agent.open_session`. An upgraded account
keeps the provider ID. New accounts have the provider ID followed by a colon and
32 lowercase hexadecimal digits. Keep the ID unchanged, including on resume. Install,
pin and rollback calls still apply to the entire provider.

```json
{"jsonrpc":"2.0","id":33,"method":"agent.status","params":{"id":"pilot","account_id":"pilot:0123456789abcdef0123456789abcdef","automatic":false,"pick_context":19}}
```

Pass this call's `pick_context` as `context` on `host.settings.load`, `host.settings.save`,
`host.secrets.get`, `host.secrets.set`, `host.secrets.delete` and `host.secrets.get_picked`.
The Rust SDK does this for you. A handle expires when the call or open session ends.

```json
{"jsonrpc":"2.0","id":34,"method":"host.settings.load","params":{"scope":{"scope":"global"},"context":19}}
```

Omitting `account_methods` retains the single-account calls for manual use. Bruk omits
`account_id` and `automatic` in those calls. Sessions can still receive the project
picker handle described below.

## Host calls, callbacks and closing

Call `host.<service>.<method>` with named arguments, for example
`host.settings.load` with `{"scope":{"scope":"global"}}`. The service groups are `settings`,
`storage`, `process`, `http`, `secrets`, `environment`, `notifications`, `log`, `workspace`
and `ui_refresh`. Bruk identifies the module from the connection. A credential reference alone
doesn't grant access. A session environment token is an opaque string. Passing one to a process
doesn't grant permission to read the environment.

For project calls Bruk can supply a `pick_context` handle in the contribution parameters.
Pass that handle as `context` with the `reference` in `host.secrets.get_picked`. Omit it for a
global selection. Bruk checks the selection in that operation's context and retires the handle
when the call or session ends. Sending a project ID cannot confer access.

For `host.http.get` and `host.http.send`, put the API request under `request`. Body bytes
are JSON arrays of integers. Allow for the encoded response size within the 8 MiB frame.
For larger transfers use `host.http.download_file` with a `request` containing the URL and
absolute `destination` under the module's data or cache directory, and a `progress` handle
beside `request`. Bruk streams to disk, checks redirects and verifies the download before
replacing the destination. Acknowledge each `callback.progress` with a null result.

Use positive integer handles scoped to a connection, resource type and owner. Never reassign or
persist them. The caller supplies callback handles for progress, sign-in, step logs or exit.
Return `callback.progress`, `callback.sign_in`, `callback.step_log` or `callback.exit` requests
with that handle and the event under `value`. Release callback state on completion or cancellation,
keeping an exit callback until child exit or teardown.

- Bruk assigns the session handle before `agent.open_session` so callbacks can start immediately.
  Keep the provider's resume ID separate. Send a `session.on_event` request for each agent event,
  preserving message and thought boundaries. For `session.request_permission` wait for Bruk's
  `#/$defs/permissionResult`. Treat cancellation or a missing answer as refusal. End the session
  with `session.close` and discard its callbacks and environment token.
- Send a process `spec` to `host.process.run` for captured output or `host.process.spawn_piped`
  for a `pid` and four handles (`child`, `stdin`, `stdout`, `stderr`). Pass an optional callback
  handle as `exit` when spawning. Its `callback.exit` value includes `pid` and `status` (null when
  unavailable). Be ready for the callback before the spawn reply. Use `host.process.login_shell_path`
  with empty params for an array of search paths if approved.
- Use one reader or writer per pipe. Send `handle` and `size` (1–65,536 bytes) to
  `host.process.read` for a standard padded Base64 string without line breaks. An empty string
  means EOF. Send `handle` and Base64 `data` to `host.process.write` for the number of bytes written.
  Limit each write to 65,536 decoded bytes and await the reply before sending more. Ordinary API
  byte arrays such as HTTP bodies remain JSON arrays of integers from 0 through 255.
- Close each pipe with `host.process.close` and its `handle`. Use the child handle with
  `host.process.try_wait` (null while running), `host.process.terminate` or `host.process.wait`.
  Close the child handle last. This also stops a running child and releases its remaining pipes.
- For a session process use `"env_mode":{"mode":"session","token":"…"}` in the spec.
  `host.environment.project_plain_vars` and `host.environment.agent_env` take `token` and
  return name-to-value maps. Only the latter includes secrets and requires `agent_environment`.
  Tokens expire with the session or connection.
- Stop accepting work, finish or cancel pending operations and close open resources. Bruk calls
  `module.shutdown` once, waits a bounded time and reaps the process even if it never replies.
  On EOF fail outstanding requests exactly once and invalidate every handle. A new process starts
  with a fresh handshake.
