import assert from "node:assert/strict";
import { test } from "node:test";
import { cargoDependencies, checkLayers } from "../check-layers.mjs";

const config = {
  FORBIDDEN_DEPENDENCIES: { "crates/engine": ["tokio"] },
  PURE_FILES: ["crates/engine/src/core.rs"],
  IMPURE_PATHS: ["std::fs", "tokio"],
  HARNESSES: { crate: "crates/engine", modules: ["claude", "codex"], registeredIn: ["lib.rs"] },
  PLATFORM: {
    crate: "crates/engine",
    directory: "platform/",
    onlyThere: "fs::rename",
    instead: "platform::rename",
  },
  LAYERS: {
    "crates/engine": [
      { name: "top", modules: ["lib"] },
      { name: "middle", modules: ["core", "claude", "codex"] },
      { name: "bottom", modules: ["platform"] },
    ],
  },
  ALLOWED_UPWARD_IMPORTS: {},
  ALLOWED_CYCLE_MEMBERS: {},
};

const clean = {
  "Cargo.toml": '[dependencies]\nserde = { version = "1", features = [\n  "derive",\n] }\n',
  "src/lib.rs": "mod claude;\nmod codex;\nmod core;\nmod platform;\nuse core::Core;",
  "src/claude.rs": "",
  "src/codex.rs": "",
  "src/core.rs": "use crate::platform::rename;\n#[cfg(test)]\nmod tests { use std::fs; }",
  "src/platform/mod.rs": "mod unix;\npub fn rename() { std::fs::rename(a, b) }",
  "src/platform/unix.rs": "use super::rename;",
};

function problems(changes = {}, overrides = {}) {
  const files = Object.entries({ ...clean, ...changes });
  const crate = new Map(files.map(([file, text]) => [`crates/engine/${file}`, text]));
  return checkLayers(crate, { ...config, ...overrides }).problems.join("\n");
}

test("a crate that keeps the rules passes", () => assert.equal(problems(), ""));

test("dependencies are read from every kind of table, by their real name", () => {
  const manifest = `
[package]
name = "a" # [dependencies]
[dependencies]
one = { version = "1", features = [
    "x", # tokio = 1
] }
two.workspace = true
alias = { package = "three", version = "1" }
[target.'cfg(unix)'.dev-dependencies]
four_b = "1"
[build-dependencies.five]
version = "1"
[features]
six = []`;
  const names = cargoDependencies(manifest).map(({ name }) => name);
  assert.deepEqual(names, ["one", "two", "three", "four-b", "five"]);
  assert.match(problems({ "Cargo.toml": '[dev-dependencies]\ntokio = "1"' }), /not depend on `tokio`/);
});

test("a pure file may not reach the system", () => {
  for (const use of ["use std::{fs, io};", "use std::fs as f;", "fn a() { std::fs::read(p) }", "use std::*;"]) {
    assert.match(problems({ "src/core.rs": use }), /core\.rs:1: does no I\/O.*`std::fs`/, use);
  }
});

test("only the registry names a CLI's module", () => {
  assert.match(problems({ "src/claude.rs": "use super::codex::X;" }), /only lib\.rs may name `codex`/);
  assert.match(problems({ "src/core.rs": "use crate::{claude::A};" }), /only lib\.rs may name `claude`/);
});

test("a rename outside platform/ is found under any name", () => {
  for (const use of ["use std::fs::rename;", "use std::fs as f; fn a() { f::rename(b, c) }"]) {
    assert.match(problems({ "src/codex.rs": use }), /use `platform::rename`/, use);
  }
});

test("every module has a layer and is compiled", () => {
  const withExtra = { "src/lib.rs": `${clean["src/lib.rs"]} mod extra;`, "src/extra.rs": "" };
  assert.match(problems(withExtra), /`extra` has no layer/);
  assert.match(problems({ "src/orphan.rs": "" }), /no `mod` leads here/);
});

test("upward imports and cycles fail unless they are listed, and a stale listing fails", () => {
  const upward = { "src/platform/unix.rs": "use crate::core::Core;" };
  assert.match(problems(upward), /`platform` may not import `core`/);
  assert.match(problems(upward), /joined an import cycle: core <-> platform/);

  const allowed = {
    ALLOWED_UPWARD_IMPORTS: {
      "crates/engine": { "platform -> core": ["crates/engine/src/platform/unix.rs"] },
    },
    ALLOWED_CYCLE_MEMBERS: { "crates/engine": ["core", "platform"] },
  };
  assert.equal(problems(upward, allowed), "");
  assert.match(problems({}, allowed), /ALLOWED_UPWARD_IMPORTS lists .* which is gone/);
  assert.match(problems({}, allowed), /ALLOWED_CYCLE_MEMBERS lists `core`/);
});
