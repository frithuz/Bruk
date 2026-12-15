import { isDeepStrictEqual } from "node:util";
import { Failure, schema } from "./contracts.mjs";

const request = (id, { method, params }) => ({ jsonrpc: "2.0", id, method, params });
const cancel = (id) => ({ jsonrpc: "2.0", method: "$/cancelRequest", params: { id } });
const reply = (id, { result, error }) => error === undefined
  ? { jsonrpc: "2.0", id, result }
  : { jsonrpc: "2.0", id, error };

function fields(value, allowed, label) {
  if (!value || typeof value !== "object" || Array.isArray(value) ||
      Object.keys(value).some(key => !allowed.includes(key))) {
    throw new Failure(`${label}: supply an object with only the documented fields`);
  }
}

function checkStep(step, label) {
  fields(step, ["method", "params", "callbacks", "result", "error"], label);
  const frame = request(100, step);
  schema("rpc", frame, label);
  schema("contribution", frame, label);
  if (("result" in step) === ("error" in step) ||
      ("error" in step && !Number.isSafeInteger(step.error))) {
    throw new Failure(`${label}: specify either an exact result or an integer error code`);
  }
  if ("result" in step) {
    if (step.method === "artifact.export") {
      schema("artifactOutcome", step.result, label);
      if (step.result.receipt && !step.params.reader) throw new Failure(`${label}: inventory has no content receipt`);
    }
    if (step.method === "artifact.destination" && step.result !== null) {
      schema("artifactDestination", step.result, label);
    }
    if (step.method === "artifact.restore" && step.result !== null) {
      throw new Failure(`${label}: expect a null restore response`);
    }
    if (step.method === "telemetry.export" || step.method === "telemetry.logs") {
      schema("ack", step.result, label);
      if (Buffer.byteLength(JSON.stringify(step.params)) > 256 * 1024) {
        throw new Failure(`${label}: keep each export within the 256 KiB budget`);
      }
      if (step.result.status === "post") {
        try {
          JSON.parse(step.result.json);
        } catch {
          throw new Failure(`${label}: supply a valid JSON payload`);
        }
      }
    }
    if (step.method === "telemetry.destination" && step.result !== null) {
      schema("destination", step.result, label);
    }
    if (step.method === "step.execute") schema("stepOutcome", step.result, label);
    if (step.method.endsWith(".verify") && step.result !== null) {
      schema("evidence", step.result, label);
      if (!isDeepStrictEqual(step.result.operation_id, step.params.operation_id)) {
        throw new Failure(`${label}: expect evidence for the requested operation ID`);
      }
    }
  }

  const { callbacks = [] } = step;
  if (!Array.isArray(callbacks)) throw new Failure(`${label}: callbacks must be an ordered array`);
  for (const [index, cb] of callbacks.entries()) {
    const at = `${label} callback ${index + 1}`;
    fields(cb, ["method", "params", "result", "error", "cancel"], at);
    const call = request(1, cb);
    schema("rpc", call, at);
    schema(cb.method.startsWith("host.") ? "service" : "callback", call, at);
    if (cb.method === "callback.artifact_read") {
      if (step.method !== "artifact.export" || step.params.reader !== cb.params.handle) {
        throw new Failure(`${at}: use only the current delivery reader`);
      }
      if ("result" in cb) schema("chunk", cb.result, at);
    }
    if ("cancel" in cb) {
      if (cb.cancel !== true || "result" in cb || "error" in cb ||
          index !== callbacks.length - 1 || step.error !== -32800) {
        throw new Failure(`${at}: cancel only on the last callback, omit its reply and expect -32800`);
      }
    } else {
      if (("result" in cb) === ("error" in cb)) {
        throw new Failure(`${at}: supply a fake result, RPC error or cancellation`);
      }
      schema("rpc", reply(1, cb), at);
      if (cb.method === "session.request_permission" && "result" in cb) {
        schema("permissionResult", cb.result, at);
      }
    }
  }
}

function registered({ method, params }, registration) {
  const has = list => list?.some(item => item.id === params.id);
  switch (method.split(".")[0]) {
    case "artifact":
      return registration.artifact_exporter &&
        ((!params.reader && method !== "artifact.restore") || registration.artifact_exporter.contents) &&
        (!params.delivery?.manifest.executions?.length || registration.exporter?.traces);
    case "telemetry": {
      const signals = registration.exporter;
      if (!signals) return false;
      if (["telemetry.logs", "telemetry.flush_logs", "telemetry.shutdown_logs"].includes(method)) return signals.logs;
      if (method === "telemetry.link") return signals.links;
      if (method !== "telemetry.export") return true;
      return params.records.every(({ signal }) => signal === "trace" ? signals.traces : signals.metrics);
    }
    case "command": return registration.commands;
    case "view": return registration.views;
    case "settings": return registration.settings_pane;
    case "session": return registration.agent_providers?.length;
    case "agent": return has(registration.agent_providers);
    case "step": return method === "step.verify"
      ? registration.step_verifiers?.includes(params.id) : has(registration.step_types);
    case "issues": return method === "issues.verify"
      ? registration.comment_verifiers?.includes(params.id) : has(registration.issue_sources);
  }
}

async function exchange(peer, id, step, label) {
  await peer.send(request(id, step));
  for (const [index, cb] of (step.callbacks ?? []).entries()) {
    const at = `${label} callback ${index + 1} (${cb.method})`;
    const call = await peer.read();
    if (call.method !== cb.method || !isDeepStrictEqual(call.params, cb.params)) {
      throw new Failure(`${at}: check callback order, method and exact parameters`);
    }
    if (cb.cancel) {
      // Synchronize on the callback itself. Keep its reply pending until the
      // module processes the outer cancellation and forwards it to the host.
      await peer.send(cancel(id));
      if (!isDeepStrictEqual(await peer.read(), cancel(call.id))) {
        throw new Failure(`${at}: forward $/cancelRequest with the pending callback ID`);
      }
      await peer.send(reply(call.id, { error: { code: -32800, message: "Cancelled" } }));
    } else {
      await peer.send(reply(call.id, cb));
    }
  }
  const response = await peer.read();
  if (response.id !== id || "method" in response) {
    throw new Failure(`${label}: expected a reply with the original request ID`);
  }
  if ("error" in step) {
    if (response.error?.code !== step.error) throw new Failure(`${label}: expected the scenario error code`);
  } else if (!isDeepStrictEqual(response.result, step.result)) {
    throw new Failure(`${label}: expected the exact scenario result`);
  }
}

// Validate the complete scenario before starting any executable. Only the
// runner assigns request IDs. Only schema-enumerated methods go in reports.
export function scenario(json) {
  fields(json, ["features", "steps"], "scenario");
  const { steps, features = [] } = json;
  if (!Array.isArray(features) || features.some(f => typeof f !== "string" || !f.trim()) ||
      new Set(features).size !== features.length) {
    throw new Failure("scenario: specify unique, nonempty feature names");
  }
  if (!Array.isArray(steps) || !steps.length) throw new Failure("scenario: provide at least one step");
  steps.forEach((step, i) => checkStep(step, `scenario step ${i + 1}`));
  return async (peer, registration, selectedFeatures) => {
    if (features.some(f => !selectedFeatures.includes(f))) {
      throw new Failure("scenario: a required feature was not negotiated");
    }
    for (const [i, step] of steps.entries()) {
      const label = `scenario step ${i + 1} (${step.method})`;
      if (!registered(step, registration)) {
        throw new Failure(`${label}: choose a handler registered at module.init`);
      }
      await exchange(peer, 100 + i, step, label);
    }
  };
}
