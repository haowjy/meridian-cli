/**
 * Reads Rust source as tokens: enough to find an item by name, hash it whatever its formatting, and
 * list the paths a file uses. It is not a parser, and macros are not expanded.
 */
import { createHash } from "node:crypto";

export const sha256 = (text) => createHash("sha256").update(text, "utf8").digest("hex");

// Tried in this order: a raw string before the identifier `r`, a char before a lifetime.
const LEXEMES = [
  ["space", /\s+|\/\/[^\n]*/y],
  ["string", /(?:br|cr|r)(#*)"[\s\S]*?"\1/y],
  ["string", /[bc]?"(?:\\[\s\S]|[^"\\])*"/y],
  ["char", /b?'(?:\\(?:u\{[^}]*\}|x[\da-fA-F]{2}|.)|[^'\\])'/uy],
  ["lifetime", /'(?:r#)?[\p{XID_Start}_]\p{XID_Continue}*/uy],
  ["ident", /(?:r#)?[\p{XID_Start}_]\p{XID_Continue}*/uy],
  // A digit must follow the dot, so `1..2` and `1.max(2)` are not floats.
  ["number", /0[xob][\da-zA-Z_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?[\d_]+)?\w*/y],
  ["punct", /<<=|>>=|\.\.\.|\.\.=|::|->|=>|==|!=|<=|>=|&&|\|\||\+=|-=|\*=|\/=|%=|\^=|&=|\|=|<<|>>|\.\.|[^\s\w]/uy],
];

function blockCommentEnd(source, start) {
  const mark = /\/\*|\*\//g;
  mark.lastIndex = start;
  let depth = 0;
  for (let match = mark.exec(source); match; match = mark.exec(source)) {
    depth += match[0] === "/*" ? 1 : -1;
    if (depth === 0) return mark.lastIndex;
  }
  return -1;
}

/** Every token but comments, as `{ kind, text, line }`. */
export function tokenize(source) {
  const tokens = [];
  let at = 0;
  let line = 1;
  while (at < source.length) {
    let kind = "space";
    let end = -1;
    if (source.startsWith("/*", at)) {
      end = blockCommentEnd(source, at);
    } else {
      for (const [name, pattern] of LEXEMES) {
        pattern.lastIndex = at;
        if (pattern.test(source)) {
          kind = name;
          end = pattern.lastIndex;
          break;
        }
      }
    }
    const text = end < 0 ? "" : source.slice(at, end);
    if (end < 0 || (kind === "punct" && text === '"')) {
      throw new Error(`line ${line}: can't read the Rust token that starts here`);
    }
    if (kind !== "space") tokens.push({ kind, text, line });
    for (const char of text) if (char === "\n") line += 1;
    at = end;
  }
  return tokens;
}

const CLOSER = { "(": ")", "[": "]", "{": "}" };
const isOpen = (token) => token?.kind === "punct" && token.text in CLOSER;
const isClose = (token) => token?.kind === "punct" && /^[)\]}]$/.test(token.text);

/** The index just past the group that opens at `at`. */
function groupEnd(tokens, at) {
  let depth = 0;
  for (let i = at; i < tokens.length; i += 1) {
    if (isOpen(tokens[i])) depth += 1;
    else if (isClose(tokens[i]) && --depth === 0) return i + 1;
  }
  return tokens.length;
}

/** The index just past the `<...>` that opens at `at`. */
function anglesEnd(tokens, at) {
  let depth = 0;
  for (let i = at; i < tokens.length; ) {
    if (isOpen(tokens[i])) {
      i = groupEnd(tokens, i);
      continue;
    }
    depth += angleStep(tokens[i]);
    i += 1;
    if (depth <= 0) return i;
  }
  return tokens.length;
}

const angleStep = ({ text }) => ({ "<": 1, "<<": 2, ">": -1, ">>": -2 })[text] ?? 0;

/** Attributes and visibility, then where the item itself starts. */
function skipPrefix(tokens, at) {
  let i = at;
  const attributes = [];
  while (tokens[i]?.text === "#") {
    const open = tokens[i + 1]?.text === "!" ? i + 2 : i + 1;
    const end = groupEnd(tokens, open);
    if (open === i + 1) attributes.push(tokens.slice(open + 1, end - 1));
    i = end;
  }
  if (tokens[i]?.text === "pub") {
    i += 1;
    const inside = tokens[i + 1]?.text;
    if (tokens[i]?.text === "(" && ["crate", "super", "self", "in"].includes(inside)) {
      i = groupEnd(tokens, i);
    }
  }
  return { attributes, start: i };
}

const MODIFIERS = new Set(["async", "auto", "const", "default", "extern", "safe", "unsafe"]);
const ENDS_AT_SEMICOLON = new Set(["const", "static", "type", "use", "let", "crate"]);
const ENDS_AT_BODY = new Set(["fn", "struct", "enum", "union", "trait", "impl", "mod", "extern"]);

/**
 * The item, statement, field or arm at `at`: where it ends, and for an item its kind, name and the
 * `{` of its body.
 */
function readItem(tokens, at) {
  const { attributes, start } = skipPrefix(tokens, at);
  let i = start;
  while (MODIFIERS.has(tokens[i]?.text)) {
    const next = tokens[i + 1];
    if (tokens[i].text === "const" && !MODIFIERS.has(next?.text) && next?.text !== "fn") break;
    if (!MODIFIERS.has(next?.text) && next?.kind !== "string" && next?.kind !== "ident") break;
    i += next.kind === "string" ? 2 : 1;
  }
  // `extern "C" { ... }`: the modifiers were all there was.
  const kind = i > start && tokens[i]?.text === "{" ? "extern" : tokens[i]?.text;
  const isMacro = tokens[i]?.kind === "ident" && tokens[i + 1]?.text === "!";
  const nameAt = tokens[i + 1]?.text === "mut" ? i + 2 : i + 1;
  const item = { attributes, kind, name: tokens[nameAt]?.text.replace(/^r#/, ""), start: at };

  if (ENDS_AT_SEMICOLON.has(kind)) {
    while (i < tokens.length && tokens[i].text !== ";" && !isClose(tokens[i])) {
      i = isOpen(tokens[i]) ? groupEnd(tokens, i) : i + 1;
    }
    return { ...item, end: tokens[i]?.text === ";" ? i + 1 : i };
  }

  const isItem = ENDS_AT_BODY.has(kind);
  let angles = 0;
  while (i < tokens.length && !isClose(tokens[i])) {
    const token = tokens[i];
    if (token.text === ";" || (!isItem && token.text === ",")) return { ...item, end: i + 1 };
    if (token.text === "{" && (!isItem || angles <= 0)) {
      let end = groupEnd(tokens, i);
      if (isMacro && tokens[end]?.text === ";") end += 1;
      return { ...item, body: i, end };
    }
    if (isItem) angles += angleStep(token);
    i = isOpen(token) ? groupEnd(tokens, i) : i + 1;
  }
  return { ...item, end: i };
}

function* itemsIn(tokens, from = 0, to = tokens.length) {
  for (let at = from; at < to; ) {
    const item = readItem(tokens, at);
    yield item;
    at = Math.max(item.end, at + 1);
  }
}

/** Whether a `cfg` predicate can only hold in a test build. */
function needsTest(predicate) {
  if (predicate.length === 1) return predicate[0].text === "test";
  if (predicate[1]?.text !== "(") return false;
  const parts = [[]];
  for (let i = 2; i < predicate.length - 1; ) {
    const end = isOpen(predicate[i]) ? groupEnd(predicate, i) : i + 1;
    if (predicate[i].text === ",") parts.push([]);
    else parts.at(-1).push(...predicate.slice(i, end));
    i = end;
  }
  const filled = parts.filter((part) => part.length);
  if (predicate[0].text === "all") return filled.some(needsTest);
  if (predicate[0].text === "any") return filled.length > 0 && filled.every(needsTest);
  return false;
}

const isTestOnly = (attribute) =>
  (attribute.length === 1 && attribute[0].text === "test") ||
  (attribute[0]?.text === "cfg" && attribute[1]?.text === "(" && needsTest(attribute.slice(2, -1)));

/** The tokens without what is compiled for tests only. */
export function withoutTests(tokens) {
  const kept = [];
  let depth = 0;
  for (let i = 0; i < tokens.length; ) {
    if (tokens[i].text === "#" && tokens[i + 1]?.text === "!" && tokens[i + 2]?.text === "[") {
      const end = groupEnd(tokens, i + 2);
      if (isTestOnly(tokens.slice(i + 3, end - 1))) {
        if (depth === 0) return [];
        let j = end;
        while (j < tokens.length && tokens[j].text !== "}") {
          j = isOpen(tokens[j]) ? groupEnd(tokens, j) : j + 1;
        }
        i = j;
        continue;
      }
      kept.push(...tokens.slice(i, end));
      i = end;
      continue;
    }
    if (tokens[i].text === "#" && tokens[i + 1]?.text === "[") {
      if (skipPrefix(tokens, i).attributes.some(isTestOnly)) {
        i = readItem(tokens, i).end;
        continue;
      }
      const end = groupEnd(tokens, i + 1);
      kept.push(...tokens.slice(i, end));
      i = end;
      continue;
    }
    if (tokens[i].text === "{") depth += 1;
    else if (tokens[i].text === "}") depth = Math.max(0, depth - 1);
    kept.push(tokens[i]);
    i += 1;
  }
  return kept;
}

/** What a scan for names may look at: no comments, no literals' text, no test-only code. */
export const productionTokens = (source) =>
  withoutTests(tokenize(source)).filter(({ kind }) => kind !== "string" && kind !== "char");

const JUMPS = new Set(["break", "continue", "return"]);
const OPERAND_KEYWORDS = new Set(["as", "box", "break", "else", "for", "if", "in", "let", "match", "move", "mut", "ref", "return", "while", "yield"]);

/** Whether `(` after this token opens arguments or parameters, so that `(a,)` there isn't a tuple. */
function takesArguments(previous) {
  if (!previous) return false;
  if (previous.kind === "ident") return !OPERAND_KEYWORDS.has(previous.text);
  return [")", "]", ">", ">>", "!", "?"].includes(previous.text);
}

/**
 * The tokens with rustfmt's choices undone: the trailing commas it adds when it breaks a line, the
 * braces it puts around a match arm's or a closure's single expression, and the `;` of a last `return`.
 */
function withoutFormatting(tokens) {
  const out = [];

  function group(open, previous) {
    const end = groupEnd(tokens, open);
    const start = out.length;
    out.push(tokens[open]);
    let commas = 0;
    let where = false;
    let jumps = false;
    for (let i = open + 1; i < end - 1; ) {
      if (tokens[i].text === ",") commas += 1;
      if (startsJump(i)) jumps = true;
      if (tokens[i].text === ";" && jumps) {
        jumps = false;
        if (i === end - 2) break;
      }
      if (tokens[i].text === ";") where = false;
      i = one(i, where);
      if (tokens[i - 1].text === "where") where = true;
      else if (tokens[i - 1].text === "}") where = false;
    }
    const tuple = tokens[open].text === "(" && commas === 1 && !takesArguments(previous);
    if (out.at(-1).text === "," && out.length > start + 1 && !tuple) out.pop();
    if (end - 1 > open) out.push(tokens[end - 1]);
    return end;
  }

  function startsJump(i) {
    return JUMPS.has(tokens[i].text) && /^[{};]$/.test(tokens[i - 1]?.text);
  }

  /** Whether the braces at `open` hold one expression and no statement. */
  function isSingleExpression(open, end) {
    if (end - open <= 2 || tokens[open + 1].text === "let") return false;
    for (let i = open + 1; i < end - 1; i = isOpen(tokens[i]) ? groupEnd(tokens, i) : i + 1) {
      if (tokens[i].text === ";") return i === end - 2 && startsJump(open + 1);
    }
    return true;
  }

  function one(i, where) {
    const token = tokens[i];
    const previous = tokens[i - 1];
    if (!isOpen(token)) {
      if (token.kind === "punct" && /^>>?$/.test(token.text) && out.at(-1)?.text === ",") out.pop();
      if (token.text === ">>") out.push({ ...token, text: ">" }, { ...token, text: ">" });
      else out.push(token);
      return i + 1;
    }
    if (token.text === "{") {
      const end = groupEnd(tokens, i);
      const next = tokens[end]?.text;
      const isArm = previous?.text === "=>" && next !== "." && next !== "?";
      const isClosure = /^\|\|?$/.test(previous?.text) && [undefined, ")", "]", "}", ",", ";"].includes(next);
      if ((isArm || isClosure) && isSingleExpression(i, end)) {
        const last = tokens[end - 2].text === ";" ? end - 2 : end - 1;
        for (let inner = i + 1; inner < last; ) inner = one(inner, false);
      } else {
        if (where && out.at(-1)?.text === ",") out.pop();
        group(i, previous);
      }
      if (isArm && next !== ",") out.push({ kind: "punct", text: "," });
      return end;
    }
    return group(i, previous);
  }

  let where = false;
  for (let i = 0; i < tokens.length; ) {
    i = one(i, where);
    if (tokens[i - 1].text === "where") where = true;
  }
  return out;
}

const NAMED = new Set(["fn", "struct", "enum", "union", "const", "static", "type", "trait"]);

/** The name of the type an `impl` block is for: `Turn` for `impl<T> fmt::Debug for &mut Turn<T>`. */
function implTarget(header) {
  let name = null;
  for (let i = 1; i < header.length; ) {
    const { kind, text } = header[i];
    if (text === "where") break;
    if (text === "<") {
      i = anglesEnd(header, i);
      continue;
    }
    if (text === "for") name = null;
    else if (kind === "ident" && text !== "mut" && text !== "dyn") name = text.replace(/^r#/, "");
    i = isOpen(header[i]) ? groupEnd(header, i) : i + 1;
  }
  return name;
}

/** Each named item, and each member of an `impl` or a trait as `Type::member`, with its tokens. */
export function* symbolsIn(tokens) {
  for (const item of itemsIn(tokens)) {
    if (NAMED.has(item.kind)) {
      yield { name: item.name, tokens: tokens.slice(item.start, item.end) };
    }
    if (item.body === undefined || (item.kind !== "impl" && item.kind !== "trait")) continue;
    const header = tokens.slice(item.start, item.body);
    if (header.at(-1).text === ",") header.pop();
    const implAt = header.findIndex(({ text }) => text === "impl");
    const type = item.kind === "trait" ? item.name : implTarget(header.slice(implAt));
    for (const member of itemsIn(tokens, item.body + 1, item.end - 1)) {
      if (!NAMED.has(member.kind)) continue;
      // With its header: `where T: Copy` or another trait is a different method.
      yield {
        name: `${type}::${member.name}`,
        tokens: [...header, ...tokens.slice(member.start, member.end)],
      };
    }
  }
}

/** Each struct's fields and each enum's variants, as `Type::field`. */
export function* fieldsIn(tokens) {
  for (const { kind, name, body, end } of itemsIn(tokens)) {
    if (body === undefined || (kind !== "struct" && kind !== "enum")) continue;
    for (let i = body + 1; i < end - 1; i += 1) {
      i = skipPrefix(tokens, i).start;
      // Not the `B` of a field's `HashMap<A, B>`, which also follows a comma.
      const isField = kind === "enum" || tokens[i + 1]?.text === ":";
      if (tokens[i].kind === "ident" && isField) yield `${name}::${tokens[i].text}`;
      while (i < end - 1 && tokens[i].text !== ",") i = isOpen(tokens[i]) ? groupEnd(tokens, i) : i + 1;
    }
  }
}

/**
 * The hash of a top-level item (`MessageState`) or of an impl's or trait's member (`State::apply`).
 * Where several carry the name (one per platform, or `fmt` of two traits) it covers all of them.
 */
export function hashSymbol(source, name) {
  const found = [...symbolsIn(tokenize(source))].filter((symbol) => symbol.name === name);
  if (found.length === 0) return null;
  return sha256(
    JSON.stringify(found.map((it) => withoutFormatting(it.tokens).map(({ text }) => text))),
  );
}

/** One entry of a `use` tree, or a path in code: its paths in full, and the index after it. */
function readPaths(tokens, at, prefix = []) {
  const segments = [...prefix];
  const { line } = tokens[at];
  let i = tokens[at].text === "::" ? at + 1 : at;
  for (;;) {
    const token = tokens[i];
    if (token?.text === "$") {
      while (i < tokens.length && !/^[;,}]$/.test(tokens[i].text)) {
        i = isOpen(tokens[i]) ? groupEnd(tokens, i) : i + 1;
      }
      return { paths: [], end: i };
    }
    if (token?.text === "{") {
      const end = groupEnd(tokens, i);
      const paths = [];
      for (let inner = i + 1; inner < end - 1; ) {
        if (tokens[inner].text === ",") {
          inner += 1;
          continue;
        }
        const entry = readPaths(tokens, inner, segments);
        paths.push(...entry.paths);
        inner = Math.max(entry.end, inner + 1);
      }
      return { paths, end };
    }
    if (token?.text === "*") {
      return { paths: [{ segments: [...segments, "*"], line }], end: i + 1 };
    }
    if (token?.kind !== "ident") break;
    const isGroupSelf = token.text === "self" && segments.length > 0;
    if (!isGroupSelf) segments.push(token.text.replace(/^r#/, ""));
    i += 1;
    if (tokens[i]?.text !== "::") break;
    i += 1;
  }
  let alias = segments.at(-1);
  if (tokens[i]?.text === "as" && tokens[i + 1]?.kind === "ident") {
    alias = tokens[i + 1].text;
    i += 2;
  }
  return { paths: segments.length ? [{ segments, alias, line }] : [], end: i };
}

/**
 * Every path in the tokens, with groups expanded and imported names replaced by what they stand for, as
 * `{ segments, module, line }`. `module` is the inline module it is written in.
 */
export function pathsIn(tokens) {
  const paths = [];
  const aliases = new Map();
  const modules = [];
  let depth = 0;
  for (let i = 0; i < tokens.length; ) {
    const { kind, text } = tokens[i];
    if (text === "{") depth += 1;
    if (text === "}") {
      depth -= 1;
      if (modules.at(-1)?.depth === depth) modules.pop();
    }
    const module = modules.map(({ name }) => name);
    if (text === "mod" && tokens[i + 2]?.text === "{") {
      modules.push({ name: tokens[i + 1].text, depth });
      i += 2;
      continue;
    }
    // Not the `use<'a>` of a return type.
    if (text === "use" && tokens[i + 1]?.text !== "<") {
      const entry = readPaths(tokens, i + 1);
      for (const path of entry.paths) {
        paths.push({ ...path, module });
        if (path.alias && path.alias !== "_") aliases.set(path.alias, path.segments);
      }
      i = Math.max(entry.end, i + 1);
      continue;
    }
    if (kind === "ident" && tokens[i + 1]?.text === "::") {
      const before = tokens[i - 1]?.text;
      const isTail =
        before === "." || before === "$" || (before === "::" && /[\w>)\]]$/.test(tokens[i - 2]?.text));
      let end = i + 1;
      const segments = [text.replace(/^r#/, "")];
      while (tokens[end]?.text === "::" && tokens[end + 1]?.kind === "ident") {
        segments.push(tokens[end + 1].text.replace(/^r#/, ""));
        end += 2;
      }
      if (!isTail) paths.push({ segments, module, line: tokens[i].line });
      i = end;
      continue;
    }
    i += 1;
  }

  return paths.map(({ segments, module, line }) => {
    let full = segments;
    for (const seen = new Set(); aliases.has(full[0]) && !seen.has(full[0]); ) {
      seen.add(full[0]);
      full = [...aliases.get(full[0]), ...full.slice(1)];
    }
    return { segments: full, module, line };
  });
}

/** The `mod name;` declarations: the modules a file has in other files. */
export function moduleDeclarations(tokens) {
  const modules = [];
  let depth = 0;
  for (let i = 0; i < tokens.length; i += 1) {
    if (tokens[i].text === "{") depth += 1;
    else if (tokens[i].text === "}") depth -= 1;
    else if (depth === 0 && tokens[i].text === "mod" && tokens[i + 2]?.text === ";") {
      modules.push({ name: tokens[i + 1].text.replace(/^r#/, ""), at: i });
    }
  }
  return modules.map(({ name, at }) => {
    const files = [];
    // Its attributes end where the item before it does.
    let from = at;
    while (from > 0 && tokens[from - 1].text !== ";" && tokens[from - 1].text !== "}") from -= 1;
    for (let i = from; i < at; i += 1) {
      if (tokens[i].text === "path" && tokens[i + 1]?.text === "=") {
        files.push(tokens[i + 2].text.slice(1, -1));
      }
    }
    return { name, files };
  });
}
