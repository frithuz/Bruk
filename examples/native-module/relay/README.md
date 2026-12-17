# Local telemetry relay

The SDK example maps each approved batch to a JSON array under `rows`.
It keeps trace, span and parent IDs, operations, outcomes and measurements.
The token counter is the sole accounting source. This disposable receiver
requires no credentials. Use a test profile and synthetic data.

From the checkout root with the workspace dependencies installed, run

```sh
python3 examples/native-module/package.py --example relay target/relay-demo
node scripts/module-conformance.mjs target/relay-demo/acme.relay --scenario examples/native-module/relay/scenario.json
python3 examples/native-module/relay/receive.py
```

Choose a fresh output folder on each build. The offline scenario exercises
both signals, a settings callback, JSON mapping, flush and shutdown.

Install the resulting ZIP in **Settings › Modules** and approve the local
network and settings permissions. Keep port 4319 or set the same port in
the module and the receiver's `--port` option. In **Telemetry › OpenTelemetry**
allow external delivery, approve traces and metrics for Local telemetry
relay, then apply. Leave both direct OTLP switches off. Run a synthetic
workflow and a chat and inspect the rows printed by the receiver.

The module requests a host POST to the approved endpoint. The host handles
HTTP retry, queue limits and disconnect. To revoke delivery, clear the
signal approvals and apply, or remove the module. Stop the receiver with
Control-C. Removing the module leaves previously printed data in your terminal.
