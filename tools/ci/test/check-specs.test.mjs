import assert from "node:assert/strict";
import { test } from "node:test";
import { findDrift } from "../check-specs.mjs";
import { computeSpecFingerprints, normalizeQuintSpec } from "../lib/specs.mjs";

const files = {
  "src/a.rs": "impl State { fn apply(&self) { one() } fn other(&self) {} }",
  "specs/m.qnt": 'module m { import e.* from "./e" }',
  "specs/e.qnt": "module e { val a = 1 }",
};
const read = (changes) => (file) => ({ ...files, ...changes })[file] ?? null;
const spec = {
  spec: "specs/m.qnt",
  extraSpecs: ["specs/e.qnt"],
  targets: [{ file: "src/a.rs", symbols: ["State::apply"] }],
};
const { errors, ...approval } = computeSpecFingerprints(spec, read());
const drift = (changes, changed = {}) => findDrift({ ...spec, approval, ...changed }, read(changes));

test("what doesn't change the code or the model is no drift", () => {
  assert.deepEqual(errors, []);
  assert.deepEqual(drift(), []);
  const commented = "impl State {\n  /// Doc.\n  fn apply(&self) {\n    one()\n  }\n  fn other(&self) { x() }\n}";
  assert.deepEqual(drift({ "src/a.rs": commented }), []);
  assert.deepEqual(drift({ "specs/e.qnt": "module e {\n  // a\n  val a = 1\n}" }), []);
});

test("changed code and a changed imported model are drift", () => {
  const code = files["src/a.rs"].replace("one()", "two()");
  assert.deepEqual(drift({ "src/a.rs": code }), ["code changed since the approval: src/a.rs#State::apply"]);
  assert.match(drift({ "specs/e.qnt": "module e { val a = 2 }" })[0], /^model changed/);
  assert.equal(findDrift(spec, read()).length, 2, "never approved");
});

test("a target or an import that isn't covered is an error", () => {
  const renamed = files["src/a.rs"].replace("apply", "applied");
  assert.deepEqual(drift({ "src/a.rs": renamed }), ["missing target symbol: src/a.rs#State::apply"]);
  assert.match(drift({}, { extraSpecs: [] })[0], /imports specs\/e\.qnt: add it to extraSpecs/);
});

test("escaped quotes inside Quint strings don't swallow text as comments", () => {
  assert.equal(
    normalizeQuintSpec('val s = "a \\"// not a comment\\"" // real comment\nval b = 1'),
    'val s = "a \\"// not a comment\\"" val b = 1',
  );
});
