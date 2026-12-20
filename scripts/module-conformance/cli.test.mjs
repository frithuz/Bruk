// Invoke the public checker as an author would. Do not import its contracts,
// request dispatch or report formatting into the expected results.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import {
  copyFileSync, cpSync, existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const checker = join(root, "scripts/module-conformance.mjs");
const examples = join(root, "protocol/1.0/examples");
const notes = join(examples, "acme.notes");
const probe = join(examples, "acme.probe");
const rust = join(root, "examples/native-module");
const built = process.env.BRUK_TEST_MODULES;
const secret = "private-test-value";

function scratch(t) {
  const path = mkdtempSync(join(tmpdir(), "Bruk conformance "));
  const cleanup = () => rmSync(path, { recursive: true, force: true });
  process.once("exit", cleanup);
  t.after(() => {
    process.off("exit", cleanup);
    cleanup();
  });
  return path;
}

async function check(t, args, failure, homes = scratch(t)) {
  const { promise, resolve } = Promise.withResolvers();
  const child = execFile(process.execPath, [checker, ...args], {
    env: { HOME: homes, TMPDIR: homes, PATH: process.env.PATH, BRUK_TEST_CREDENTIAL: secret },
    maxBuffer: 64 * 1024,
  }, (error, stdout, stderr) => resolve({ status: error ? error.code : 0, stdout, stderr }));

  // Give the checker time to stop its own detached peer on interruption.
  let grace;
  const stop = () => {
    if (grace) return;
    child.kill("SIGTERM");
    grace = setTimeout(() => child.kill("SIGKILL"), 2000);
  };
  const timeout = setTimeout(stop, 60_000);
  // Forward the signal before the runner removes the temporary profiles,
  // even when it exits without waiting for the test's promise.
  process.prependOnceListener("exit", stop);
  process.prependOnceListener("SIGINT", stop);
  process.prependOnceListener("SIGTERM", stop);
  try {
    const { status, stdout, stderr } = await promise;
    // No raw child error or output in a failed assertion before this check.
    assert.ok(!(stdout + stderr).includes(secret), "checker disclosed a private value");
    assert.ok(!grace, "checker timed out or was interrupted");
    assert.equal(readdirSync(homes).length, 0, "checker left a temporary profile");
    assert.equal(status, failure ? 1 : 0, stdout + stderr);
    if (failure) {
      assert.equal(stdout, "");
      assert.match(stderr, failure);
      return stderr;
    }
    assert.equal(stderr, "");
    assert.match(stdout, /^PASS package, handshake, feature negotiation and lifecycle\n/);
    if (args.includes("--scenario")) assert.match(stdout, /^PASS contribution scenario$/m);
    assert.match(stdout, /PASS framing, limits and disconnect\n$/);
    return stdout;
  } finally {
    clearTimeout(timeout);
    clearTimeout(grace);
    process.off("exit", stop);
    process.off("SIGINT", stop);
    process.off("SIGTERM", stop);
  }
}

test("independent Notes and the SDK produce identical lifecycle and transport reports", async t => {
  const report = await check(t, [notes]);
  assert.equal(await check(t, [rust, "--executable", join(built, "notes")]), report);
});

test("packaged Greeting passes the author walkthrough", async t => {
  await check(t, [join(built, "acme.greeting"), "--scenario", join(rust, "greeting/scenario.json")]);
});

test("Probe callbacks, cancellation and late replies agree with the SDK", async t => {
  const args = [probe, "--scenario", join(probe, "scenario.json")];
  const report = await check(t, args);
  assert.equal(await check(t, [...args, "--executable", join(built, "probe")]), report);
});

test("Probe can require an offered feature", async t => {
  const directory = join(scratch(t), "acme.probe");
  cpSync(probe, directory, { recursive: true });
  const path = join(directory, "module.json");
  const declaration = JSON.parse(readFileSync(path));
  declaration.required_features = ["operation.verify"];
  writeFileSync(path, JSON.stringify(declaration));
  await check(t, [directory, "--scenario", join(directory, "scenario.json")]);
});

test("scenario failures identify the step and operation without exposing values", async t => {
  const path = join(scratch(t), "scenario.json");
  const args = [probe, "--scenario", path];
  const scenario = JSON.parse(readFileSync(join(probe, "scenario.json")));
  scenario.steps.at(-1).result = { message: secret };
  writeFileSync(path, JSON.stringify(scenario));
  await check(t, args, /^FAIL scenario step 3 \(command\.run_command\): expected the exact scenario result/);

  scenario.steps[0].callbacks[0].params.request.headers = { test: secret };
  writeFileSync(path, JSON.stringify(scenario));
  await check(t, args, /^FAIL scenario step 1 \(command\.run_command\) callback 1 \(host\.http\.get\): check callback order/);

  scenario.steps[0].method = secret;
  writeFileSync(path, JSON.stringify(scenario));
  await check(t, args, /^FAIL scenario step 1: check the rpc schema/);
});

function broken(t, fault) {
  const directory = join(scratch(t), "acme.notes");
  cpSync(notes, directory, { recursive: true });
  copyFileSync(join(examples, "broken.mjs"), join(directory, "bin/notes"));
  writeFileSync(join(directory, "fault"), fault);
  return directory;
}

for (const [fault, reason] of [
  ["malformed", /^FAIL stdout: write one UTF-8 JSON object per line/],
  ["oversize", /^FAIL stdout: limit each frame to 8 MiB before LF/],
  ["wrong-id", /^FAIL module\.hello: echo the request ID/],
  ["disagree", /^FAIL module\.hello: match the protocol, features and manifest/],
]) {
  test(`${fault} produces a repeatable diagnostic without exposing peer output`, async t => {
    const args = [broken(t, fault)];
    const report = await check(t, args, reason);
    assert.equal(await check(t, args, reason), report);
  });
}

test("a rejected reply exposes no credential and leaves no profile or helper", async t => {
  const directory = broken(t, "orphan");
  const homes = scratch(t);
  await check(t, [directory], /^FAIL module\.hello: valid request returned an error/, homes);
  const { ambient, home, pid } = JSON.parse(readFileSync(join(directory, "trace")));
  assert.equal(ambient, false);
  assert.equal(dirname(home), homes);
  assert.equal(existsSync(home), false);
  assert.ok(Number.isSafeInteger(pid) && pid > 1);
  const deadline = performance.now() + 3000;
  while (performance.now() < deadline) {
    try {
      process.kill(pid, 0);
    } catch (error) {
      if (error.code === "ESRCH") return;
      throw error;
    }
    await delay(50);
  }
  assert.fail("checker left the helper running");
});

for (const [label, delta, reason] of [
  ["entrypoint", { entrypoint: "../" + secret }, /^FAIL module\.json: check the package schema at #\/properties\/entrypoint/],
  ["required feature", { features: [secret], required_features: [secret] }, /^FAIL module\.json: required features must be supported/],
  ["protocol", { protocol: { major: 2, minor: 0 } }, /^FAIL module\.json: use a compatible protocol major/],
]) {
  test(`reject an invalid ${label} before launching the entrypoint`, async t => {
    const directory = broken(t, "orphan");
    const path = join(directory, "module.json");
    writeFileSync(path, JSON.stringify({ ...JSON.parse(readFileSync(path)), ...delta }));
    await check(t, [directory], reason);
    assert.equal(existsSync(join(directory, "trace")), false);
  });
}
