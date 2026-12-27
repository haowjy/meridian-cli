#!/usr/bin/env node
/** Checks the Rust crates' dependencies, purity and module layers against `layers.mjs`. */
import { readdirSync, readFileSync } from "node:fs";
import { posix as path, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as rules from "./layers.mjs";
import {
  moduleDeclarations,
  pathsIn,
  productionTokens,
  tokenize,
  withoutTests,
} from "./lib/rust-symbols.mjs";

/** The crates a `Cargo.toml` depends on, by their real names, with the line of each. */
export function cargoDependencies(toml) {
  const found = [];
  let section = "";
  let depth = 0;
  for (const [index, raw] of toml.split("\n").entries()) {
    const code = raw.replace(/("(?:\\.|[^"\\])*"|'[^']*')|#.*/g, (_, string) => string ?? "");
    const bare = code.replace(/"(?:\\.|[^"\\])*"|'[^']*'/g, '""');
    const header = depth === 0 && /^\s*\[(.+)\]\s*$/.exec(code);
    if (header) {
      section = header[1].trim();
      const own = /(?:^|\.)(?:dev-|build-)?dependencies\.\s*["']?([\w-]+)["']?$/.exec(section);
      if (own) found.push({ name: own[1], line: index + 1 });
      continue;
    }
    const inTable = /(?:^|\.)(?:dev-|build-)?dependencies$/.test(section);
    const inOwnTable = /(?:^|\.)(?:dev-|build-)?dependencies\./.test(section);
    const key = depth === 0 && inTable && /^\s*["']?([\w-]+)["']?\s*[.=]/.exec(code);
    if (key) found.push({ name: key[1], line: index + 1 });
    const renamed = (inTable || inOwnTable) && /\bpackage\s*=\s*["']([\w-]+)["']/.exec(code);
    if (renamed) found.at(-1).name = renamed[1];
    for (const char of bare) {
      if (char === "[" || char === "{") depth += 1;
      if (char === "]" || char === "}") depth -= 1;
    }
  }
  return found.map(({ name, line }) => ({ name: name.replaceAll("_", "-"), line }));
}

const startsWith = (whole, start) => start.every((part, i) => whole[i] === part);

/** Whether a path names `forbidden` or something in it, or brings it in with a glob. */
function names(segments, forbidden) {
  if (startsWith(segments, forbidden)) return true;
  return segments.at(-1) === "*" && startsWith(forbidden, segments.slice(0, -1));
}

/**
 * Each source file of a crate as the compiler sees it: which root it hangs from (`lib` or `main`), and
 * its module path there. Files that no `mod` leads to are left out.
 */
function moduleTree(src, files) {
  const tree = new Map();
  function visit(file, root, module, childDirectory) {
    const children = new Set();
    tree.set(file, { root, module, children });
    for (const { name, files: named } of moduleDeclarations(withoutTests(tokenize(files.get(file))))) {
      children.add(name);
      const candidates = named.length
        ? named.map((it) => [path.join(path.dirname(file), it), null])
        : [
            [path.join(childDirectory, `${name}.rs`), path.join(childDirectory, name)],
            [path.join(childDirectory, name, "mod.rs"), path.join(childDirectory, name)],
          ];
      for (const [child, directory] of candidates) {
        if (files.has(child) && !tree.has(child)) {
          visit(child, root, [...module, name], directory ?? path.dirname(child));
        }
      }
    }
  }
  for (const root of ["lib", "main"]) {
    const file = path.join(src, `${root}.rs`);
    if (files.has(file)) visit(file, root, [], src);
  }
  return tree;
}

/** The top-level module of the crate that a path leads to, or null for one outside it. */
function moduleOf({ segments, module: inline }, place, roots, libraryName) {
  const [first, ...rest] = segments;
  let { root } = place;
  let target;
  if (first === "crate") {
    target = rest;
  } else if (first === "self" || first === "super") {
    const base = [...place.module, ...inline];
    let i = 0;
    for (; segments[i] === "self" || segments[i] === "super"; i += 1) {
      if (segments[i] === "super") base.pop();
    }
    target = [...base, ...segments.slice(i)];
  } else if (inline.length === 0 && place.children.has(first)) {
    target = [...place.module, ...segments];
  } else if (first === libraryName && root === "main") {
    root = "lib";
    target = rest;
  } else {
    return null;
  }
  return roots.get(root).children.has(target[0]) ? target[0] : root;
}

/** Groups of modules that import each other, directly or around. */
function cycles(edges) {
  const reach = new Map();
  for (const start of edges.keys()) {
    const seen = new Set();
    const todo = [...edges.get(start).keys()];
    while (todo.length) {
      const next = todo.pop();
      if (seen.has(next)) continue;
      seen.add(next);
      todo.push(...(edges.get(next)?.keys() ?? []));
    }
    reach.set(start, seen);
  }
  const groups = new Set();
  for (const [module, seen] of reach) {
    if (seen.has(module)) {
      groups.add([...seen].filter((it) => reach.get(it)?.has(module)).sort().join(" <-> "));
    }
  }
  return [...groups].sort();
}

function checkModules(crate, files, config, report) {
  const src = `${crate}/src`;
  const tree = moduleTree(src, files);
  const roots = new Map([...tree.values()].filter((it) => !it.module.length).map((it) => [it.root, it]));
  const libraryName = path.basename(crate).replaceAll("-", "_");

  const layerOf = new Map();
  config.LAYERS[crate].forEach(({ modules }, index) => {
    for (const module of modules) {
      if (layerOf.has(module)) report(`${crate}: \`${module}\` is in two layers of LAYERS`);
      layerOf.set(module, index);
    }
  });
  const modules = new Set([...tree.values()].map((it) => it.module[0] ?? it.root));
  for (const file of files.keys()) {
    const isBinary = file.startsWith(`${src}/bin/`);
    if (file.startsWith(`${src}/`) && !isBinary && !tree.has(file)) {
      report(`${file}: no \`mod\` leads here from lib.rs or main.rs`);
    }
  }
  for (const module of modules) {
    if (!layerOf.has(module)) report(`${crate}: \`${module}\` has no layer; add it to LAYERS`);
  }
  for (const module of layerOf.keys()) {
    if (!modules.has(module)) report(`${crate}: LAYERS names \`${module}\`, which is gone; remove it`);
  }

  // from -> to -> file -> line of the first import
  const edges = new Map([...modules].map((module) => [module, new Map()]));
  for (const [file, place] of tree) {
    const from = place.module[0] ?? place.root;
    for (const used of pathsIn(productionTokens(files.get(file)))) {
      const to = moduleOf(used, place, roots, libraryName);
      if (to === null || to === from) continue;
      if (!edges.get(from).has(to)) edges.get(from).set(to, new Map());
      const where = edges.get(from).get(to);
      if (!where.has(file)) where.set(file, used.line);
    }
  }

  const allowed = config.ALLOWED_UPWARD_IMPORTS[crate] ?? {};
  const upward = new Set();
  for (const [from, targets] of edges) {
    for (const [to, where] of targets) {
      if (!(layerOf.get(from) > layerOf.get(to))) continue;
      for (const [file, line] of where) {
        const edge = `${from} -> ${to}`;
        upward.add(`${edge} ${file}`);
        if (!allowed[edge]?.includes(file)) {
          report(`${file}:${line}: \`${from}\` may not import \`${to}\`, which is in a higher layer`);
        }
      }
    }
  }
  for (const [edge, where] of Object.entries(allowed)) {
    for (const file of where) {
      if (!upward.has(`${edge} ${file}`)) {
        report(`${crate}: ALLOWED_UPWARD_IMPORTS lists "${edge}" in ${file}, which is gone; remove it`);
      }
    }
  }

  const known = new Set(config.ALLOWED_CYCLE_MEMBERS[crate] ?? []);
  const live = new Set();
  for (const group of cycles(edges)) {
    const members = group.split(" <-> ");
    for (const module of members) live.add(module);
    const added = members.filter((module) => !known.has(module));
    if (added.length) report(`${crate}: \`${added.join("`, `")}\` joined an import cycle: ${group}`);
  }
  for (const module of known) {
    if (!live.has(module)) {
      report(`${crate}: ALLOWED_CYCLE_MEMBERS lists \`${module}\`, which is in no cycle; remove it`);
    }
  }
  return edges;
}

/** Every broken rule, given the crates' `Cargo.toml` and `.rs` files as path -> text. */
export function checkLayers(files, config = rules) {
  const problems = [];
  const report = (problem) => problems.push(problem);
  const pathsOf = (file) => pathsIn(productionTokens(files.get(file)));

  for (const [crate, forbidden] of Object.entries(config.FORBIDDEN_DEPENDENCIES)) {
    const manifest = `${crate}/Cargo.toml`;
    for (const { name, line } of cargoDependencies(files.get(manifest))) {
      if (forbidden.includes(name)) report(`${manifest}:${line}: may not depend on \`${name}\``);
    }
  }

  for (const file of config.PURE_FILES) {
    if (!files.has(file)) {
      report(`PURE_FILES names ${file}, which is gone; update layers.mjs`);
      continue;
    }
    for (const { segments, line } of pathsOf(file)) {
      const impure = config.IMPURE_PATHS.find((it) => names(segments, it.split("::")));
      if (impure) report(`${file}:${line}: does no I/O, so it may not use \`${impure}\``);
    }
  }

  const { HARNESSES: harnesses, PLATFORM: platform } = config;
  for (const file of files.keys()) {
    const inHarnesses = file.startsWith(`${harnesses.crate}/src/`);
    if (inHarnesses && !harnesses.registeredIn.includes(path.relative(`${harnesses.crate}/src`, file))) {
      const others = harnesses.modules.filter((it) => path.basename(file, ".rs") !== it);
      const declared = moduleDeclarations(tokenize(files.get(file)));
      for (const { segments, line } of [
        ...pathsOf(file),
        ...declared.map(({ name }) => ({ segments: [name], line: 1 })),
      ]) {
        const harness = others.find((it) => segments.includes(it));
        if (harness) {
          const where = harnesses.registeredIn.join(" and ");
          report(`${file}:${line}: only ${where} may name \`${harness}\``);
        }
      }
    }
    const source = `${platform.crate}/src/`;
    if (file.startsWith(source) && !file.startsWith(source + platform.directory)) {
      for (const { segments, line } of pathsOf(file)) {
        const path = segments.join("::");
        if (path === platform.onlyThere || path.endsWith(`::${platform.onlyThere}`)) {
          report(`${file}:${line}: use \`${platform.instead}\`, not \`${platform.onlyThere}\``);
        }
      }
    }
  }

  const edges = {};
  for (const crate of Object.keys(config.LAYERS)) {
    edges[crate] = checkModules(crate, files, config, report);
  }
  return { problems: [...new Set(problems)], edges };
}

export function readCrates(root, crates) {
  const files = new Map();
  for (const crate of crates) {
    files.set(`${crate}/Cargo.toml`, readFileSync(resolve(root, crate, "Cargo.toml"), "utf8"));
    for (const name of readdirSync(resolve(root, crate, "src"), { recursive: true })) {
      const file = path.join(crate, "src", name.replaceAll("\\", "/"));
      if (name.endsWith(".rs")) files.set(file, readFileSync(resolve(root, file), "utf8"));
    }
  }
  return files;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const root = fileURLToPath(new URL("../../", import.meta.url));
  const { problems, edges } = checkLayers(readCrates(root, Object.keys(rules.LAYERS)));
  if (process.argv.includes("--edges")) {
    for (const [crate, from] of Object.entries(edges)) {
      console.log(crate);
      for (const [module, to] of from) console.log(`  ${module} -> ${[...to.keys()].sort().join(", ")}`);
    }
  }
  for (const problem of problems) console.error(`check-layers: ${problem}`);
  if (problems.length) process.exit(1);
  console.log("check-layers: OK");
}
