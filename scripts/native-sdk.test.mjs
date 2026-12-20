// A host written against the published frames, independent of the SDK and
// black-box checker. Run through pnpm test:native-sdk for a fresh build.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const workspace = fileURLToPath(new URL("../examples/native-module", import.meta.url));
const frames = fileURLToPath(new URL("../protocol/1.0/examples", import.meta.url));
const binary = join(process.env.BRUK_TEST_MODULES, "notes");
const fixture = (name) => JSON.parse(readFileSync(join(frames, name), "utf8"));

test("Notes builds independently with only the module API, protocol and SDK from Bruk", () => {
  const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--frozen", "--format-version=1"], {
    cwd: workspace, timeout: 60_000, killSignal: "SIGKILL", maxBuffer: 16 * 1024 * 1024,
  }));
  assert.equal(metadata.workspace_root, workspace);
  const bruk = metadata.packages.map(({ name }) => name).filter(name => name.startsWith("factory-"));
  assert.deepEqual(bruk.sort(), ["factory-module-api", "factory-module-protocol", "factory-module-sdk"]);
});

test("the package manifest matches the published package and hello reply", () => {
  const pkg = JSON.parse(readFileSync(join(workspace, "module.json"), "utf8"));
  assert.deepEqual(pkg, fixture("acme.notes/module.json"));
  const { entrypoint, ...hello } = pkg;
  assert.equal(entrypoint, "bin/notes");
  assert.deepEqual(hello, fixture("hello-result.json").result);
});

async function session(exercise, { status = 0, initialized = true } = {}) {
  const home = mkdtempSync(join(tmpdir(), "bruk-sdk-"));
  const child = spawn(binary, [], { cwd: home, env: { HOME: home }, detached: true });
  const closed = new Promise(resolve => child.once("close", resolve));
  const { promise: failure, reject } = Promise.withResolvers();
  // Node can exit on SIGTERM before running asynchronous finally blocks.
  // Signal the detached group synchronously and clear its ID on success.
  let group = child.pid;
  function stopGroup() {
    if (!group) return true;
    try {
      process.kill(-group, "SIGKILL");
    } catch (error) {
      // An exited process awaiting reap can briefly report EPERM on macOS.
      if (error.code === "EPERM") return false;
      if (error.code !== "ESRCH") throw error;
    }
    group = undefined;
    return true;
  }
  const cleanup = () => {
    try {
      stopGroup();
    } finally {
      rmSync(home, { recursive: true, force: true });
    }
  };
  const interrupt = () => {
    stopGroup();
    reject(new Error("SDK host interrupted"));
  };
  const timer = setTimeout(() => reject(new Error("SDK exchange exceeded 10 seconds")), 10_000);
  process.once("exit", cleanup);
  process.prependOnceListener("SIGINT", interrupt);
  process.prependOnceListener("SIGTERM", interrupt);
  for (const source of [child, child.stdin, child.stdout, child.stderr]) source.on("error", reject);

  let logs = "";
  child.stderr.setEncoding("utf8").on("data", chunk => {
    if (logs.length + chunk.length > 64 * 1024) reject(new Error("excessive SDK diagnostics"));
    else logs += chunk;
  });

  // Exactly one bounded, LF-terminated reply per request, even across chunks.
  let waiting;
  const line = Buffer.alloc(8 * 1024 * 1024);
  let used = 0;
  child.stdout.on("data", chunk => {
    const lf = chunk.indexOf(10);
    if (!waiting || (lf >= 0 && lf !== chunk.length - 1)) {
      return reject(new Error("unexpected SDK stdout"));
    }
    const end = lf < 0 ? chunk.length : lf;
    if (used + end > line.length) return reject(new Error("SDK reply exceeds 8 MiB"));
    used += chunk.copy(line, used, 0, end);
    if (lf < 0) return;
    waiting.resolve(line.subarray(0, used));
    used = 0;
    waiting = undefined;
  });
  child.stdout.on("end", () => {
    if (waiting) reject(new Error("missing or incomplete SDK reply"));
  });

  async function call(request) {
    assert.ok(!child.stdout.readableEnded, `disconnected before ${request.method}`);
    const reply = waiting = Promise.withResolvers();
    child.stdin.write(JSON.stringify(request) + "\n");
    const bytes = await reply.promise;
    const frame = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes));
    assert.equal(frame.jsonrpc, "2.0");
    assert.equal(frame.id, request.id, request.method);
    return frame;
  }

  async function check() {
    await exercise(call, () => child.stdin.end());
    assert.equal(await closed, status, "SDK exit code");
    const events = logs.split(/\r?\n/).filter(line => line.startsWith("Notes "));
    assert.deepEqual(events, initialized ? ["Notes initialized", "Notes stopped"] : []);
  }

  try {
    await Promise.race([failure, check()]);
  } finally {
    clearTimeout(timer);
    try {
      child.stdin.destroy();
      child.stdout.destroy();
      child.stderr.destroy();
      if (!stopGroup()) {
        await Promise.race([closed, delay(100)]);
        assert.ok(stopGroup(), "could not stop the SDK process group");
      }
      await closed;
    } finally {
      process.off("SIGINT", interrupt);
      process.off("SIGTERM", interrupt);
      process.off("exit", cleanup);
      cleanup();
    }
  }
}

async function refused(call, request) {
  const reply = await call(request);
  assert.ok(!("result" in reply));
  assert.equal(reply.error.code, -32602, request.method);
}

async function hello(call) {
  const reply = await call(fixture("hello.json"));
  // The SDK serializer may spell out defaults omitted by the declaration.
  const manifest = reply.result.manifest;
  for (const [key, value] of Object.entries({
    description: "", author: null, homepage_url: null, license: null,
  })) {
    if (key in manifest) assert.equal(manifest[key], value);
    delete manifest[key];
  }
  if ("agent_providers" in manifest.contributions) {
    assert.deepEqual(manifest.contributions.agent_providers, []);
    delete manifest.contributions.agent_providers;
  }
  assert.deepEqual(reply, fixture("hello-result.json"));
}

async function initialize(call) {
  await hello(call);
  assert.deepEqual(await call(fixture("init.json")), fixture("init-result.json"));
}

test("Notes initializes once, rejects repeated init and an unknown callback, then shuts down", () =>
  session(async call => {
    await initialize(call);
    await refused(call, { ...fixture("init.json"), id: 3 });
    await refused(call, {
      jsonrpc: "2.0", id: 4, method: "callback.exit", params: { handle: 1, value: {} },
    });
    const requests = readFileSync(join(frames, "requests.ndjson"), "utf8").trim().split("\n").map(JSON.parse);
    const shutdown = requests.find(frame => frame.method === "module.shutdown");
    const stopped = requests.find(frame => frame.id === shutdown.id && "result" in frame);
    assert.deepEqual(await call(shutdown), stopped);
  }));

test("host disconnect stops initialized Notes and reports failure", () =>
  session(async (call, disconnect) => {
    await initialize(call);
    disconnect();
  }, { status: 1 }));

const startupFailure = { status: 1, initialized: false };
test("init before hello is rejected", () =>
  session(call => refused(call, fixture("init.json")), startupFailure));

test("a second hello is rejected", () =>
  session(async call => {
    await hello(call);
    await refused(call, { ...fixture("hello.json"), id: 2 });
  }, startupFailure));

for (const [field, value] of [
  ["protocol", { major: 2, minor: 0 }],
  ["api_version", { major: 0, minor: 5 }],
]) {
  test(`hello refuses an incompatible ${field}`, () =>
    session(call => {
      const offer = fixture("hello.json");
      offer.params[field] = value;
      return refused(call, offer);
    }, startupFailure));
}

for (const [field, value] of [
  ["protocol", { major: 1, minor: 1 }],
  ["api_version", { major: 0, minor: 10 }],
  ["features", ["operation.verify"]],
]) {
  test(`init cannot change the negotiated ${field}`, () =>
    session(async call => {
      await hello(call);
      const init = fixture("init.json");
      init.params[field] = value;
      await refused(call, init);
    }, startupFailure));
}
