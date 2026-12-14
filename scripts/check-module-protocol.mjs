// Check the public examples offline. A JSON-RPC response has no method, so the
// recipient validates the result against the schema of the outstanding request.
import { readFileSync } from "node:fs";
import Ajv from "ajv/dist/2020.js";

const base = new URL("../protocol/1.0/", import.meta.url);
const read = (file) => readFileSync(new URL(file, base), "utf8").trim();
const json = (file) => JSON.parse(read(file));
const ajv = new Ajv({ strict: true, strictRequired: false });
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
const registration = ajv.getSchema(`${schema.$id}#/$defs/initResult`);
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
const notes = json("examples/acme.notes/module.json");
check("package", validatePackage, notes);
for (const entrypoint of ["", "/bin/notes", "../notes", "bin/../notes", "bin//notes", "bin\\notes", "bin/."]) {
  check("invalid entrypoint", validatePackage, { ...notes, entrypoint }, false);
}
for (const id of ["external", "bruk.github", "bad/id"]) {
  check("reserved or invalid id", validatePackage, { ...notes, manifest: { ...notes.manifest, id } }, false);
}
