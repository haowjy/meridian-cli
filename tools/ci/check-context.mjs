#!/usr/bin/env node
/**
 * Checks the pages that guide work on the Rust crates: conflict markers, links and headings everywhere,
 * and in the guides (`AGENTS.md`, `.context/`) paths and Rust names in backticks that the branch removed.
 *
 *   --base <ref>   what the branch is compared with; `origin/main` if it is there
 */
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { posix as path, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { fieldsIn, symbolsIn, tokenize } from "./lib/rust-symbols.mjs";

const isPage = (file) =>
  file.endsWith(".md") && (file === "AGENTS.md" || /^(?:\.context|crates|specs|tools\/ci)\//.test(file));
const isGuide = (file) =>
  file.split("/").includes(".context") || path.basename(file) === "AGENTS.md";
const isRust = (file) => file.endsWith(".rs");
const isOtherCode = (file) => /\.(?:py|qnt|[cm]?[jt]s|toml|ya?ml|sh|json)$/.test(file);

const codeSpan = /(?<![`\\])(`+)(?!`)(.+?)(?<!`)\1(?!`)/g;
const link =
  /(?<!\\)\[[^\]]*\]\(\s*(?:<(.*?)>|((?:[^\s()]|\([^\s()]*\))+))(?:\s+["'][^"']*["'])?\s*\)/g;
const definition = /^ {0,3}\[[^\]\n]+\]:\s*(?:<(.*?)>|(\S+))/gm;
const blank = (text) => text.replace(/[^\n]/g, " ");

/** The page without fenced code and comments, each line where it was. */
function prose(text) {
  let fence;
  return text
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((line) => {
      const marker = /^\s*(?:>\s*)*(`{3,}|~{3,})(.*)$/.exec(line);
      const opens = marker && !(marker[1][0] === "`" && marker[2].includes("`"));
      if (!fence && !opens) return line;
      if (!fence) fence = marker[1];
      else if (marker?.[1].startsWith(fence) && !marker[2].trim()) fence = undefined;
      return "";
    })
    .join("\n")
    .replace(/<!--[\s\S]*?-->/g, blank);
}

function linksIn(text) {
  const body = text.replace(codeSpan, blank);
  return [...body.matchAll(definition), ...body.replace(definition, blank).matchAll(link)].map(
    (match) => ({ index: match.index, href: match[1] ?? match[2] }),
  );
}

/** The file and heading a link leads to in this repository; undefined for one that leads elsewhere. */
function localTarget(page, href) {
  if (/^(?:[a-z][a-z0-9+.-]*:|\/\/)/i.test(href)) return undefined;
  const [name, fragment] = href.split("#", 2).map(decodeURIComponent);
  const target = name.split("?")[0];
  const base = target.startsWith("/") ? "." : path.dirname(page);
  return { file: target ? path.join(base, target.replace(/^\//, "")) : page, fragment };
}

/** The anchors GitHub gives a page's headings, and those it sets itself. */
function anchorsIn(text) {
  const ids = new Set();
  for (const [, atx, setext] of text.matchAll(
    /^ {0,3}#{1,6} +(.+)$|^([^\s#][^\n]*)\n {0,3}(?:=+|-+) *$/gm,
  )) {
    const base = (atx ?? setext)
      .replace(link, (match) => match.slice(1, match.indexOf("]")))
      .replace(/<[^>]+>/g, "")
      .replace(/ +#+ *$/, "")
      .trim()
      .toLowerCase()
      .replace(/[^\p{L}\p{N}_\s-]/gu, "")
      .replace(/\s/g, "-");
    let id = base;
    for (let n = 1; ids.has(id); n += 1) id = `${base}-${n}`;
    ids.add(id);
  }
  for (const [, id] of text.matchAll(/<[a-z]+\b[^>]*\b(?:id|name)=["']([^"']+)["']/gi)) ids.add(id);
  return ids;
}

/** The files and directories of a revision, and which of them a path in backticks means. */
function snapshot(files) {
  const present = new Set(files);
  for (const file of files) {
    for (let dir = path.dirname(file); !present.has(dir); dir = path.dirname(dir)) present.add(dir);
  }
  const has = (name) => present.has(name.replace(/\/$/, ""));
  return {
    has,
    resolve(page, value) {
      if (/^[/~]/.test(value)) return undefined;
      let crate = path.dirname(page);
      while (crate !== "." && !has(path.join(crate, "Cargo.toml"))) crate = path.dirname(crate);
      // A crate's guide names its modules' files from `src/`.
      const bases = [path.dirname(page), crate, path.join(crate, "src"), "."];
      return bases.map((base) => path.join(base, value)).find(has);
    },
  };
}

const callable = /^(?:[A-Za-z_]\w*(?:::[A-Za-z_]\w*)+|[A-Za-z_]\w*)(?:\(\))?$/;
const distinctive = /^(?:[a-z]\w*_\w+|[A-Z]+[a-z]\w*|[a-z]+\w*[A-Z]\w*)$/;

/**
 * The names in a code span that Rust code should have: each part of `Type::member` and the pair
 * itself, and otherwise only one that can't be an ordinary word.
 */
function rustNames(value) {
  if (!callable.test(value)) return [];
  const parts = value.replace(/\(\)$/, "").split("::");
  if (parts.length > 1) return [...parts, parts.slice(-2).join("::")];
  return value.endsWith("()") || distinctive.test(value) ? parts : [];
}

/** What Rust source defines and mentions, comments aside. A name on the wire is only in a string. */
function namesInRust(source) {
  const names = new Set();
  const tokens = tokenize(source);
  for (const { kind, text } of tokens) {
    if (kind === "ident") names.add(text.replace(/^r#/, ""));
    if (kind === "string") for (const [word] of text.matchAll(/[A-Za-z_]\w*/g)) names.add(word);
  }
  for (const { name } of symbolsIn(tokens)) names.add(name);
  for (const name of fieldsIn(tokens)) names.add(name);
  return names;
}

export function checkContext(root, base) {
  const git = (...args) =>
    execFileSync("git", args, {
      cwd: root,
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
      stdio: ["ignore", "pipe", "pipe"],
    });
  const list = (...args) => git(...args).split("\0").filter(Boolean);
  const read = (file) => readFileSync(resolve(root, file), "utf8");

  const files = list("ls-files", "-z", "--cached", "--others", "--exclude-standard").filter((file) =>
    existsSync(resolve(root, file)),
  );
  const now = snapshot(files);
  const problems = [];
  const mentions = [];
  const anchors = new Map();

  for (const page of files.filter(isPage)) {
    const text = prose(read(page));
    const report = (index, message) => {
      problems.push(`${page}:${text.slice(0, index).split("\n").length}: ${message}`);
    };
    for (const match of text.matchAll(/^(?:<{7}|>{7}) /gm)) report(match.index, "merge conflict marker");
    for (const { index, href } of linksIn(text)) {
      let target;
      try {
        target = localTarget(page, href);
      } catch (error) {
        if (!(error instanceof URIError)) throw error;
        report(index, `invalid link: ${href}`);
      }
      if (!target) continue;
      const { file, fragment } = target;
      if (!now.has(file)) {
        report(index, `broken link: ${href}`);
      } else if (fragment && file.endsWith(".md")) {
        if (!anchors.has(file)) anchors.set(file, anchorsIn(prose(read(file))));
        if (!anchors.get(file).has(fragment)) report(index, `missing heading: ${href}`);
      }
    }
    if (isGuide(page)) {
      for (const match of text.matchAll(codeSpan)) {
        mentions.push({ page, value: match[2].trim(), report: report.bind(null, match.index) });
      }
    }
  }

  let from;
  try {
    from = git("merge-base", "HEAD", base ?? "origin/main").trim();
  } catch (error) {
    if (base) throw new Error(`no merge base with ${base}: ${error.stderr}`.trimEnd());
    return { problems, skipped: "no origin/main here, so nothing was checked for removed names" };
  }

  const before = snapshot(list("ls-tree", "-rz", "--name-only", from));
  for (const { page, value, report } of mentions) {
    const was = before.resolve(page, value);
    if (was && !now.resolve(page, value)) report(`names a path that is gone: ${value} (was ${was})`);
  }

  const lost = new Set();
  const changed = list("diff", "--name-only", "--no-renames", "--diff-filter=MD", "-z", from);
  for (const file of changed.filter(isRust)) {
    for (const name of namesInRust(git("show", `${from}:${file}`))) lost.add(name);
  }
  const suspects = mentions
    .map((mention) => ({ ...mention, names: rustNames(mention.value).filter((it) => lost.has(it)) }))
    .filter(({ names }) => names.length);
  if (!suspects.length) return { problems };

  // A crate's guide means the crates' code, whatever Python still has under the same name.
  const inRust = new Set();
  const elsewhere = new Set();
  for (const file of files.filter(isRust)) for (const name of namesInRust(read(file))) inRust.add(name);
  for (const file of files.filter(isOtherCode)) {
    for (const [word] of read(file).matchAll(/[A-Za-z_]\w*/g)) elsewhere.add(word);
  }
  for (const { page, value, names, report } of suspects) {
    const isKept = (name) => inRust.has(name) || (!page.startsWith("crates/") && elsewhere.has(name));
    if (!names.every(isKept)) report(`names Rust code that is gone: ${value}`);
  }
  return { problems };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const at = process.argv.indexOf("--base");
  const base = at < 0 ? undefined : process.argv[at + 1];
  if (at >= 0 && !base) {
    console.error("check-context: --base needs a ref");
    process.exit(2);
  }
  const root = fileURLToPath(new URL("../../", import.meta.url));
  let result;
  try {
    result = checkContext(root, base);
  } catch (error) {
    console.error(`check-context: ${error.message}`);
    process.exit(2);
  }
  const { problems, skipped } = result;
  for (const problem of problems) console.error(`check-context: ${problem}`);
  if (skipped) console.log(`check-context: ${skipped}`);
  if (problems.length) process.exit(1);
  console.log("check-context: OK");
}
