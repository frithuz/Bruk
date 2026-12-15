// Run from the checkout with node --test examples/workflow-events/schema.test.mjs.
// These tests cover the portable structural schema. Rust also checks references,
// category membership, relationships between readings and compact byte limits.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv from "ajv/dist/2020.js";

const read = (name) => JSON.parse(readFileSync(new URL(name + ".json", import.meta.url), "utf8"));
const ajv = new Ajv({ strict: true });
const validate = ajv.compile(read("schema"));

test("both declarations and logical records conform", () => {
  for (const file of ["development", "document", "metadata", "occurrence"]) {
    assert.equal(validate(read(file)), true, file + " " + ajv.errorsText(validate.errors));
  }
});

test("reject unsafe declarations and unsupported versions", () => {
  for (const change of [
    (d) => { d.schema_version = 2; },
    (d) => { d.workflow_id = "a".repeat(32); },
    (d) => { d.events["run.metadata"] = { fields: {} }; },
    (d, fields) => { fields.trace_id = { type: "reference" }; },
    (d, fields) => { fields.notes = { type: "string" }; },
    (d, fields) => { fields.criterion.values = ["private note"]; },
    (d, fields) => { fields.criterion.values = Array.from({ length: 33 }, (_, i) => "v" + i); },
  ]) {
    const d = read("document");
    change(d, d.events["publishing.quality_checked"].fields);
    assert.equal(validate(d), false);
  }
});

test("the host can assign opaque identities to private labels", () => {
  const record = read("occurrence");
  record.data.event.execution.workflow_id = "a".repeat(32);
  assert.equal(validate(record), true);
});

test("keep unknown attributes, invalid sizes and device identifiers out of records", () => {
  for (const change of [
    (m) => { m.system.hostname = "private"; },
    (m) => { m.settings.command = "private"; },
    (m) => { m.conditions.available_bytes = -1; },
    (m) => { m.workflow.source_sha256 = "invalid"; },
    (m) => { m.agents = Array(65).fill(m.agents[0]); },
  ]) {
    const record = read("metadata");
    change(record.data["run.metadata"]);
    assert.equal(validate(record), false);
  }
  const record = read("occurrence");
  record.data.event.fields.passed = { boolean: "true" };
  assert.equal(validate(record), false);
});
