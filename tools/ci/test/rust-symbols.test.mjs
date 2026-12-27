import assert from "node:assert/strict";
import { test } from "node:test";
import { hashSymbol, pathsIn, productionTokens, tokenize } from "../lib/rust-symbols.mjs";

const code = `
#[derive(Debug)]
pub enum Kind { A, B }

impl<'a, T: Into<String>> Machine<'a, T> where T: Copy {
    pub(crate) async fn step(&mut self, kind: Kind) -> Result<u8, Error> {
        let mark = '"';
        match kind {
            Kind::A => self.go(r#"a "quoted" // word"#, 'x', b'\\''),
            other => return Err(Error::new(&self.very_long_name, other)),
        }
    }
    pub const unsafe fn peek(&self) -> u8 { 1 }
}

impl fmt::Display for Machine<'_, u8> { fn fmt(&self) { a() } }
impl fmt::Debug for Machine<'_, u8> { fn fmt(&self) { b() } }
impl Machine<'static, u8> { fn r#type(&self) {} }
`;

test("comments and rustfmt's choices don't change a hash", () => {
  const formatted = `
/// Doc.
#[derive(Debug)]
pub enum Kind {
    A, // one
    /* outer /* fn step() { */ still a comment } */
    B,
}
impl<'a, T: Into<String>> Machine<'a, T>
where
    T: Copy,
{
    pub(crate) async fn step(
        &mut self,
        kind: Kind,
    ) -> Result<u8, Error> {
        let mark = '"'; // "
        match kind {
            Kind::A => {
                self.go(r#"a "quoted" // word"#, 'x', b'\\'')
            }
            other => {
                return Err(Error::new(
                    &self.very_long_name,
                    other,
                ));
            }
        }
    }
}`;
  for (const name of ["Kind", "Machine::step"]) {
    assert.ok(hashSymbol(code, name));
    assert.equal(hashSymbol(formatted, name), hashSymbol(code, name), name);
  }
});

test("a change of code changes the hash", () => {
  for (const [from, to] of [
    ["// word", "// words"],
    ["'x'", "'y'"],
    ["T: Copy", "T: Clone"],
    ["async fn step", "fn step"],
    ["return Err", "Err"],
  ]) {
    const changed = code.replace(from, to);
    assert.notEqual(changed, code);
    assert.notEqual(hashSymbol(changed, "Machine::step"), hashSymbol(code, "Machine::step"), from);
  }
  assert.notEqual(hashSymbol("fn f() { (a,) }", "f"), hashSymbol("fn f() { (a) }", "f"));
  assert.notEqual(hashSymbol("fn f() { a(); }", "f"), hashSymbol("fn f() { a() }", "f"));
  assert.notEqual(hashSymbol("fn f() { a & &b }", "f"), hashSymbol("fn f() { a && b }", "f"));
});

test("a member is found in any impl of its type, and only there", () => {
  assert.ok(hashSymbol(code, "Machine::peek"));
  assert.ok(hashSymbol(code, "Machine::type"));
  // `fmt` of both traits.
  const debugOnly = code.replace("b()", "c()");
  assert.notEqual(hashSymbol(debugOnly, "Machine::fmt"), hashSymbol(code, "Machine::fmt"));
  for (const missing of ["step", "Machine::gone", "Kind::step", "Display::fmt"]) {
    assert.equal(hashSymbol(code, missing), null, missing);
  }
});

test("source that can't be read is an error, not a hash", () => {
  assert.throws(() => tokenize('fn a() {}\nlet x = "open'), /line 2/);
});

test("a scan sees neither comments, literals nor test-only code", () => {
  const source = `
    // std::fs::a
    const A: &str = "std::fs::b";
    #[cfg(not(test))] fn real() { std::net::x(); }
    #[cfg(all(test, unix))] use std::fs::{self, File};
    #[cfg(test)] #[allow(unused)] mod tests { fn t() { std::fs::c(); } }
    fn after() { tokio::spawn(); }`;
  const paths = pathsIn(productionTokens(source)).map(({ segments }) => segments.join("::"));
  assert.deepEqual(paths, ["std::net::x", "tokio::spawn"]);
});

test("groups, renames and imported names are written out", () => {
  const paths = pathsIn(tokenize("use std::{io, fs::{self as f, File}}; fn a() { f::rename(); }"));
  assert.deepEqual(
    paths.map(({ segments }) => segments.join("::")),
    ["std::io", "std::fs", "std::fs::File", "std::fs::rename"],
  );
});

test("inner #![cfg(test)] strips only its block or whole file, and macro metavars are skipped", () => {
  const inner = `
    mod tests {
      #![allow(unused)]
      #![cfg(test)]
      use std::fs;
      mod nested { use std::net; }
    }
    fn after() { tokio::spawn(); }`;
  assert.deepEqual(
    pathsIn(productionTokens(inner)).map(({ segments }) => segments.join("::")),
    ["tokio::spawn"],
  );
  assert.deepEqual(pathsIn(productionTokens("#![cfg(test)]\nuse std::fs;")), []);

  const macro = `
    macro_rules! m {
      ($x:ident) => {
        use crate::$x;
        use $crate::foo::bar;
        use crate::{a, $x, b};
        $crate::baz::qux();
      };
    }`;
  assert.deepEqual(
    pathsIn(productionTokens(macro)).map(({ segments }) => segments.join("::")),
    ["crate::a", "crate::b"],
  );
});
