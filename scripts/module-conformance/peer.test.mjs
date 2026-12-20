import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { example, Failure } from "./contracts.mjs";
import { withPeer } from "./peer.mjs";
import { scenario } from "./scenario.mjs";

const executable = fileURLToPath(new URL("../../protocol/1.0/examples/broken.mjs", import.meta.url));
for (const [fault, limit] of [["queue", "64 frames"], ["queue-bytes", "16 MiB"]]) {
  test(`a flood of replies cannot grow the unread queue past ${limit}`, async (t) => {
    const directory = await mkdtemp(join(tmpdir(), "bruk-flood-"));
    t.after(() => rm(directory, { recursive: true, force: true }));
    await writeFile(join(directory, "fault"), fault);
    await assert.rejects(withPeer({ directory, executable }, async (peer) => {
      await peer.send(example("hello"));
      await peer.exit(false);
    }), {
      constructor: Failure,
      message: "stdout: limit the unread queue to 64 frames and 16 MiB",
    });
  });
}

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
