# Langfuse

Use the optional Langfuse module to follow a workflow or chat turn in
a trace viewer. It starts off and accepts **traces only**. You can
keep another [OpenTelemetry destination](opentelemetry.md) for metrics
or send traces to multiple services with separate access choices.

## Connect a project

1. In Langfuse, open the project you want to receive Bruk traces. Copy
   the **project ID** from its settings and create a dedicated secret key
   for that project.
2. In **Settings › Secrets › Credentials**, choose **Add Credential**.
   Choose **API key**, name it, paste the secret key as the value and save.
   A [credential](../projects/secrets.md#credentials) stays out of the
   environment of agents and shell steps. Bruk stores it in Keychain.
   A fresh Bruk Dev session uses memory and forgets it on quit.
3. Open **Settings › Modules**, select **Langfuse** and turn it on.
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
6. Open **Settings › Advanced › OpenTelemetry › Configure…**. Verify the
   Langfuse project and endpoint. Choose **Approve traces**, then select
   the sources you want to allow both here and under capture. Start with
   metadata only. Turn on **Allow external delivery** and choose **Apply**.

To collect metrics too, set the **OTLP/HTTP metrics** endpoint to your
separate collector, for example `http://127.0.0.1:4318/v1/metrics`.
Choose **Send metrics**, configure access for that receiver and apply.
Use its own Authorization header if required. Leave **OTLP/HTTP traces**
off unless you also want a second copy of your traces.

## Inspect a run or conversation

Try a short workflow or two turns in one chat. Once Langfuse accepts a
batch, choose **Open in Langfuse** on the run, in the workspace inspector
or in the chat header. Each workflow opens a trace, including after a
hold and resume. A chat opens a session containing its exported turns.
Sign in to the matching project in your browser. A newly accepted batch
can take a few seconds to appear.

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

## Read totals and limits

An agent's turn owns its reported usage. Individual native requests,
background titles and transcript events can explain activity without
adding to that total. A direct OpenRouter model step reports its own
generation. A late batch can fill in previously missing ancestors.
Check [provider coverage](opentelemetry.md#provider-coverage) before
expecting native requests. Antigravity has no native tracing.

An unknown price stays unknown in Bruk. An estimate is marked
`cost_source = estimate` in metadata. A price calculated from a viewer's
rate table is separate from [Bruk's totals](README.md#tokens-and-cost).
If you query raw observations, count each trace ID and observation ID
pair once. A repeated upload can appear twice in query results.

## Disconnect or change projects

Clear **Approve traces** and choose **Apply** to revoke access. Turn off
the built-in module under **Settings › Modules** to remove its actions.
The other approved destinations can keep receiving data. Requests that
already reached Langfuse and previously stored traces stay there under
that project's retention rules. Manage or delete them in Langfuse.

Clear **Secret key** to remove the selection. Delete the credential
separately in Settings › Secrets if nothing else uses it. To switch to
another project, select its key and region, enter the new project ID,
test the connection and approve the new destination. Bruk won't send
queued work from the earlier project to the new one.
