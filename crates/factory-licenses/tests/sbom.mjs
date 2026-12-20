// The unmodified SPDX 2.3.1 schema from the SPDX project (CC BY 3.0).
// https://github.com/spdx/spdx-spec/blob/v2.3.1/schemas/spdx-schema.json
// https://creativecommons.org/licenses/by/3.0/
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import Ajv from "ajv/dist/2019.js";

const read = (file) => JSON.parse(readFileSync(file, "utf8"));
const cdx = read(process.argv[2]);
const spdx = read(process.argv[3]);
const ajv = new Ajv({ strict: true });
const schema = read(new URL("./spdx-2.3.1.schema.json", import.meta.url));
assert(ajv.validate(schema, spdx), ajv.errorsText());
assert.equal(spdx.spdxVersion, "SPDX-2.3");
assert.equal(spdx.SPDXID, "SPDXRef-DOCUMENT");
assert.equal(spdx.dataLicense, "CC0-1.0");
assert.equal(new URL(spdx.documentNamespace).hash, "");
assert(spdx.creationInfo.creators.some((creator) => creator.startsWith("Tool: ")));
for (const property of cdx.metadata.properties) {
  assert(spdx.creationInfo.comment.includes(property.value), property.name);
}

// Match by purl (including version) or by name for the app, std, fonts and embedded data.
// Resolve both graphs through those identities, independently of local reference IDs.
const components = new Map();
const refs = new Map();
const edges = [];
for (const item of [cdx.metadata.component, ...cdx.components]) {
  const key = item.purl ?? item.name;
  components.set(key, item);
  refs.set(item["bom-ref"], key);
  for (const data of item.components ?? []) {
    components.set(data.name, data);
    edges.push([key, "CONTAINS", data.name]);
  }
}
for (const { ref, dependsOn } of cdx.dependencies) {
  for (const child of dependsOn) {
    edges.push([refs.get(ref), "DEPENDS_ON", refs.get(child)]);
  }
}

const ids = new Map();
for (const pkg of spdx.packages) {
  const key = pkg.externalRefs?.find((ref) => ref.referenceType === "purl")?.referenceLocator ?? pkg.name;
  const item = components.get(key);
  assert(item, `unexpected or duplicate package ${key}`);
  components.delete(key);
  assert(!ids.has(pkg.SPDXID) && pkg.SPDXID !== spdx.SPDXID, pkg.SPDXID);
  ids.set(pkg.SPDXID, key);
  assert.equal(pkg.name, item.name, key);
  assert.equal(pkg.versionInfo, item.version, key);
  assert.equal(pkg.primaryPackagePurpose, item.type === "data" ? "OTHER" : item.type.toUpperCase(), key);
  assert.equal(pkg.filesAnalyzed, false, key);
  assert.equal(pkg.licenseConcluded, item.licenses?.map((l) => l.expression ?? l.license.id).join(" AND "), key);
  assert.deepEqual(pkg.checksums, item.hashes?.map((h) => ({
    algorithm: h.alg.replace("-", ""), checksumValue: h.content,
  })), key);
}
assert.deepEqual([...components.keys()], []);
assert.deepEqual(spdx.documentDescribes.map((id) => ids.get(id)), [cdx.metadata.component.name]);
const relationships = spdx.relationships.map((r) => [
  ids.get(r.spdxElementId), r.relationshipType, ids.get(r.relatedSpdxElement),
]);
assert.deepEqual(relationships.sort(), edges.sort());
