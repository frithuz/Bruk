import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { example, Failure, schema } from "./contracts.mjs";

const maxFrame = 8 * 1024 * 1024;
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function connect({ stdin, stdout }, home, closed, fail) {
  // Bound both a partial line and the backlog before decoding or parsing.
  const line = Buffer.allocUnsafe(maxFrame);
  const frames = [];
  let used = 0, queued = 0, lastId = 0, wake;

  stdout.on("data", (chunk) => {
    for (let start = 0; start < chunk.length;) {
      const lf = chunk.indexOf(10, start);
      const end = lf < 0 ? chunk.length : lf;
      if (used + end - start > maxFrame) return fail("stdout: limit each frame to 8 MiB before LF");
      queued += end - start;
      if (frames.length >= 64 || queued > 2 * maxFrame) {
        return fail("stdout: limit the unread queue to 64 frames and 16 MiB");
      }
      used += chunk.copy(line, used, start, end);
      if (lf < 0) return;
      frames.push(Buffer.from(line.subarray(0, used)));
      used = 0;
      start = lf + 1;
      wake?.();
    }
  });
  stdout.on("end", () => wake?.());
  stdout.on("error", () => fail("stdout: keep the output pipe open until all replies are flushed"));
  stdin.on("error", () => fail("stdin: keep reading until shutdown or disconnection"));

  function write(bytes) {
    return new Promise((resolve) => stdin.write(bytes, (error) => {
      if (error) fail("stdin: module stopped reading during a frame");
      else resolve();
    }));
  }

  return {
    home,
    write,
    async send(frame) {
      schema("rpc", frame, "host frame");
      const bytes = Buffer.from(JSON.stringify(frame) + "\n");
      if (bytes.length > maxFrame + 1) throw new Failure("host frame: limit to 8 MiB before LF");
      await write(bytes);
    },
    async read() {
      if (!frames.length && !stdout.readableEnded) await new Promise((resolve) => { wake = resolve; });
      if (!frames.length) throw new Failure("stdout: expected a complete reply ending in LF before EOF");
      const bytes = frames.shift();
      queued -= bytes.length;
      let frame;
      try {
        frame = JSON.parse(decoder.decode(bytes));
      } catch {
        throw new Failure("stdout: write one UTF-8 JSON object per line and send logs to stderr");
      }
      schema("rpc", frame, "module frame");
      if (frame.method && frame.id) {
        if (frame.id <= lastId) throw new Failure("module request: use increasing IDs per connection");
        lastId = frame.id;
      }
      return frame;
    },
    async disconnect() {
      stdin.end();
    },
    async exit(clean = true) {
      const code = await closed;
      if (used || frames.length) throw new Failure("stdout: remove unexpected output before exit");
      if (code === null || (clean && code !== 0)) throw new Failure("process: expected a normal exit");
    },
  };
}

// Signal the whole group even after the direct child has exited. On macOS
// an exited child waiting to be reaped can briefly make kill return EPERM.
async function stopGroup(pid, closed) {
  if (!pid) return;
  try {
    process.kill(-pid, "SIGKILL");
  } catch (error) {
    if (error.code === "ESRCH") return;
    if (error.code === "EPERM" && closed) {
      await Promise.race([closed, delay(100, undefined, { ref: false })]);
      return stopGroup(pid);
    }
    throw new Failure("process: could not stop the module process group");
  }
}

export async function withPeer({ directory, executable }, fn) {
  const home = await mkdtemp(join(tmpdir(), "bruk-conformance-"));
  try {
    const child = spawn(executable, [], {
      cwd: directory, detached: true, stdio: ["pipe", "pipe", "ignore"],
      env: { HOME: home, TMPDIR: home, PATH: process.env.PATH },
    });
    const closed = new Promise((resolve) => child.once("close", resolve));
    const { promise, reject } = Promise.withResolvers();
    const fail = (reason) => reject(new Failure(reason));
    child.on("error", () => fail("entrypoint: check executable permissions and interpreter"));
    const interrupt = () => fail("process: interrupted");
    process.once("SIGINT", interrupt);
    process.once("SIGTERM", interrupt);
    const deadline = setTimeout(() => fail("timeout: flush replies and exit within 8 seconds"), 8000);
    try {
      return await Promise.race([promise, fn(connect(child, home, closed, fail))]);
    } finally {
      clearTimeout(deadline);
      process.off("SIGINT", interrupt);
      process.off("SIGTERM", interrupt);
      child.stdin.destroy();
      child.stdout.destroy();
      await stopGroup(child.pid, closed);
      await closed;
    }
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}

export async function checkTransport(target) {
  const hello = example("hello");
  const json = JSON.stringify(hello);
  await withPeer(target, async (peer) => {
    const line = Buffer.alloc(maxFrame + 1, 32);
    line.write(json);
    line[maxFrame] = 10;
    await peer.write(line);
    const reply = await peer.read();
    if (reply.id !== hello.id || !("result" in reply)) {
      throw new Failure("8 MiB frame: accept module.hello at the limit, excluding LF");
    }
    schema("helloResult", reply.result, "8 MiB frame: module.hello");
    await peer.disconnect();
    await peer.exit(false);
  });

  const badOffer = example("hello");
  badOffer.params.features = ["!"];
  const invalid = Buffer.from(JSON.stringify(badOffer) + "\n");
  invalid[invalid.indexOf("!")] = 0xff;
  for (const [label, bytes, eof] of [
    ["malformed JSON", Buffer.from("{\n")],
    ["invalid UTF-8", invalid],
    ["zero request ID", Buffer.from(JSON.stringify({ ...hello, id: 0 }) + "\n")],
    ["missing LF", Buffer.from(json), true],
    ["oversize frame", Buffer.alloc(maxFrame + 1, 32)],
  ]) {
    try {
      await withPeer(target, async (peer) => {
        await peer.write(bytes);
        if (eof) await peer.disconnect();
        await peer.exit(false);
      });
    } catch (error) {
      if (!(error instanceof Failure)) throw error;
      throw new Failure(`${label}: close without replying. ${error.message}`);
    }
  }
}
