import { isDeepStrictEqual } from "node:util";
import { example, Failure, requestExample, schema } from "./contracts.mjs";
import { withPeer } from "./peer.mjs";

// The SDK serializes defaults that a hand-written package may omit.
function declaration({ protocol, features = [], required_features = [], manifest }) {
  const contributions = {
    settings_pane: false, agent_providers: [], step_types: [], issue_sources: [],
    ...manifest.contributions,
  };
  if (contributions.secret_provider) contributions.secret_provider = normalized(contributions.secret_provider);
  if (contributions.exporter) contributions.exporter = { links: false, ...contributions.exporter };
  for (const [kind, defaults] of Object.entries({
    commands: { description: "", keywords: [], shortcut: null, when: null },
    views: { description: "" },
    sidebar_sections: { collapsed: false, when: null },
    inspector_panels: { step_kinds: [], when: null },
    run_tabs: { when: null },
    menu_items: { title: null, when: null },
    toolbar_items: { tooltip: null, icon: null, when: null },
    statusbar_items: { tooltip: null, icon: null, when: null },
  })) {
    contributions[kind] = (contributions[kind] ?? []).map((item) => ({ ...defaults, ...item }));
  }
  const colors = (palette) => Object.fromEntries(Object.entries(palette)
    .filter(([, value]) => value != null).map(([key, value]) => [key, value.toUpperCase()]));
  contributions.themes = (contributions.themes ?? []).map((theme) => ({
    ...theme, light: colors(theme.light), dark: colors(theme.dark),
  }));
  contributions.definitions = {
    agents: [], composites: [], workflows: [], skills: [], ...contributions.definitions,
  };
  const capabilities = (manifest.capabilities ?? []).map((cap) => {
    if (cap.kind === "network") return { hosts: [], ...cap };
    if (cap.kind === "process") return { allow_login_shell_path: false, ...cap };
    return cap;
  });
  return {
    protocol, features, required_features,
    manifest: {
      description: "", author: null, homepage_url: null, license: null,
      ...manifest, contributions, capabilities,
    },
  };
}

function select(pkg, offer) {
  const api = pkg.manifest.api_version;
  if (pkg.protocol.major !== offer.protocol.major) {
    throw new Failure("module.json: use a compatible protocol major");
  }
  if (api.major !== offer.api_version.major || api.minor > offer.api_version.minor) {
    throw new Failure("module.json: select a supported module API version");
  }
  const features = offer.features.filter((f) => pkg.features.includes(f));
  if (pkg.required_features.some((f) => !features.includes(f))) {
    throw new Failure("module.json: required features must be supported by both module and host");
  }
  const init = example("init");
  init.params.protocol.minor = Math.min(offer.protocol.minor, pkg.protocol.minor);
  init.params.api_version = api;
  init.params.host.api_version = offer.api_version;
  init.params.features = features;
  return init;
}

function normalized(provider) {
  return provider && { ...provider, operations: [...provider.operations].sort() };
}

function registration(result, declared, features) {
  if (!isDeepStrictEqual(normalized(result.secret_provider), declared.secret_provider) ||
      (result.secret_provider && !features.includes("secret.provider.v1"))) {
    throw new Failure("module.init: negotiate secret.provider.v1 and register the declared operations");
  }
  schema("initResult", result, "module.init");
  for (const field of ["settings_pane", "commands", "views"]) {
    const expected = field === "settings_pane" ? declared[field] : declared[field].length > 0;
    if ((result[field] ?? false) !== expected) {
      throw new Failure(`module.init: register ${field} exactly as declared`);
    }
  }
  if (!isDeepStrictEqual(result.artifact_exporter, declared.artifact_exporter) ||
      (result.artifact_exporter && !features.includes("artifact.export.v1"))) {
    throw new Failure("module.init: negotiate artifact.export.v1 and register the declared artifact exporter");
  }
  const feature = result.exporter?.logs ? "telemetry.export.v2" : "telemetry.export.v1";
  if (!isDeepStrictEqual(result.exporter, declared.exporter) ||
      (result.exporter && !features.includes(feature))) {
    throw new Failure(`module.init: negotiate ${feature} and register the declared signals`);
  }
  function ids(field, descriptors = [], expected) {
    const missing = new Set(expected);
    if (descriptors.some(({ id }) => !missing.delete(id)) || missing.size) {
      throw new Failure(`module.init: return each declared ${field} ID exactly once`);
    }
  }
  for (const field of ["agent_providers", "issue_sources", "step_types"]) {
    ids(field, result[field], declared[field]);
  }
  for (const kind of ["agents", "composites", "workflows", "skills"]) {
    ids(kind, result.definitions?.[kind], declared.definitions[kind]);
  }
  for (const [field, kind] of [["step_verifiers", "step_types"], ["comment_verifiers", "issue_sources"]]) {
    const eligible = new Set(features.includes("operation.verify") ? declared[kind] : []);
    if (result[field]?.some((id) => !eligible.has(id))) {
      throw new Failure(`module.init: ${field} require operation.verify and a declared ID`);
    }
  }
}

// Only answer predictable local services during startup and settings probes.
// Never execute a requested program, use the network or look up a credential.
function services(peer) {
  const settings = new Map();
  return ({ method, params }) => {
    switch (method) {
      case "host.settings.load":
        return settings.get(params.scope.project_id) ?? {};
      case "host.settings.save":
        settings.set(params.scope.project_id, params.values);
        return null;
      case "host.storage.data_dir":
      case "host.storage.cache_dir":
        return peer.home;
      case "host.secrets.get":
      case "host.log.log":
      case "host.ui_refresh.refresh_view":
      case "host.notifications.notify":
      case "host.notifications.clear":
        return null;
      default:
        throw new Failure("host callback: use a supported offline service during startup or settings");
    }
  };
}

async function call(peer, request, service, reject) {
  const { method } = request;
  await peer.send(request);
  for (;;) {
    const reply = await peer.read();
    if (reply.method) {
      if (!service || !reply.method.startsWith("host.")) {
        throw new Failure(`${method}: unexpected callback before the reply`);
      }
      await peer.send({ jsonrpc: "2.0", id: reply.id, result: service(reply) });
      continue;
    }
    if (reply.id !== request.id) throw new Failure(`${method}: echo the request ID`);
    if (reject) {
      if (reply.error?.code !== -32602) throw new Failure(`${method}: reject ${reject} with -32602`);
    } else if (reply.error) {
      throw new Failure(`${method}: valid request returned an error, check the module handler`);
    }
    return reply.result;
  }
}

async function greet(peer, pkg, hello) {
  const result = await call(peer, hello);
  schema("helloResult", result, "module.hello");
  if (!isDeepStrictEqual(declaration(result), pkg)) {
    throw new Failure("module.hello: match the protocol, features and manifest in module.json");
  }
}

async function settings(peer, service, api) {
  const pane = await call(peer, requestExample("settings.settings_schema"), service);
  if (!Array.isArray(pane?.sections) || pane.sections.some((section) =>
    typeof section?.id !== "string" || !Array.isArray(section.items))) {
    throw new Failure("settings.settings_schema: return sections with IDs and item lists");
  }
  for (const section of pane.sections) {
    for (const item of section.items) {
      if (item?.private_input === undefined) continue;
      schema("privateAction", item, "settings.settings_schema");
      if (api.minor < 11 || Buffer.byteLength(item.private_input) > 256) {
        throw new Failure("settings.settings_schema: private input needs API 0.11 and a label of up to 256 bytes");
      }
    }
  }
  const problems = await call(peer, {
    jsonrpc: "2.0", id: 4, method: "settings.validate_settings", params: { values: {} },
  }, service);
  if (!Array.isArray(problems) || problems.some((problem) =>
    typeof problem?.field !== "string" || typeof problem.message !== "string")) {
    throw new Failure("settings.validate_settings: return a list of field and message pairs");
  }
}

export async function checkLifecycle(target, packageJson, exercise) {
  const pkg = declaration(packageJson);
  const hello = example("hello");
  const init = select(pkg, hello.params);
  const declared = pkg.manifest.contributions;

  async function initialize(peer, offer, selection) {
    await greet(peer, pkg, offer);
    const service = services(peer);
    const result = await call(peer, selection, service);
    registration(result, declared, selection.params.features);
    return { result, service };
  }

  await withPeer(target, async (peer) => {
    const { result, service } = await initialize(peer, hello, init);
    if (declared.settings_pane) await settings(peer, service, pkg.manifest.api_version);
    await exercise(peer, result, init.params.features);
    const shutdown = requestExample("module.shutdown");
    shutdown.id = Number.MAX_SAFE_INTEGER; // Scenario requests start at 100.
    if (await call(peer, shutdown, service) !== null) {
      throw new Failure("module.shutdown: return null on success");
    }
    await peer.exit();
  });

  // A newer host may omit optional features. Exercise the lower protocol
  // minor and the module's API independently, then lose stdin after init.
  await withPeer(target, async (peer) => {
    const newer = example("hello");
    newer.params.protocol.minor++;
    newer.params.api_version.minor++;
    newer.params.features = hello.params.features.filter((f) => pkg.required_features.includes(f));
    await initialize(peer, newer, select(pkg, newer.params));
    await peer.disconnect();
    await peer.exit(false);
  });

  // A rejected startup may terminate the connection. Use a fresh process
  // for each case so the rejection cannot be due to an earlier failure.
  async function refused(reason, request, prepare) {
    await withPeer(target, async (peer) => {
      if (prepare) await prepare(peer);
      await call(peer, request, undefined, reason);
      await peer.disconnect();
      await peer.exit(false);
    });
  }
  const start = (peer) => greet(peer, pkg, hello);
  await refused("init before hello", init);
  await refused("a second hello", { ...hello, id: 2 }, start);
  await refused("a second init", { ...init, id: 3 }, (peer) => initialize(peer, hello, init));
  for (const field of ["protocol", "api_version"]) {
    const incompatible = example("hello");
    incompatible.params[field].major++;
    await refused(`an incompatible ${field} major`, incompatible);
    const changed = structuredClone(init);
    changed.params[field].minor++;
    await refused(`a changed ${field} selection`, changed, start);
  }
  if (pkg.manifest.api_version.minor > 0) {
    const older = example("hello");
    older.params.api_version.minor = pkg.manifest.api_version.minor - 1;
    await refused("an unsupported API minor", older);
  }
  if (pkg.required_features.length) {
    const missing = example("hello");
    missing.params.features = [];
    await refused("missing required features", missing);
  }
  const different = structuredClone(init);
  different.params.features = init.params.features.length ? [] : ["operation.verify"];
  await refused("a changed feature selection", different, start);
  const host = structuredClone(init);
  host.params.host.api_version.minor++;
  await refused("a changed host API version", host, start);
}
