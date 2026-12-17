// Check the public examples offline. A JSON-RPC response has no method, so the
// recipient validates the result against the schema of the outstanding request.
import { readFileSync } from "node:fs";
import Ajv from "ajv/dist/2020.js";

const base = new URL("../protocol/1.0/", import.meta.url);
const read = (file) => readFileSync(new URL(file, base), "utf8").trim();
const json = (file) => JSON.parse(read(file));
const ajv = new Ajv({ strict: true, strictRequired: false });
ajv.addSchema(JSON.parse(read("../../examples/workflow-events/schema.json")), "https://bruk.local/examples/workflow-events/schema.json");
const manifest = ajv.compile(json("manifest.schema.json"));
const schema = json("rpc.schema.json");
const rpc = ajv.compile(schema);

function check(example, validate, value, valid = true) {
  if (validate(value) !== valid) {
    const reason = valid ? ajv.errorsText(validate.errors) : "accepted an invalid example";
    throw new Error(`${example}: ${reason}`);
  }
}

for (const name of ["hello", "init"]) {
  check(name, rpc, json(`examples/${name}.json`));
  const reply = json(`examples/${name}-result.json`);
  check(name, rpc, reply);
  const result = ajv.getSchema(`${schema.$id}#/$defs/${name}Result`);
  check(name, result, reply.result);
  check(name, result, { ...reply.result, manifest: {}, settings_pane: "yes" }, false);
}
const privateDeclaration = ajv.getSchema(`${schema.$id}#/$defs/privateAction`);
const privateFrames = read("examples/private-action.ndjson").split("\n").map(JSON.parse);
for (const frame of privateFrames) check("private action frame", rpc, frame);
const tokenAction = privateFrames[1].result.sections[0].items[0];
check("private action declaration", privateDeclaration, tokenAction);
for (const change of [{ private_input: " " }, { private_input: "x".repeat(257) }, { default: "dev" }]) {
  check("invalid private action", privateDeclaration, { ...tokenAction, ...change }, false);
}
const privateAction = {
  jsonrpc: "2.0", id: 2, method: "settings.invoke_private_action",
  params: { values: { account: "work" }, action_id: "login", input: "dev" },
};
check("private settings action", rpc, privateAction);
check("missing private input", rpc, { ...privateAction, params: { ...privateAction.params, input: "" } }, false);
check("unintended private input", rpc, { ...privateAction, method: "settings.validate_settings" }, false);
const registration = ajv.getSchema(`${schema.$id}#/$defs/initResult`);
const artifacts = { version: 1, contents: true };
const moduleManifest = {
  ...json("examples/contributions.json"), api_version: { major: 0, minor: 8 },
  capabilities: [{ kind: "artifact_export" }], contributions: { artifact_exporter: artifacts },
};
check("artifact declaration", manifest, moduleManifest);
const artifactHello = {
  ...json("examples/hello-result.json").result, manifest: moduleManifest,
  features: ["artifact.export.v1"], required_features: ["artifact.export.v1"],
};
const helloResult = ajv.getSchema(`${schema.$id}#/$defs/helloResult`);
check("artifact hello", helloResult, artifactHello);
check("artifact feature missing", helloResult, { ...artifactHello, required_features: [] }, false);
check("missing artifact capability", manifest, { ...moduleManifest, capabilities: [] }, false);
check("missing artifact registration", manifest, { ...moduleManifest, contributions: {} }, false);
check("unsupported artifact API", manifest, { ...moduleManifest, api_version: { major: 0, minor: 7 } }, false);
check("artifact registration", registration, { artifact_exporter: artifacts });
check("unsupported artifact version", registration, { artifact_exporter: { ...artifacts, version: 2 } }, false);
const logs = { version: 2, logs: true, traces: false, metrics: false };
const logsHello = {
  ...artifactHello, features: ["telemetry.export.v2"], required_features: ["telemetry.export.v2"],
  manifest: { ...moduleManifest, capabilities: [], contributions: { exporter: logs } },
};
check("workflow Logs", helloResult, logsHello);
check("unnegotiated Logs", helloResult, { ...logsHello, required_features: [] }, false);
check("Logs registration", registration, { exporter: logs });
for (const change of [{version:1}, {logs:false}, {links:true}]) {
  check("invalid Logs registration", registration, { exporter: { ...logs, ...change } }, false);
}
const logBatch = {
  version: 2, scope: "dev.bruk", destination: { endpoint: "http://127.0.0.1:4318/v1/logs", project: "test" },
  records: ["occurrence", "metadata"].map(name => json(`../../examples/workflow-events/${name}.json`)),
};
const logFrame = { jsonrpc: "2.0", id: 8, method: "telemetry.logs", params: logBatch };
check("log batch", rpc, logFrame);
check("misrouted Logs", rpc, { ...logFrame, method: "telemetry.export" }, false);
check("invalid log record", rpc, { ...logFrame, params: { ...logBatch, records: [{ body: "text" }] } }, false);
const frame = json("examples/artifact-export.json");
const { delivery } = frame.params;
check("artifact export", rpc, frame);
check("inventory", rpc, { ...frame, params: { delivery } });
check("restore", rpc, { ...frame, method: "artifact.restore", params: { delivery, receipt: "object-3" } });
check("reader", rpc, { ...frame, method: "callback.artifact_read", params: { handle: 7, value: {} } });
for (const change of [{ path: "private" }, { byte_count: 8388609 }, { sha256: "bad" }]) {
  const invalid = { ...delivery, manifest: { ...delivery.manifest, ...change } };
  check("invalid artifact", rpc, { ...frame, params: { delivery: invalid } }, false);
}
const artifactOutcome = ajv.getSchema(`${schema.$id}#/$defs/artifactOutcome`);
check("receipt", artifactOutcome, { status: "confirmed", receipt: "object-3" });
check("unconfirmed receipt", artifactOutcome, { status: "partial", receipt: "object-3" }, false);
check("private receipt", artifactOutcome, { status: "confirmed", receipt: "/path/private" }, false);
const step = { id: "build", title: "Build", monogram: "B", writes: false };
const port = { id: "count", label: "Count", value_type: "integer" };
check("step", registration, { step_types: [{ ...step, outputs: [port] }] });
for (const change of [{ writes: "no" }, { outputs: [{ ...port, id: "exit_code" }] }, { inputs: [{ ...port, value_type: "wat" }] }]) {
  check("invalid step", registration, { step_types: [{ ...step, ...change }] }, false);
}
const outcome = ajv.getSchema(`${schema.$id}#/$defs/stepOutcome`);
check("step outcome", outcome, { status: "succeeded", outputs: { count: "1" } });
check("unconfirmed status", outcome, {}, false);
check("non-string output", outcome, { status: "succeeded", outputs: { count: 1 } }, false);
const source = { id: "review", source: "Keep notes." };
check("bundle", registration, {
  definitions: { agents: [source], composites: [source], workflows: [source], skills: [source] },
});
for (const definitions of [
  { skils: [source] },
  { skills: [source, source] },
  { skills: [{ ...source, id: "acme.kit/review" }] },
  { skills: [{ ...source, source: 42 }] },
]) {
  check("invalid bundle", registration, { definitions }, false);
}
check("contributions", manifest, json("examples/contributions.json"));
check("invalid contributions", manifest, json("examples/invalid-contributions.json"), false);
const ack = ajv.getSchema(`${schema.$id}#/$defs/ack`);
const evidence = ajv.getSchema(`${schema.$id}#/$defs/evidence`);
for (const [file, validate, valid] of [
  ["requests.ndjson", rpc, true],
  ["telemetry-ack.ndjson", ack, true],
  ["invalid-telemetry-ack.ndjson", ack, false],
  ["invalid.ndjson", rpc, false],
  ["evidence.ndjson", evidence, true],
  ["invalid-evidence.ndjson", evidence, false],
]) {
  const frames = read(`examples/${file}`).split("\n");
  frames.forEach((line, i) => check(`${file}:${i + 1}`, validate, JSON.parse(line), valid));
}

const validatePackage = ajv.compile(json("package.schema.json"));
const studio = json("../../examples/native-module/themes/module.json");
check("color themes", validatePackage, studio);
const [theme] = studio.manifest.contributions.themes;
check("unsupported theme API", manifest, { ...studio.manifest, api_version: { major: 0, minor: 9 } }, false);
for (const change of [{ title: " " }, { dark: {} }, { light: { ...theme.light, accent: "#xx33AA" } }]) {
  check("invalid theme", manifest, {
    ...studio.manifest, contributions: { themes: [{ ...theme, ...change }] },
  }, false);
}
const notes = json("examples/acme.notes/module.json");
check("package", validatePackage, notes);
for (const entrypoint of ["", "/bin/notes", "../notes", "bin/../notes", "bin//notes", "bin\\notes", "bin/."]) {
  check("invalid entrypoint", validatePackage, { ...notes, entrypoint }, false);
}
for (const id of ["external", "bruk.github", "bad/id"]) {
  check("reserved or invalid id", validatePackage, { ...notes, manifest: { ...notes.manifest, id } }, false);
}

const secretReply = ajv.getSchema(`${schema.$id}#/$defs/secretReply`);
const secretFeature = ["secret.provider.v1"];
for (const operations of [["stores", "read", "find"], ["stores", "read", "create"], ["stores", "read", "create", "status"]]) {
  const secret_provider = { version: 1, operations, stable_item_ids: false };
  const manifest = { ...notes.manifest, api_version: { major: 0, minor: 11 }, contributions: { secret_provider } };
  const pkg = { ...notes, manifest, features: secretFeature, required_features: secretFeature };
  check("vault", validatePackage, pkg);
  check("provider registration", registration, { secret_provider });
  for (const key of ["features", "required_features"]) check("missing feature", validatePackage, { ...pkg, [key]: [] }, false);
  for (const change of [{version: 2}, {operations: ["read"]}, {operations: [...operations, "delete"]}, {operations: [...operations, "read"]}]) {
    check("unsupported declaration", registration, { secret_provider: { ...secret_provider, ...change } }, false);
  }
}
for (const line of read("examples/secret-provider.ndjson").split("\n")) {
  const frame = JSON.parse(line);
  check("provider frame", rpc, frame);
  if (frame.result) check("provider reply", secretReply, frame.result);
  if (frame.method === "secret.status") {
    frame.params.request.value = "dev";
    check("mutation in status", rpc, frame, false);
  }
}
