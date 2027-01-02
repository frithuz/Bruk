# Langfuse

Use the optional Langfuse module to follow a workflow or chat turn in
a trace viewer, [publish selected workflow artifacts to S3](#publish-artifacts-to-s3),
or both. Each starts off and needs a separate approval. You can keep
another [OpenTelemetry destination](opentelemetry.md) for metrics
or send traces to multiple services with separate access choices.

## Connect a project

1. In Langfuse, open the project you want to receive Bruk traces. Copy
   the **project ID** from its settings and create a dedicated secret key
   for that project.
2. In **Settings › Secrets › Credentials**, choose **Add Credential**.
   Choose **API key**, name it, then [store the key or link a vault field](../projects/secrets.md#store-new-or-link-existing)
   and save. A [credential](../projects/secrets.md#credentials) stays out of the
   environment of agents and shell steps.
3. Open **Settings › Telemetry › Langfuse** and turn the module on.
   For Langfuse Cloud, choose the project's **Data region**. For a private
   installation, choose **Self-hosted** and enter the **Base URL**,
   including any base path. For example, use `https://example.org/team`
   if that is where you open Langfuse. Omit the project and API paths.
   HTTP is allowed on numeric loopback, such as `http://127.0.0.1:3000`.
4. Enter the **Project ID**, choose the credential under **Secret key**,
   and set **Environment** if you want to distinguish runs such as
   `development` and `staging`. Wait for the settings to save.
5. Choose **Test Connection**. **Project access verified** means the key
   could list that project. The test sends no trace. A self-hosted server
   must also accept the v4 ingestion format at
   `/api/public/otel/v1/traces` under the base path.
6. Select **Telemetry** in the sidebar. Under **OpenTelemetry**, choose
   **Configure…** or **Refresh** if you already opened the editor. Verify the
   Langfuse project and endpoint. Choose **Approve traces**, then select
   the sources you want to allow both here and under capture. Start with
   metadata only. Turn on **Allow external delivery** and choose **Apply**.

To collect metrics too, set the **OTLP/HTTP metrics** endpoint to your
separate collector, for example `http://127.0.0.1:4318/v1/metrics`.
Choose **Send metrics**, configure access for that receiver and apply.
Use its own Authorization header if required. Leave **OTLP/HTTP traces**
off unless you also want a second copy of your traces.

## Publish artifacts to S3

You can publish files without a Langfuse project, trace credential or
OpenTelemetry delivery. Enabling traces alone leaves all files local.

1. Ask the storage administrator for an existing bucket, a dedicated prefix,
   the service endpoint and signing region, and a key pair for that prefix.
2. In **Settings › Secrets › Credentials**, add an **API key**. Save the
   access key ID and secret access key together as
   `ACCESS_KEY_ID:SECRET_ACCESS_KEY`. Use a different credential for traces.
3. Enable **Settings › Telemetry › Langfuse**. Under **S3 artifact publishing**,
   enter the endpoint without the bucket, for example
   `https://s3.us-east-1.amazonaws.com`. Use HTTPS. HTTP is limited to
   numeric loopback. Set **Bucket**, **Signing region** and **Key prefix**,
   for example `team/reviews`. Choose the **S3 credential**. Keep private
   names and secrets out of the public destination fields.
4. Choose **Test bucket connection**. This attempts a conditional write of
   a fixed `connection.txt` marker under that prefix and reads it back.
   The marker stays there. No file, trace or project data is used.
5. Turn on **Enable S3 publishing**. Under **Artifact access**, choose a
   project and check the exact endpoint, bucket, prefix and region. Follow
   [the access review](../workflows/publishing-artifacts.md) to approve
   inventory or include original file contents. Changes to the destination
   require another review. Automatic delivery is a separate choice.

### Read a delivery

Under the approved prefix, open `manifests/<delivery-id>.json`. Each
manifest describes one version. Check its `coverage` field before relying
on a copy.

| Coverage | Meaning |
| --- | --- |
| `inventory_only` | Only the approved inventory was requested. There is no file key. |
| `incomplete` | Delivery started but the copy is unconfirmed. A file may already exist. |
| `verified` | Bruk read back the object and checked its size and SHA-256. |

For a verified copy, download the exact `object_key` from that bucket.
It already includes the prefix. Compare its size with `artifact.byte_count`
and its SHA-256 with `artifact.sha256`. The key uses the opaque version ID.
When you allow media types, supported formats get an extension such as
`.md`, `.json` or `.pdf`. Other files use `.bin`. Retrying checks an
existing object before writing. Conflicting bytes stop delivery. Earlier
versions keep their own keys.

### Storage administration

The endpoint must support path-style S3, Signature Version 4, single-object
GET and PUT, conditional writes (`If-None-Match` and `If-Match`) and ETags.
Grant `s3:GetObject` and `s3:PutObject` on the chosen prefix, including the
marker, `manifests/` and `objects/`. Bruk never needs to create a bucket,
list its contents, change ACLs or delete objects. Use a static key pair.
Session tokens and redirects are unsupported.

The storage administrator controls who can read, replace or delete copies,
encryption and when objects expire. Keep the bucket private. Set retention
for both manifests and files, including any incomplete deliveries.
Verification records what reached the bucket at delivery time. It cannot
guarantee future availability. Revoking access or disabling publishing stops
new sends and leaves remote copies under the bucket's rules.

## Open files from a trace

Linking starts off. A link reveals the bucket name, prefix, opaque object
key, file extension and the step's relationship to the file. Anyone who
can see the trace may see those details. Check who can open files through
the project's storage integration before approving links.

### Set up the viewer

Ask the Langfuse project administrator to configure
[External Media Storage](https://langfuse.com/docs/observability/features/multi-modality#external-s3-media).
This requires Langfuse Cloud Enterprise or self-hosted Enterprise Edition.
Each project has one such integration.

1. In Langfuse, open **Project Settings › Integrations › External Media
   Storage**. Choose Amazon S3 or compatible storage. Match the publishing
   bucket, region and prefix. For compatible storage, enter the same service
   endpoint and use path-style URLs if required.
2. Provide a separate read-only key or, on AWS, an IAM role. Limit
   `s3:GetObject` to the objects under the approved prefix, for example
   `team/reviews/objects/*`. Keep the bucket private.
3. In the bucket's CORS rules, allow the exact Langfuse browser origin to
   use GET and HEAD with the Range header. Save the integration and choose
   **Test** with a verified object's `s3://bucket/key` address. Check that
   the browser can reach the storage service.
4. Check the [supported extensions](https://langfuse.com/docs/observability/features/multi-modality#supported-media-formats).
   To enable previews, approve the media type in Bruk. Examples include
   `.md`, `.txt`, `.csv`, `.json`, `.xml`, `.pdf` and `.png`. A generic
   `.bin` attachment may require downloading.

### Approve the link

After [connecting the trace project](#connect-a-project) with **Workflows**
allowed and [setting up S3](#publish-artifacts-to-s3), open **Settings ›
Telemetry › Langfuse › Artifact access**. Choose the Bruk project, file kinds
and **Include original file contents**. Check both the bucket destination
and the trace project and endpoint. Choose **Link confirmed files in
workflow traces** and **Approve access**. This choice is separate from
including execution IDs in the archive. Review it again when changing
destinations. A different trace project gets no previous project's links.

Look at the matching `workflow.step` observation's
[metadata](https://langfuse.com/integrations/native/opentelemetry#observation-level-attributes).
Open `artifact_reviewed_1` on the approval, `artifact_produced_1` on a test
attempt or `artifact_used_1` on a consumer. Each points to the version
from that attempt. If confirmation comes later, look under that step for
a zero-duration `workflow.artifact` event. Bruk leaves the
[original observation](https://langfuse.com/integrations/native/opentelemetry/migration-to-v4#export-complete-immutable-spans)
and its cost intact. An inventory or unconfirmed transfer has no link.

Bruk sends just the S3 reference. It never turns on public sharing, sends
a signed URL or uploads another copy to the Langfuse Media API. Langfuse
obtains temporary read access when displaying the file. If access is
denied, the integration is unavailable or the object has expired, the
reference may remain visible but fail to open. Check the integration,
permissions and bucket retention with the administrator. Ordinary tracing,
S3 publishing and local access remain available independently. Turning off
links cannot recall references already delivered.

## Inspect a run or conversation

Try a short workflow or two turns in one chat. Once Langfuse accepts a
batch, choose **Open in Langfuse** under **Technical details › Run** in
the [run inspector](../workflows/following-a-run.md#step-details-and-files),
in the workspace inspector or in the chat header. Each workflow opens a trace,
including after a hold and resume. A chat opens a session containing its
exported turns. Sign in to the matching project in your browser. A newly
accepted batch can take a few seconds to appear.

To preview a conversation, allow **Chats** and choose **Prompt text**,
**Reply text** or both under capture and for Langfuse. Both `chat.turn`
and the lead `agent.turn` show the approved parts of the original message
and final reply. Bruk omits prompts with attachments. Expand `agent.turn`
to see each `agent.prompt` attempt's own prompt and reply, including retries.
With both text options off, the previews stay empty.

**No Langfuse trace yet** can mean the work predates approval, delivery
is still pending or the project changed. Use **Refresh** in OpenTelemetry
to check delivery. Bruk remembers up to 4,096 recent trace and session
references per destination grant in this profile. A change of grant or
an expired reference can make an old link unavailable. Opening a run
never resends its data.

In Langfuse, filter **Observations** using these examples. Combine
filters for a narrower search. The metadata keys below are on the
individual observation.

| Find | Filter |
| --- | --- |
| Failed workflow steps | Level `ERROR` and name `workflow.step`. A successful root can contain a failed attempt. |
| Retries | Metadata `outcome` equal to `retry` for an HTTP attempt. For repeated steps compare `attempt` and `step_execution_id`. |
| Approval waits | Name `wait.approval`. Compare its duration with `wait.machine`. |
| Model requests | Model `gpt-5.5` for a request with a reported price. Check `reported_model` or `requested_model` metadata when the model filter is empty. Some labels are opaque. |
| Tool calls | Type `TOOL`. Look under `agent.child` for work done by a delegated agent. |
| Usage | Metadata `usage_kind` equal to `turn_summary` for agent turns, `after_turn` for additional late usage or `generation` for a direct model step. |

Under a Codex `agent.prompt`, check `tool_kind` for `mcp` or `command`. A nonzero
`exit_code` marks the tool as failed even when the agent recovered.
With tool outputs approved, Bruk can show MCP text and joined terminal
output up to 4,096 bytes. Check `tool_output_status` to distinguish an
empty result from a missing, withheld, filtered, unsupported or oversized one.

## Read totals and limits

An agent's turn owns its reported usage. Individual native requests,
background titles and transcript events can explain activity without
adding to that total. A direct OpenRouter model step reports its own
generation. A late batch can fill in previously missing ancestors.
Check [provider coverage](opentelemetry.md#provider-coverage) before
expecting native requests. Antigravity has no native tracing.

If you enable **Codex response usage from local rollouts** for both capture
and Langfuse, look for `agent.usage` events with source `codex_rollout`
when native tracing is unavailable. Compare `event_index` and the token
counts to see how the turn accumulated usage. These events carry no
additional charge. An incomplete observation marks a missing breakdown.

An unknown price stays unknown in Bruk. Look for `estimated_cost_usd`
and `cost_source = estimate` in the usage observation's metadata.
Bruk leaves the reported cost empty for estimates. A price calculated from a viewer's
rate table is separate from [Bruk's totals](README.md#tokens-and-cost).
If you query raw observations, count each trace ID and observation ID
pair once. A repeated upload can appear twice in query results.

## Disconnect or change projects

Clear **Approve traces** and choose **Apply** to revoke access. Turn off
the module under **Settings › Telemetry › Langfuse** to remove its actions.
The other approved destinations can keep receiving data. Requests that
already reached Langfuse and previously stored traces stay there under
that project's retention rules. Manage or delete them in Langfuse.

Clear **Secret key** to remove the selection. Delete the credential
separately in Settings › Secrets if nothing else uses it. To switch to
another project, select its key and region, enter the new project ID,
test the connection and approve the new destination. Bruk won't send
queued work from the earlier project to the new one.
