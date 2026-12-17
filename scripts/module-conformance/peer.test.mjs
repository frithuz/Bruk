import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { example, Failure } from "./contracts.mjs";
import { withPeer } from "./peer.mjs";
import { scenario } from "./scenario.mjs";

test("a flood of small replies cannot grow the unread queue past 64 frames", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "bruk-flood-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const executable = fileURLToPath(new URL("../../protocol/1.0/examples/broken.py", import.meta.url));
  await writeFile(join(directory, "fault"), "queue");
  await assert.rejects(withPeer({ directory, executable }, async (peer) => {
    await peer.send(example("hello"));
    await peer.exit(false);
  }), (error) => error instanceof Failure && /unread queue to 64 frames/.test(error.message));
});

test("provider replies respect approved operations and promised parent identity", async () => {
  const feature = "secret.provider.v1";
  const registration = {
    secret_provider: { version: 1, operations: ["stores", "read", "find"], stable_item_ids: true },
  };
  const params = { interaction: "non_interactive", timeout_ms: 100 };
  const item = { label: "Test", item_id: null, reference: "private-locator", field: "Token" };
  const lookup = {
    method: "secret.find",
    params: { ...params, store: "work", request: { query: "private-query", exact: true } },
    result: { store: "work", result: { Ok: { candidates: [item], next_cursor: null } } },
  };
  const stores = {
    method: "secret.stores", params,
    result: { result: { Ok: [{ id: "work", label: "Work", operations: ["read", "create"], search: false }] } },
  };
  for (const [step, reason] of [[lookup, "parent item IDs"], [stores, "provider declaration"]]) {
    const exercise = scenario({ features: [feature], steps: [step] });
    await assert.rejects(exercise({}, registration, [feature]), error =>
      error instanceof Failure && error.message.includes(reason) && !error.message.includes("private-"));
  }
  lookup.result.result.Ok.next_cursor = "private-cursor";
  assert.throws(() => scenario({ steps: [lookup] }), error =>
    error instanceof Failure && error.message.includes("exact lookup") && !error.message.includes("private-"));
});
