// Read a Bruk XState diagram, never start an actor or execute effects.
import { readFileSync } from "node:fs";
import { createGraphFromMachine } from "@statelyai/graph/xstate";
import { getNextTransitions, machineFromJSON } from "xstate";

function graph(definition) {
  if (definition.id !== "s0") throw new Error("Expected an XState diagram export.");
  const machine = machineFromJSON(definition);

  // @statelyai/graph 2.7.1 tests for the old eventSchema property to select
  // the v6 microstep API. beta.12 moved it to schemas.events. Without this
  // adapter it reads a [snapshot, effects] tuple as a v5 snapshot.
  const compatible = Object.create(machine, {
    eventSchema: { value: machine.schemas?.events },
  });
  return createGraphFromMachine(compatible, {
    limit: 1024,
    eventMode: "replaceDefaults",
    // Only the interpreter can complete a parent. Synthesizing a done event
    // here could jump straight to the join while both lanes are pending.
    events: (state) => getNextTransitions(state)
      .filter((edge) => !edge.eventType.startsWith("xstate."))
      .map((edge) => ({ type: edge.eventType })),
  });
}

try {
  const file = process.argv[2];
  if (!file) throw new Error("Usage: pnpm workflow:graph <workflow.xstate.json>");
  const definition = JSON.parse(readFileSync(file === "-" ? 0 : file, "utf8"));
  console.log(JSON.stringify(graph(definition), null, 2));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
