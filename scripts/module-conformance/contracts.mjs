import { readFileSync } from "node:fs";
import Ajv from "ajv/dist/2020.js";

// Only print diagnostics constructed here or in the checks. Exceptions from
// JSON.parse, paths, validation errors and module messages may quote secrets.
export class Failure extends Error {}

const root = new URL("../../protocol/1.0/", import.meta.url);
const read = (file) => readFileSync(new URL(file, root), "utf8");
export const example = (name) => JSON.parse(read(`examples/${name}.json`));
export function requestExample(method) {
  return read("examples/requests.ndjson").trim().split("\n").map(JSON.parse)
    .find((frame) => frame.method === method);
}

const ajv = new Ajv({ strict: true, strictRequired: false });
ajv.addSchema(JSON.parse(read("../../examples/workflow-events/schema.json")), "https://bruk.local/examples/workflow-events/schema.json");
const rpc = JSON.parse(read("rpc.schema.json"));
const validators = {
  manifest: ajv.compile(JSON.parse(read("manifest.schema.json"))),
  rpc: ajv.compile(rpc),
  package: ajv.compile(JSON.parse(read("package.schema.json"))),
};

export function schema(name, value, label) {
  const validate = Object.hasOwn(validators, name) ? validators[name]
    : ajv.getSchema(`${rpc.$id}#/$defs/${name}`);
  if (!validate(value)) {
    // schemaPath refers only to the public contract. instancePath can
    // contain arbitrary keys from the module.
    const path = validate.errors[0].schemaPath;
    throw new Failure(`${label}: check the ${name} schema at ${path}`);
  }
}
