#!/usr/bin/env node
// Run only on a trusted program. A temporary HOME isolates ordinary profile
// writes but cannot limit the native privileges of a module.
import { accessSync, constants, lstatSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { Failure, schema } from "./module-conformance/contracts.mjs";
import { checkLifecycle } from "./module-conformance/lifecycle.mjs";
import { checkTransport } from "./module-conformance/peer.mjs";
import { scenario } from "./module-conformance/scenario.mjs";

const usage = "Usage: node scripts/module-conformance.mjs <package-dir> [--executable <path>] [--scenario <json-file>]";

function load(file, label) {
  try {
    const info = lstatSync(file);
    if (info.isFile() && info.size <= 8 * 1024 * 1024) {
      return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(readFileSync(file)));
    }
  } catch {
    // Keep paths and JSON fragments out of the report.
  }
  throw new Failure(`${label}: supply a regular UTF-8 JSON file of at most 8 MiB`);
}

function program(directory, entrypoint, override) {
  try {
    let path = directory;
    if (override) {
      path = resolve(override);
    } else {
      for (const part of entrypoint.split("/")) {
        path = join(path, part);
        if (lstatSync(path).isSymbolicLink()) throw new Failure("entrypoint: remove symbolic links");
      }
    }
    if (lstatSync(path).isFile()) {
      accessSync(path, constants.X_OK);
      return path;
    }
  } catch (error) {
    if (error instanceof Failure) throw error;
  }
  throw new Failure("entrypoint: build the program and give it executable permissions");
}

async function main() {
  const { values, positionals } = parseArgs({
    options: { executable: { type: "string" }, scenario: { type: "string" }, help: { type: "boolean" } },
    allowPositionals: true,
  });
  if (values.help) return console.log(usage);
  if (positionals.length !== 1) throw new Failure(usage);
  const directory = resolve(positionals[0]);
  const pkg = load(join(directory, "module.json"), "module.json");
  schema("package", pkg, "module.json");
  const executable = program(directory, pkg.entrypoint, values.executable);
  const exercise = values.scenario ? scenario(load(values.scenario, "scenario")) : async () => {};
  const target = { directory, executable };
  await checkLifecycle(target, pkg, exercise);
  console.log("PASS package, handshake, feature negotiation and lifecycle");
  if (values.scenario) console.log("PASS contribution scenario");
  await checkTransport(target);
  console.log("PASS framing, limits and disconnect");
}

main().catch((error) => {
  const reason = error instanceof Failure ? error.message
    : error.code?.startsWith("ERR_PARSE_ARGS") ? usage : "check the runner installation and package permissions";
  console.error(`FAIL ${reason}`);
  process.exitCode = 1;
});
