import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import path from "node:path";
import { hashSymbol, sha256 } from "./rust-symbols.mjs";

const QUINT_PACKAGE = "@informalsystems/quint@0.35.1";

/** A model without its comments and layout. */
export function normalizeQuintSpec(text) {
  return text
    .replace(/("(?:\\[\s\S]|[^"\\])*")|\/\/[^\n]*|\/\*[\s\S]*?\*\//g, (_, string) => string ?? " ")
    .replace(/\s+/g, " ")
    .trim();
}

const combined = (hashes) =>
  sha256(
    Object.keys(hashes)
      .sort()
      .map((key) => `${key}=${hashes[key]}`)
      .join("\n"),
  );

/**
 * What an approval records: a hash of every target symbol and model file. `read` returns a file's text,
 * or null when there is none.
 */
export function computeSpecFingerprints(spec, read) {
  const errors = [];
  const symbols = {};
  const models = {};

  for (const { file, symbols: names } of spec.targets) {
    const source = read(file);
    if (source === null) {
      errors.push(`missing target file: ${file}`);
      continue;
    }
    for (const name of names) {
      const hash = hashSymbol(source, name);
      if (hash === null) errors.push(`missing target symbol: ${file}#${name}`);
      else symbols[`${file}#${name}`] = hash;
    }
  }

  const files = [spec.spec, ...spec.extraSpecs];
  if (spec.tests && !files.includes(spec.tests.spec)) files.push(spec.tests.spec);
  for (const file of files) {
    const source = read(file);
    if (source === null) {
      errors.push(`missing model: ${file}`);
      continue;
    }
    const model = normalizeQuintSpec(source);
    models[file] = sha256(model);
    for (const [, imported] of model.matchAll(/\bfrom "([^"]+)"/g)) {
      const target = `${path.posix.join(path.posix.dirname(file), imported)}.qnt`;
      if (!files.includes(target)) errors.push(`${file} imports ${target}: add it to extraSpecs`);
    }
  }

  return { errors, symbols, fingerprint: combined(symbols), specFingerprint: combined(models) };
}

export const diskReader = (rootDir) => (file) => {
  const full = path.resolve(rootDir, file);
  return existsSync(full) ? readFileSync(full, "utf8") : null;
};

/** `QUINT_BIN`, else the `quint` on `PATH`, else the pinned release through npx. */
export function quintCommand(env = process.env, platform = process.platform) {
  if (env.QUINT_BIN) return [env.QUINT_BIN];
  const directories = (env.PATH ?? "").split(path.delimiter).filter(Boolean);
  const bins = platform === "win32" ? ["quint.cmd", "quint.exe", "quint"] : ["quint"];
  if (directories.some((directory) => bins.some((bin) => existsSync(path.join(directory, bin))))) {
    return ["quint"];
  }
  return ["npx", "--yes", QUINT_PACKAGE];
}

function runQuint(args, rootDir) {
  const [command, ...before] = quintCommand();
  const done = spawnSync(command, [...before, ...args], {
    cwd: rootDir,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    shell: process.platform === "win32",
  });
  if (done.error) throw done.error;
  if (done.status !== 0) {
    throw new Error(`quint ${args.join(" ")} failed:\n${done.stdout}${done.stderr}`.trimEnd());
  }
}

/** Runs the model: types, its scenarios, a random search for a broken invariant, and maybe Apalache. */
export function runSpecChecks(spec, { rootDir, verify = false }) {
  const started = Date.now();
  const search = [`--main=${spec.main}`, `--invariant=${spec.invariant}`, "--verbosity=1"];
  runQuint(["typecheck", spec.spec], rootDir);
  if (spec.tests) {
    runQuint(["test", `--max-samples=${spec.tests.maxSamples}`, spec.tests.spec], rootDir);
  }
  const { maxSamples, maxSteps } = spec.simulation;
  runQuint(
    ["run", ...search, `--max-samples=${maxSamples}`, `--max-steps=${maxSteps}`, spec.spec],
    rootDir,
  );
  if (verify) {
    try {
      runQuint(["verify", ...search, `--max-steps=${spec.verify.maxSteps}`, spec.spec], rootDir);
    } finally {
      rmSync(path.join(rootDir, "_apalache-out"), { recursive: true, force: true });
    }
  }
  return Date.now() - started;
}
