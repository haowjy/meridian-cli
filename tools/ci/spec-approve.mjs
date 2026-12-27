#!/usr/bin/env node
/**
 * Records that a model and its code were checked against each other as they are now, once the model
 * holds: `node tools/ci/spec-approve.mjs <name> [--no-verify]`. Without `--no-verify` that includes
 * Apalache, which takes minutes and needs Java.
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { discoverSpecs } from "./lib/spec-manifests.mjs";
import { computeSpecFingerprints, diskReader, runSpecChecks } from "./lib/specs.mjs";

function fail(message) {
  console.error(`spec-approve: ${message}`);
  process.exit(1);
}

const args = process.argv.slice(2);
const name = args.find((arg) => !arg.startsWith("-"));
const rootDir = fileURLToPath(new URL("../../", import.meta.url));
const specs = discoverSpecs(rootDir);
const spec = specs.find((it) => it.name === name);
if (!spec) {
  fail(`name one of these specs: ${specs.map((it) => it.name).join(", ")} [--no-verify]`);
}

const { errors, ...approval } = computeSpecFingerprints(spec, diskReader(rootDir));
if (errors.length) fail(`${name} can't be approved:\n  - ${errors.join("\n  - ")}`);

try {
  const ms = runSpecChecks(spec, { rootDir, verify: !args.includes("--no-verify") });
  console.log(`spec-approve: the model of ${name} holds (${ms} ms)`);
} catch (error) {
  fail(error.message);
}

const file = path.join(rootDir, spec.manifestPath);
const manifest = { ...JSON.parse(readFileSync(file, "utf8")), approval };
writeFileSync(file, `${JSON.stringify(manifest, null, 2)}\n`);
console.log(`spec-approve: recorded in ${spec.manifestPath}`);
