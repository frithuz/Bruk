#!/usr/bin/env node
// Invalid module for black-box checks. Use only with fake test data.
async function run() {
  // The orphan shares the module's process group. Bound its lifetime even
  // when somebody runs this fixture by hand without a checker.
  if (process.argv[2] === "--helper") {
    setTimeout(() => {}, 30_000);
    return;
  }

  // Also works when copied to an extensionless package entrypoint.
  const { spawn } = await import("node:child_process");
  const { existsSync, readFileSync, writeFileSync } = await import("node:fs");
  const { createInterface } = await import("node:readline");
  const secret = "private-test-value";
  console.error(secret);
  const fault = existsSync("fault") ? readFileSync("fault", "utf8").trim() : "malformed";
  // Make accidental launch observable even before a host sends its first frame.
  if (fault === "orphan") writeFileSync("trace", "started");
  const input = createInterface({ input: process.stdin });
  for await (const line of input) {
    const reply = { jsonrpc: "2.0", id: JSON.parse(line).id };
    const send = (fields) => console.log(JSON.stringify({ ...reply, ...fields }));
    switch (fault) {
      case "malformed":
        console.log("banner " + secret);
        break;
      case "oversize":
        console.log(secret.repeat(500_000));
        break;
      case "queue":
        process.stdout.write((JSON.stringify({ ...reply, result: null }) + "\n").repeat(1024));
        break;
      case "queue-bytes":
        // Three valid frames of about 6 MiB each, below both individual limits.
        for (let i = 0; i < 3; i++) send({ result: secret.repeat(350_000) });
        break;
      case "orphan": {
        const child = spawn(process.execPath, [process.argv[1], "--helper"], { stdio: "inherit" });
        writeFileSync("trace", JSON.stringify({
          pid: child.pid, home: process.env.HOME, ambient: "BRUK_TEST_CREDENTIAL" in process.env,
        }));
        send({ error: { code: -32603, message: secret } });
        break;
      }
      case "disagree": {
        const hello = JSON.parse(readFileSync("module.json", "utf8"));
        delete hello.entrypoint;
        hello.manifest.version = secret;
        send({ result: hello });
        break;
      }
      case "wrong-id":
        send({ id: 999, result: secret });
        break;
    }
    return;
  }
}

process.stdout.on("error", () => process.exit(1));
run().catch(() => { process.exitCode = 1; });
