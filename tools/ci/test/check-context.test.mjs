import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { checkContext } from "../check-context.mjs";

function repository(t, files) {
  const root = mkdtempSync(path.join(tmpdir(), "check-context-"));
  t.after(() => rmSync(root, { recursive: true }));
  const git = (...args) => execFileSync("git", args, { cwd: root, stdio: "pipe" });
  const write = (changes) => {
    for (const [file, text] of Object.entries(changes)) {
      mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
      if (text === null) rmSync(path.join(root, file));
      else writeFileSync(path.join(root, file), text);
    }
  };
  git("init", "--quiet");
  write(files);
  git("add", ".");
  git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "--no-verify", "-m", "one");
  return { root, write };
}

test("broken links, headings and conflict markers fail without a base to compare with", (t) => {
  const { root } = repository(t, {
    "AGENTS.md": [
      "# Top `code`",
      "[ok](specs/README.md#a-heading) [self](#top-code) [web](https://x.y/z)",
      "[gone](specs/GONE.md)",
      "[no heading](specs/README.md#other)",
      "```",
      "[in a fence](GONE.md)",
      "```",
      "<<<<<<< HEAD",
    ].join("\n"),
    "specs/README.md": "A heading\n---\n",
    "docs/elsewhere.md": "[not ours](GONE.md)",
  });
  const { problems, skipped } = checkContext(root);
  assert.match(skipped, /no origin\/main/);
  assert.deepEqual(problems, [
    "AGENTS.md:8: merge conflict marker",
    "AGENTS.md:3: broken link: specs/GONE.md",
    "AGENTS.md:4: missing heading: specs/README.md#other",
  ]);
  assert.throws(() => checkContext(root, "nowhere"), /no merge base with nowhere/);
});

test("a guide that names a removed path or Rust name fails", (t) => {
  const { root, write } = repository(t, {
    "crates/a/Cargo.toml": "",
    "crates/a/AGENTS.md": [
      "`old.rs` and `b.rs`",
      "`take_in`, `Thread::append`, `Kept`, `outcome`",
      "`Thread::read`, `run()`, `never_there`",
      "`Thread::map`, `Thread::behind`, `Kind::B`",
    ].join("\n"),
    "crates/a/src/old.rs": "fn take_in() {}",
    "crates/a/src/b.rs":
      "struct Thread { pub map: Map<A, B>, behind: bool } enum Kind { A(u8), B { x: u8 } } " +
      "impl Thread { fn append() {} fn read() {} } struct Kept; fn outcome() {} fn run() {}",
    "src/python.py": "def take_in(): ...",
  });
  assert.deepEqual(checkContext(root, "HEAD").problems, []);
  write({
    "crates/a/src/old.rs": null,
    // `append`, `behind` and `B` live on elsewhere, and `run` only in a comment.
    "crates/a/src/b.rs":
      "struct Thread { map: Map<A, B> } enum Kind { A(u8) } impl Thread { fn read() {} } struct Kept; " +
      "struct Log { behind: bool } impl Log { fn append() {} } // run",
  });
  assert.deepEqual(checkContext(root, "HEAD").problems, [
    "crates/a/AGENTS.md:1: names a path that is gone: old.rs (was crates/a/src/old.rs)",
    "crates/a/AGENTS.md:2: names Rust code that is gone: take_in",
    "crates/a/AGENTS.md:2: names Rust code that is gone: Thread::append",
    "crates/a/AGENTS.md:3: names Rust code that is gone: run()",
    "crates/a/AGENTS.md:4: names Rust code that is gone: Thread::behind",
    "crates/a/AGENTS.md:4: names Rust code that is gone: Kind::B",
  ]);
});

test("line-leading triple-backtick inline spans and CRLF setext headings are handled", (t) => {
  const { root } = repository(t, {
    "AGENTS.md": [
      "```inline``` is a code span, not a fence.",
      "[ok](specs/README.md#a-heading)",
      "[gone](specs/GONE.md)",
    ].join("\r\n"),
    "specs/README.md": "A heading\r\n---\r\n",
  });
  assert.deepEqual(checkContext(root).problems, ["AGENTS.md:3: broken link: specs/GONE.md"]);
});
