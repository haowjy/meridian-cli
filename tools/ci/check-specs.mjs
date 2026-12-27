#!/usr/bin/env node
/**
 * Fails when the code a Quint model describes, or the model, changed since `spec-approve.mjs` last
 * recorded them together, and runs the models the branch touches.
 *
 *   --all      run every model
 *   --verify   also check them with Apalache, which takes minutes and needs Java
 */
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { discoverSpecs } from "./lib/spec-manifests.mjs";
import { computeSpecFingerprints, diskReader, runSpecChecks } from "./lib/specs.mjs";

const SHOWN_LINES = 80;

/** What differs between a manifest's approval and the files now, or an empty list. */
export function findDrift(spec, read) {
  const current = computeSpecFingerprints(spec, read);
  if (current.errors.length) return current.errors;
  const approved = spec.approval ?? {};
  const recorded = approved.symbols ?? {};
  const keys = new Set([...Object.keys(recorded), ...Object.keys(current.symbols)]);
  const drift = [...keys]
    .sort()
    .filter((key) => recorded[key] !== current.symbols[key])
    .map((key) => `code changed since the approval: ${key}`);
  if (approved.fingerprint !== current.fingerprint && drift.length === 0) {
    drift.push("the approval's code fingerprint doesn't match its symbols");
  }
  if (approved.specFingerprint !== current.specFingerprint) {
    drift.push(`model changed since the approval: ${[spec.spec, ...spec.extraSpecs].join(", ")}`);
  }
  return drift;
}

function main(args) {
  const rootDir = fileURLToPath(new URL("../../", import.meta.url));
  const git = (...command) =>
    execFileSync("git", command, {
      cwd: rootDir,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    });

  /** The branch's changed files, or null when that can't be told. */
  function changedFiles() {
    try {
      const base = git("merge-base", "HEAD", "origin/main").trim();
      const tracked = git("diff", "--name-only", "-z", "--no-renames", base);
      const added = git("ls-files", "-z", "--others", "--exclude-standard");
      return new Set(`${tracked}${added}`.split("\0").filter(Boolean));
    } catch {
      return null;
    }
  }

  /** The approval is what the manifest's last commit recorded, so the diff starts there. */
  function diffSinceApproval(spec, files) {
    let approvedAt;
    try {
      approvedAt = git("log", "-1", "--format=%H", "--", spec.manifestPath).trim();
    } catch {
      return "";
    }
    if (!approvedAt) return "";
    let raw;
    try {
      raw = git("diff", approvedAt, "--", ...files).trimEnd();
    } catch {
      return "";
    }
    if (!raw) return "";
    const lines = raw.split("\n");
    const more = lines.length - SHOWN_LINES;
    return [...lines.slice(0, SHOWN_LINES), ...(more > 0 ? [`... ${more} more lines`] : [])].join("\n");
  }

  const changed = args.includes("--all") ? null : changedFiles();
  const read = diskReader(rootDir);
  for (const spec of discoverSpecs(rootDir)) {
    const files = [
      ...new Set([
        spec.spec,
        ...spec.extraSpecs,
        ...(spec.tests ? [spec.tests.spec] : []),
        ...spec.targets.map(({ file }) => file),
      ]),
    ];
    const drift = findDrift(spec, read);
    if (drift.length) {
      process.exitCode = 1;
      console.error(`check-specs: ${spec.name} (${spec.manifestPath}) needs a new approval`);
      for (const line of drift) console.error(`  - ${line}`);
      const diff = diffSinceApproval(spec, files);
      if (diff) console.error(diff);
      console.error(
        "Check that the model and the code still say the same, change what doesn't, then run:\n" +
          `  node tools/ci/spec-approve.mjs ${spec.name}`,
      );
      continue;
    }
    const touched = !changed || [...files, spec.manifestPath].some((file) => changed.has(file));
    if (!touched && !args.includes("--verify")) {
      console.log(`check-specs: ${spec.name} matches its approval (model not run: nothing changed)`);
      continue;
    }
    try {
      const ms = runSpecChecks(spec, { rootDir, verify: args.includes("--verify") });
      console.log(`check-specs: ${spec.name} matches its approval and its model holds (${ms} ms)`);
    } catch (error) {
      process.exitCode = 1;
      console.error(`check-specs: ${spec.name}: ${error.message}`);
    }
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
