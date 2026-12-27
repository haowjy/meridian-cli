//! Reads Rust source as tokens: enough to find an item by name, hash it whatever its formatting, and
//! list the paths a file uses. It is not a parser, and macros are not expanded.

use crate::{json, sha256};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    String,
    Char,
    Lifetime,
    Ident,
    Number,
    Punct,
}

#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub line: usize,
}

impl<'a> Token<'a> {
    fn opens(&self) -> bool {
        self.kind == Kind::Punct && matches!(self.text, "(" | "[" | "{")
    }

    fn closes(&self) -> bool {
        self.kind == Kind::Punct && matches!(self.text, ")" | "]" | "}")
    }

    /// An identifier's name, which `r#` isn't part of.
    pub fn name(&self) -> &'a str {
        self.text.strip_prefix("r#").unwrap_or(self.text)
    }
}

/// Longest first.
const PUNCTUATION: [&str; 24] = [
    "<<=", ">>=", "...", "..=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=",
    "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>", "..",
];

pub fn is_word(char: char) -> bool {
    char.is_ascii_alphanumeric() || char == '_'
}

/// With the byte order mark that may start a file.
fn is_space(char: char) -> bool {
    char.is_whitespace() || char == '\u{feff}'
}

/// The length of what `text` starts with whose characters all pass.
fn run_of(text: &str, passes: impl Fn(char) -> bool) -> usize {
    text.find(|char| !passes(char)).unwrap_or(text.len())
}

fn block_comment(rest: &str) -> Option<usize> {
    let mut depth = 0;
    let mut at = 0;
    loop {
        at += rest[at..].find(['/', '*'])?;
        if rest[at..].starts_with("/*") {
            depth += 1;
            at += 2;
        } else if rest[at..].starts_with("*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += 1;
        }
    }
}

/// The length of a `"` string with escapes, at its opening quote.
pub fn quoted(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 1;
    if bytes.first() != Some(&b'"') {
        return None;
    }
    while at < bytes.len() {
        match bytes[at] {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    None
}

fn string(rest: &str) -> Option<usize> {
    let raw = ["br", "cr", "r"]
        .iter()
        .find_map(|it| rest.strip_prefix(it));
    if let Some(raw) = raw {
        let hashes = run_of(raw, |it| it == '#');
        if let Some(body) = raw[hashes..].strip_prefix('"') {
            let close = format!("\"{}", &raw[..hashes]);
            if let Some(end) = body.find(&close) {
                return Some(rest.len() - body.len() + end + close.len());
            }
        }
    }
    let quote = rest.strip_prefix(['b', 'c']).unwrap_or(rest);
    Some(rest.len() - quote.len() + quoted(quote)?)
}

fn char_literal(rest: &str) -> Option<usize> {
    let body = rest.strip_prefix('b').unwrap_or(rest).strip_prefix('\'')?;
    let one = |text: &str| text.chars().next().map(char::len_utf8);
    let mut lengths = [None; 3];
    if let Some(escape) = body.strip_prefix('\\') {
        if escape.starts_with("u{") {
            lengths[0] = escape.find('}').map(|end| end + 2);
        }
        lengths[1] = escape.starts_with('x').then_some(4);
        lengths[2] = one(escape).map(|length| length + 1);
    } else if !body.starts_with('\'') {
        lengths[0] = one(body);
    }
    let closed = |length: &usize| body.get(*length..).is_some_and(|it| it.starts_with('\''));
    let length = lengths.into_iter().flatten().find(closed)?;
    Some(rest.len() - body.len() + length + 1)
}

fn ident(rest: &str) -> Option<usize> {
    let plain = |text: &str| {
        let starts = text.starts_with(|it: char| it.is_alphabetic() || it == '_');
        starts.then(|| run_of(text, |it| it.is_alphanumeric() || it == '_'))
    };
    let raw = rest.strip_prefix("r#").and_then(plain);
    raw.map(|length| length + 2).or_else(|| plain(rest))
}

fn number(rest: &str) -> Option<usize> {
    if !rest.starts_with(|it: char| it.is_ascii_digit()) {
        return None;
    }
    let digits = |at: usize| run_of(&rest[at..], |it| it.is_ascii_digit() || it == '_');
    let mut at = 0;
    if !["0x", "0o", "0b"].iter().any(|it| rest.starts_with(it)) {
        at = digits(0);
        // A digit must follow the dot, so `1..2` and `1.max(2)` are not floats.
        let fraction = rest[at..].strip_prefix('.');
        if fraction.is_some_and(|it| it.starts_with(|it: char| it.is_ascii_digit())) {
            at += 1 + digits(at + 1);
        }
        if let Some(exponent) = rest[at..].strip_prefix(['e', 'E']) {
            let sign = usize::from(exponent.starts_with(['+', '-']));
            let length = digits(at + 1 + sign);
            if length > 0 {
                at += 1 + sign + length;
            }
        }
    }
    Some(at + run_of(&rest[at..], is_word))
}

/// The length of what `rest` starts with, and its kind; none for space and comments.
fn lexeme(rest: &str) -> Option<(Option<Kind>, usize)> {
    if rest.starts_with("/*") {
        return Some((None, block_comment(rest)?));
    }
    if rest.starts_with("//") {
        return Some((None, run_of(rest, |it| it != '\n')));
    }
    let space = run_of(rest, is_space);
    if space > 0 {
        return Some((None, space));
    }
    // A raw string before the identifier `r`, a char before a lifetime.
    let found = (string(rest).map(|it| (Kind::String, it)))
        .or_else(|| char_literal(rest).map(|it| (Kind::Char, it)))
        .or_else(|| Some((Kind::Lifetime, 1 + ident(rest.strip_prefix('\'')?)?)))
        .or_else(|| ident(rest).map(|it| (Kind::Ident, it)))
        .or_else(|| number(rest).map(|it| (Kind::Number, it)))
        .or_else(|| {
            let first = rest.chars().next().filter(|it| *it != '"')?;
            let known = PUNCTUATION.iter().find(|it| rest.starts_with(**it));
            Some((Kind::Punct, known.map_or(first.len_utf8(), |it| it.len())))
        });
    found.map(|(kind, length)| (Some(kind), length))
}

/// Every token but comments.
pub fn tokenize(source: &str) -> Result<Vec<Token<'_>>, String> {
    let mut tokens = Vec::new();
    let mut at = source
        .strip_prefix('\u{feff}')
        .map_or(0, |_| '\u{feff}'.len_utf8());
    let mut line = 1;
    // A Rust shebang (`#!` not followed by `[`) at the start of a file runs to the end of the line.
    if source[at..].starts_with("#!") && !source[at + 2..].trim_start().starts_with('[') {
        at += run_of(&source[at..], |it| it != '\n');
    }
    while at < source.len() {
        let (kind, length) = lexeme(&source[at..])
            .ok_or_else(|| format!("line {line}: can't read the Rust token that starts here"))?;
        let text = &source[at..at + length];
        if let Some(kind) = kind {
            tokens.push(Token { kind, text, line });
        }
        line += text.matches('\n').count();
        at += length;
    }
    Ok(tokens)
}

/// The text of the token at `at`, or nothing past either end.
fn text<'a>(tokens: &[Token<'a>], at: usize) -> &'a str {
    tokens.get(at).map_or("", |token| token.text)
}

/// The text of the token `back` before `at`, or nothing where there is none.
fn text_before<'a>(tokens: &[Token<'a>], at: usize, back: usize) -> &'a str {
    at.checked_sub(back).map_or("", |at| text(tokens, at))
}

/// The tokens from `from` to `to`, or what there is of them in source that stops short.
fn between<'t, 'a>(tokens: &'t [Token<'a>], from: usize, to: usize) -> &'t [Token<'a>] {
    tokens.get(from..to.min(tokens.len())).unwrap_or_default()
}

/// The index just past the group that opens at `at`.
fn group_end(tokens: &[Token], at: usize) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(at) {
        if token.opens() {
            depth += 1;
        } else if token.closes() {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
    }
    tokens.len()
}

/// The index after the token at `at`, or after the group that it opens.
fn step(tokens: &[Token], at: usize) -> usize {
    if tokens[at].opens() {
        group_end(tokens, at)
    } else {
        at + 1
    }
}

fn angle_step(text: &str) -> i32 {
    match text {
        "<" => 1,
        "<<" => 2,
        ">" => -1,
        ">>" => -2,
        _ => 0,
    }
}

/// The index just past the `<...>` that opens at `at`.
fn angles_end(tokens: &[Token], at: usize) -> usize {
    let mut depth = 0;
    let mut i = at;
    while i < tokens.len() {
        depth += angle_step(tokens[i].text);
        let is_group = tokens[i].opens();
        i = step(tokens, i);
        if depth <= 0 && !is_group {
            return i;
        }
    }
    tokens.len()
}

/// Attributes and visibility, then where the item itself starts.
fn skip_prefix<'t, 'a>(tokens: &'t [Token<'a>], at: usize) -> (Vec<&'t [Token<'a>]>, usize) {
    let mut i = at;
    let mut attributes = Vec::new();
    while text(tokens, i) == "#" {
        let is_inner = text(tokens, i + 1) == "!";
        let open = i + 1 + usize::from(is_inner);
        if text(tokens, open) != "[" {
            break;
        }
        let end = group_end(tokens, open);
        if !is_inner {
            attributes.push(between(tokens, open + 1, end - 1));
        }
        i = end;
    }
    if text(tokens, i) == "pub" {
        i += 1;
        let inside = text(tokens, i + 1);
        if text(tokens, i) == "(" && matches!(inside, "crate" | "super" | "self" | "in") {
            i = group_end(tokens, i);
        }
    }
    (attributes, i)
}

fn is_modifier(text: &str) -> bool {
    matches!(
        text,
        "async" | "auto" | "const" | "default" | "extern" | "safe" | "unsafe"
    )
}

/// An item, statement, field or arm.
struct Item<'a> {
    /// For an item, the keyword that says what it is.
    kind: &'a str,
    name: &'a str,
    start: usize,
    /// Where the `{` of its body is.
    body: Option<usize>,
    end: usize,
}

/// The item, statement, field or arm at `at`.
fn read_item<'a>(tokens: &[Token<'a>], at: usize) -> Item<'a> {
    let start = skip_prefix(tokens, at).1;
    let mut i = start;
    while is_modifier(text(tokens, i)) {
        let next = tokens.get(i + 1);
        let next_text = text(tokens, i + 1);
        if text(tokens, i) == "const" && !is_modifier(next_text) && next_text != "fn" {
            break;
        }
        i += match next.map(|it| it.kind) {
            Some(Kind::String) => 2,
            Some(Kind::Ident) => 1,
            _ => break,
        };
    }
    // `extern "C" { ... }`: the modifiers were all there was.
    let kind = if i > start && text(tokens, i) == "{" {
        "extern"
    } else {
        text(tokens, i)
    };
    let is_macro =
        tokens.get(i).is_some_and(|it| it.kind == Kind::Ident) && text(tokens, i + 1) == "!";
    let name_at = i + 1 + usize::from(text(tokens, i + 1) == "mut");
    let name = tokens.get(name_at).map_or("", Token::name);
    let item = |body, end| Item {
        kind,
        name,
        start: at,
        body,
        end,
    };

    if matches!(kind, "const" | "static" | "type" | "use" | "let" | "crate") {
        while i < tokens.len() && tokens[i].text != ";" && !tokens[i].closes() {
            i = step(tokens, i);
        }
        return item(None, i + usize::from(text(tokens, i) == ";"));
    }

    let is_item = matches!(
        kind,
        "fn" | "struct" | "enum" | "union" | "trait" | "impl" | "mod" | "extern"
    );
    let mut angles = 0;
    while i < tokens.len() && !tokens[i].closes() {
        let token = tokens[i].text;
        if token == ";" || (!is_item && token == ",") {
            return item(None, i + 1);
        }
        if token == "{" && (!is_item || angles <= 0) {
            let end = group_end(tokens, i);
            let semicolon = is_macro && text(tokens, end) == ";";
            return item(Some(i), end + usize::from(semicolon));
        }
        if is_item {
            angles += angle_step(token);
        }
        i = step(tokens, i);
    }
    item(None, i)
}

fn items_in<'a>(tokens: &[Token<'a>], from: usize, to: usize) -> impl Iterator<Item = Item<'a>> {
    let mut at = from;
    std::iter::from_fn(move || {
        let item = (at < to).then(|| read_item(tokens, at))?;
        at = item.end.max(at + 1);
        Some(item)
    })
}

/// Whether a `cfg` predicate can only hold in a test build.
fn needs_test(predicate: &[Token]) -> bool {
    if let [only] = predicate {
        return only.text == "test";
    }
    if text(predicate, 1) != "(" {
        return false;
    }
    let mut parts = vec![];
    let mut from = 2;
    let mut i = 2;
    while i < predicate.len() {
        if i == predicate.len() - 1 || predicate[i].text == "," {
            parts.push(&predicate[from..i]);
            from = i + 1;
        }
        i = step(predicate, i);
    }
    parts.retain(|part| !part.is_empty());
    match predicate[0].text {
        "all" => parts.into_iter().any(needs_test),
        "any" => !parts.is_empty() && parts.into_iter().all(needs_test),
        _ => false,
    }
}

fn is_test_only(attribute: &[Token]) -> bool {
    match attribute {
        [only] => only.text == "test",
        [cfg, open, predicate @ .., _] => {
            cfg.text == "cfg" && open.text == "(" && needs_test(predicate)
        }
        _ => false,
    }
}

/// The tokens without what is compiled for tests only.
pub fn without_tests<'a>(tokens: &[Token<'a>]) -> Vec<Token<'a>> {
    let mut kept = Vec::with_capacity(tokens.len());
    let mut depth = 0usize;
    let mut i = 0;
    while i < tokens.len() {
        let mut end = i + 1;
        if tokens[i].text == "#" && text(tokens, i + 1) == "!" && text(tokens, i + 2) == "[" {
            end = group_end(tokens, i + 2);
            if is_test_only(between(tokens, i + 3, end - 1)) {
                if depth == 0 {
                    return Vec::new();
                }
                // What is left of the block that it stands in.
                while end < tokens.len() && tokens[end].text != "}" {
                    end = step(tokens, end);
                }
                i = end;
                continue;
            }
        } else if tokens[i].text == "#" && text(tokens, i + 1) == "[" {
            if skip_prefix(tokens, i).0.into_iter().any(is_test_only) {
                i = read_item(tokens, i).end;
                continue;
            }
            end = group_end(tokens, i + 1);
        } else if tokens[i].text == "{" {
            depth += 1;
        } else if tokens[i].text == "}" {
            depth = depth.saturating_sub(1);
        }
        kept.extend_from_slice(&tokens[i..end]);
        i = end;
    }
    kept
}

/// What a scan for names may look at: no comments, no literals' text, no test-only code.
pub fn production_tokens(source: &str) -> Result<Vec<Token<'_>>, String> {
    let mut tokens = without_tests(&tokenize(source)?);
    tokens.retain(|it| !matches!(it.kind, Kind::String | Kind::Char));
    Ok(tokens)
}

/// Whether `(` after this token opens arguments or parameters, so that `(a,)` there isn't a tuple.
fn takes_arguments(previous: Option<&Token>) -> bool {
    match previous {
        None => false,
        Some(it) if it.kind == Kind::Ident => !matches!(
            it.text,
            "as" | "box"
                | "break"
                | "else"
                | "for"
                | "if"
                | "in"
                | "let"
                | "match"
                | "move"
                | "mut"
                | "ref"
                | "return"
                | "while"
                | "yield"
        ),
        Some(it) => matches!(it.text, ")" | "]" | ">" | ">>" | "!" | "?"),
    }
}

/// Undoes rustfmt's choices: the trailing commas it adds when it breaks a line, the braces it puts
/// around a match arm's or a closure's single expression, and the `;` of a last `return`.
struct Unformatted<'t, 'a> {
    tokens: &'t [Token<'a>],
    out: Vec<&'a str>,
}

impl<'t, 'a> Unformatted<'t, 'a> {
    fn of(tokens: &'t [Token<'a>]) -> Vec<&'a str> {
        let mut this = Unformatted {
            tokens,
            out: Vec::with_capacity(tokens.len()),
        };
        let mut in_where = false;
        let mut i = 0;
        while i < tokens.len() {
            i = this.one(i, in_where);
            in_where |= tokens[i - 1].text == "where";
        }
        this.out
    }

    fn drop_comma(&mut self) {
        if self.out.last() == Some(&",") {
            self.out.pop();
        }
    }

    fn starts_jump(&self, at: usize) -> bool {
        matches!(self.tokens[at].text, "break" | "continue" | "return")
            && matches!(text_before(self.tokens, at, 1), "{" | "}" | ";")
    }

    /// Whether the braces at `open` hold one expression and no statement.
    fn is_single_expression(&self, open: usize, end: usize) -> bool {
        if end - open <= 2 || self.tokens[open + 1].text == "let" {
            return false;
        }
        let mut i = open + 1;
        while i < end - 1 {
            if self.tokens[i].text == ";" {
                return i == end - 2 && self.starts_jump(open + 1);
            }
            i = step(self.tokens, i);
        }
        true
    }

    /// Writes the group that opens at `open`, and returns the index after it.
    fn group(&mut self, open: usize) -> usize {
        let tokens = self.tokens;
        let end = group_end(tokens, open);
        let start = self.out.len();
        self.out.push(tokens[open].text);
        let mut commas = 0;
        let mut in_where = false;
        let mut jumps = false;
        let mut i = open + 1;
        while i < end - 1 {
            if tokens[i].text == "," {
                commas += 1;
            }
            jumps |= self.starts_jump(i);
            if tokens[i].text == ";" {
                if jumps && i == end - 2 {
                    break;
                }
                jumps = false;
                in_where = false;
            }
            i = self.one(i, in_where);
            match tokens[i - 1].text {
                "where" => in_where = true,
                "}" => in_where = false,
                _ => {}
            }
        }
        let previous = open.checked_sub(1).map(|at| &tokens[at]);
        let is_tuple = tokens[open].text == "(" && commas == 1 && !takes_arguments(previous);
        if self.out.len() > start + 1 && !is_tuple {
            self.drop_comma();
        }
        if end - 1 > open {
            self.out.push(tokens[end - 1].text);
        }
        end
    }

    /// Writes the token or group at `at`, and returns the index after it.
    fn one(&mut self, at: usize, in_where: bool) -> usize {
        let tokens = self.tokens;
        let token = tokens[at];
        if !token.opens() {
            if matches!(token.text, ">" | ">>") {
                self.drop_comma();
            }
            match token.text {
                ">>" => self.out.extend([">", ">"]),
                text => self.out.push(text),
            }
            return at + 1;
        }
        if token.text != "{" {
            return self.group(at);
        }
        let end = group_end(tokens, at);
        let next = text(tokens, end);
        let previous = text_before(tokens, at, 1);
        let is_arm = previous == "=>" && !matches!(next, "." | "?");
        let is_closure =
            matches!(previous, "|" | "||") && matches!(next, "" | ")" | "]" | "}" | "," | ";");
        if (is_arm || is_closure) && self.is_single_expression(at, end) {
            let last = end - 1 - usize::from(tokens[end - 2].text == ";");
            let mut inner = at + 1;
            while inner < last {
                inner = self.one(inner, false);
            }
        } else {
            if in_where {
                self.drop_comma();
            }
            self.group(at);
        }
        if is_arm && next != "," {
            self.out.push(",");
        }
        end
    }
}

/// The name of the type an `impl` block is for: `Turn` for `impl<T> fmt::Debug for &mut Turn<T>`.
fn impl_target<'a>(header: &[Token<'a>]) -> &'a str {
    let mut name = "";
    let mut i = 1;
    while i < header.len() {
        match header[i].text {
            "where" => break,
            "<" => {
                i = angles_end(header, i);
                continue;
            }
            "for" => name = "",
            "mut" | "dyn" => {}
            _ if header[i].kind == Kind::Ident => name = header[i].name(),
            _ => {}
        }
        i = step(header, i);
    }
    name
}

/// A named item, or a member of an `impl` or a trait as `Type::member`.
pub struct Symbol<'t, 'a> {
    pub name: String,
    /// A member's `impl` line: `where T: Copy` or another trait is a different method.
    header: &'t [Token<'a>],
    tokens: &'t [Token<'a>],
}

fn is_named(kind: &str) -> bool {
    matches!(
        kind,
        "fn" | "struct" | "enum" | "union" | "const" | "static" | "type" | "trait"
    )
}

pub fn symbols_in<'t, 'a>(tokens: &'t [Token<'a>]) -> Vec<Symbol<'t, 'a>> {
    let mut symbols = Vec::new();
    for item in items_in(tokens, 0, tokens.len()) {
        if is_named(item.kind) {
            symbols.push(Symbol {
                name: item.name.to_owned(),
                header: &[],
                tokens: &tokens[item.start..item.end],
            });
        }
        let Some(body) = item.body.filter(|_| matches!(item.kind, "impl" | "trait")) else {
            continue;
        };
        let mut header = &tokens[item.start..body];
        if let [rest @ .., last] = header
            && last.text == ","
        {
            header = rest;
        }
        let owner = if item.kind == "trait" {
            item.name
        } else {
            let at = header.iter().position(|it| it.text == "impl");
            impl_target(&header[at.unwrap_or(0)..])
        };
        for member in items_in(tokens, body + 1, item.end - 1) {
            if is_named(member.kind) {
                symbols.push(Symbol {
                    name: format!("{owner}::{}", member.name),
                    header,
                    tokens: &tokens[member.start..member.end],
                });
            }
        }
    }
    symbols
}

/// Each struct's fields and each enum's variants, as `Type::field`.
pub fn fields_in(tokens: &[Token]) -> Vec<String> {
    let mut fields = Vec::new();
    for item in items_in(tokens, 0, tokens.len()) {
        let Some(body) = item.body.filter(|_| matches!(item.kind, "struct" | "enum")) else {
            continue;
        };
        let mut i = body + 1;
        while i < item.end - 1 {
            i = skip_prefix(tokens, i).1;
            // Not the `B` of a field's `HashMap<A, B>`, which also follows a comma.
            let is_field = item.kind == "enum" || text(tokens, i + 1) == ":";
            if tokens.get(i).is_some_and(|it| it.kind == Kind::Ident) && is_field {
                fields.push(format!("{}::{}", item.name, tokens[i].text));
            }
            while i < item.end - 1 && tokens[i].text != "," {
                i = step(tokens, i);
            }
            i += 1;
        }
    }
    fields
}

/// The hash of a top-level item (`MessageState`) or of an impl's or trait's member (`State::apply`).
/// Where several carry the name (one per platform, or `fmt` of two traits) it covers all of them.
pub fn hash_symbol(source: &str, name: &str) -> Result<Option<String>, String> {
    let tokens = tokenize(source)?;
    let found: Vec<String> = symbols_in(&tokens)
        .into_iter()
        .filter(|symbol| symbol.name == name)
        .map(|symbol| {
            let texts = Unformatted::of(&[symbol.header, symbol.tokens].concat());
            let quoted: Vec<String> = texts.into_iter().map(json::quote).collect();
            format!("[{}]", quoted.join(","))
        })
        .collect();
    let hash = || sha256::hex(&format!("[{}]", found.join(",")));
    Ok((!found.is_empty()).then(hash))
}

/// A path that code names.
#[derive(Clone, Debug)]
pub struct PathUse<'a> {
    pub segments: Vec<&'a str>,
    /// The inline module it is written in.
    pub module: Vec<&'a str>,
    pub line: usize,
}

/// An entry of a `use` tree: its path in full, and the name it brings in.
struct Import<'a> {
    segments: Vec<&'a str>,
    alias: Option<&'a str>,
    line: usize,
}

/// Reads one entry of a `use` tree into `imports`, and returns the index after it.
fn read_imports<'a>(
    tokens: &[Token<'a>],
    at: usize,
    prefix: &[&'a str],
    imports: &mut Vec<Import<'a>>,
) -> usize {
    let mut segments = prefix.to_vec();
    let line = tokens.get(at).map_or(0, |it| it.line);
    let mut i = at + usize::from(text(tokens, at) == "::");
    loop {
        match text(tokens, i) {
            // A macro's variable: which path it is, only the macro's caller says.
            "$" => {
                while i < tokens.len() && !matches!(tokens[i].text, ";" | "," | "}") {
                    i = step(tokens, i);
                }
                return i;
            }
            "{" => {
                let end = group_end(tokens, i);
                let mut inner = i + 1;
                while inner < end - 1 {
                    inner = if tokens[inner].text == "," {
                        inner + 1
                    } else {
                        read_imports(tokens, inner, &segments, imports).max(inner + 1)
                    };
                }
                return end;
            }
            "*" => {
                segments.push("*");
                imports.push(Import {
                    segments,
                    alias: None,
                    line,
                });
                return i + 1;
            }
            _ => {}
        }
        let Some(token) = tokens.get(i).filter(|it| it.kind == Kind::Ident) else {
            break;
        };
        let is_group_self = token.text == "self" && !segments.is_empty();
        if !is_group_self {
            segments.push(token.name());
        }
        i += 1;
        if text(tokens, i) != "::" {
            break;
        }
        i += 1;
    }
    let mut alias = segments.last().copied();
    if text(tokens, i) == "as" && tokens.get(i + 1).is_some_and(|it| it.kind == Kind::Ident) {
        alias = Some(tokens[i + 1].text);
        i += 2;
    }
    if !segments.is_empty() {
        imports.push(Import {
            segments,
            alias,
            line,
        });
    }
    i
}

/// Every path in the tokens, with groups expanded and imported names replaced by what they stand for.
pub fn paths_in<'a>(tokens: &[Token<'a>]) -> Vec<PathUse<'a>> {
    let mut paths = Vec::new();
    let mut aliases: HashMap<&str, Vec<&str>> = HashMap::new();
    // The inline modules around `i`, and how deep each opened.
    let mut modules: Vec<(&str, i32)> = Vec::new();
    let mut depth = 0;
    let mut i = 0;
    while i < tokens.len() {
        let Token { kind, text: it, .. } = tokens[i];
        if it == "{" {
            depth += 1;
        }
        if it == "}" {
            depth -= 1;
            modules.pop_if(|(_, opened)| *opened == depth);
        }
        if it == "mod" && text(tokens, i + 2) == "{" {
            modules.push((tokens[i + 1].name(), depth));
            i += 2;
            continue;
        }
        let module = || modules.iter().map(|(name, _)| *name).collect();
        // Not the `use<'a>` of a return type.
        if it == "use" && text(tokens, i + 1) != "<" {
            let mut imports = Vec::new();
            let end = read_imports(tokens, i + 1, &[], &mut imports);
            for Import {
                segments,
                alias,
                line,
            } in imports
            {
                if let Some(alias) = alias.filter(|it| *it != "_") {
                    aliases.insert(alias, segments.clone());
                }
                paths.push(PathUse {
                    segments,
                    module: module(),
                    line,
                });
            }
            i = end.max(i + 1);
            continue;
        }
        if kind == Kind::Ident && text(tokens, i + 1) == "::" {
            let is_tail = match text_before(tokens, i, 1) {
                "." | "$" => true,
                "::" => text_before(tokens, i, 2)
                    .ends_with(|it| is_word(it) || matches!(it, '>' | ')' | ']')),
                _ => false,
            };
            let mut end = i + 1;
            let mut segments = vec![tokens[i].name()];
            while text(tokens, end) == "::"
                && tokens.get(end + 1).is_some_and(|it| it.kind == Kind::Ident)
            {
                segments.push(tokens[end + 1].name());
                end += 2;
            }
            if !is_tail {
                paths.push(PathUse {
                    segments,
                    module: module(),
                    line: tokens[i].line,
                });
            }
            i = end;
            continue;
        }
        i += 1;
    }

    for path in &mut paths {
        let mut seen = HashSet::new();
        while let Some(meant) = aliases.get(path.segments[0])
            && seen.insert(path.segments[0])
        {
            path.segments.splice(..1, meant.iter().copied());
        }
    }
    paths
}

/// A `mod name;`: a module in another file, or in those that `#[path]` attributes name.
pub struct ModuleDeclaration<'a> {
    pub name: &'a str,
    pub files: Vec<&'a str>,
}

pub fn module_declarations<'a>(tokens: &[Token<'a>]) -> Vec<ModuleDeclaration<'a>> {
    let mut modules = Vec::new();
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate() {
        match token.text {
            "{" => depth += 1,
            "}" => depth -= 1,
            "mod" if depth == 0 && text(tokens, i + 2) == ";" => {
                // Its attributes end where the item before it does.
                let before = &tokens[..i];
                let from = before.iter().rposition(|it| matches!(it.text, ";" | "}"));
                let attributes = &before[from.map_or(0, |at| at + 1)..];
                let files = attributes.windows(3).filter_map(|it| {
                    let is_path =
                        it[0].text == "path" && it[1].text == "=" && it[2].kind == Kind::String;
                    is_path
                        .then(|| it[2].text.strip_prefix('"')?.strip_suffix('"'))
                        .flatten()
                });
                modules.push(ModuleDeclaration {
                    name: tokens[i + 1].name(),
                    files: files.collect(),
                });
            }
            _ => {}
        }
    }
    modules
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = r###"
#[derive(Debug)]
pub enum Kind { A, B }

impl<'a, T: Into<String>> Machine<'a, T> where T: Copy {
    pub(crate) async fn step(&mut self, kind: Kind) -> Result<u8, Error> {
        let mark = '"';
        match kind {
            Kind::A => self.go(r#"a "quoted" // word"#, 'x', b'\''),
            other => return Err(Error::new(&self.very_long_name, other)),
        }
    }
    pub const unsafe fn peek(&self) -> u8 { 1 }
}

impl fmt::Display for Machine<'_, u8> { fn fmt(&self) { a() } }
impl fmt::Debug for Machine<'_, u8> { fn fmt(&self) { b() } }
impl Machine<'static, u8> { fn r#type(&self) {} }
"###;

    fn hash(source: &str, name: &str) -> Option<String> {
        hash_symbol(source, name).unwrap()
    }

    fn paths(tokens: &[Token]) -> Vec<String> {
        let paths = paths_in(tokens);
        paths.iter().map(|it| it.segments.join("::")).collect()
    }

    #[test]
    fn comments_and_rustfmts_choices_dont_change_a_hash() {
        let formatted = r###"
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
                self.go(r#"a "quoted" // word"#, 'x', b'\'')
            }
            other => {
                return Err(Error::new(
                    &self.very_long_name,
                    other,
                ));
            }
        }
    }
}"###;
        for name in ["Kind", "Machine::step"] {
            assert!(hash(CODE, name).is_some());
            assert_eq!(hash(formatted, name), hash(CODE, name), "{name}");
        }
    }

    #[test]
    fn a_change_of_code_changes_the_hash() {
        for (from, to) in [
            ("// word", "// words"),
            ("'x'", "'y'"),
            ("T: Copy", "T: Clone"),
            ("async fn step", "fn step"),
            ("return Err", "Err"),
        ] {
            let changed = CODE.replacen(from, to, 1);
            assert_ne!(changed, CODE);
            assert_ne!(
                hash(&changed, "Machine::step"),
                hash(CODE, "Machine::step"),
                "{from}"
            );
        }
        for (one, other) in [
            ("fn f() { (a,) }", "fn f() { (a) }"),
            ("fn f() { a(); }", "fn f() { a() }"),
            ("fn f() { a & &b }", "fn f() { a && b }"),
        ] {
            assert_ne!(hash(one, "f"), hash(other, "f"), "{one}");
        }
    }

    #[test]
    fn a_member_is_found_in_any_impl_of_its_type_and_only_there() {
        assert!(hash(CODE, "Machine::peek").is_some());
        assert!(hash(CODE, "Machine::type").is_some());
        // `fmt` of both traits.
        let debug_only = CODE.replace("b()", "c()");
        assert_ne!(
            hash(&debug_only, "Machine::fmt"),
            hash(CODE, "Machine::fmt")
        );
        for missing in ["step", "Machine::gone", "Kind::step", "Display::fmt"] {
            assert_eq!(hash(CODE, missing), None, "{missing}");
        }
    }

    #[test]
    fn source_that_cant_be_read_is_an_error_not_a_hash() {
        let error = tokenize("fn a() {}\nlet x = \"open").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn a_scan_sees_neither_comments_literals_nor_test_only_code() {
        let source = r#"
    // std::fs::a
    const A: &str = "std::fs::b";
    #[cfg(not(test))] fn real() { std::net::x(); }
    #[cfg(all(test, unix))] use std::fs::{self, File};
    #[cfg(test)] #[allow(unused)] mod tests { fn t() { std::fs::c(); } }
    fn after() { tokio::spawn(); }"#;
        let tokens = production_tokens(source).unwrap();
        assert_eq!(paths(&tokens), ["std::net::x", "tokio::spawn"]);
    }

    #[test]
    fn groups_renames_and_imported_names_are_written_out() {
        let source = "use std::{io, fs::{self as f, File}}; fn a() { f::rename(); }";
        assert_eq!(
            paths(&tokenize(source).unwrap()),
            ["std::io", "std::fs", "std::fs::File", "std::fs::rename"]
        );
    }

    #[test]
    fn inner_cfg_test_strips_its_block_or_file_and_macro_variables_are_skipped() {
        let production = |source| paths(&production_tokens(source).unwrap());
        let inner = "
    mod tests {
      #![allow(unused)]
      #![cfg(test)]
      use std::fs;
      mod nested { use std::net; }
    }
    fn after() { tokio::spawn(); }";
        assert_eq!(production(inner), ["tokio::spawn"]);
        assert!(production("#![cfg(test)]\nuse std::fs;").is_empty());

        let in_macro = "
    macro_rules! m {
      ($x:ident) => {
        use crate::$x;
        use $crate::foo::bar;
        use crate::{a, $x, b};
        $crate::baz::qux();
      };
    }";
        assert_eq!(production(in_macro), ["crate::a", "crate::b"]);
    }

    #[test]
    fn hash_bang_without_bracket_and_multibyte_utf8_do_not_break_scanning() {
        let source = r###"#!/usr/bin/env rust-script
// café 🦀
/* 日本語 /* 🦀 */ */
fn café() {
    let s = "café \"🦀\"";
    let r = r#"日本語 "🦀""#;
    let c1 = 'é';
    let c2 = '🦀';
    let c3 = '\u{1f980}';
    let _ = (s, r, c1, c2, c3);
}
macro_rules! m {
    () => { #[allow(unused)] #!not_an_attr };
}
fn after() { std::io::stdin(); }
"###;
        assert!(hash(source, "café").is_some());
        assert!(hash(source, "after").is_some());
        assert_eq!(
            paths(&production_tokens(source).unwrap()),
            ["std::io::stdin"]
        );
        assert!(tokenize("#!").is_ok());
        assert!(symbols_in(&tokenize("#!").unwrap()).is_empty());
    }
}
