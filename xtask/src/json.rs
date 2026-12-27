//! JSON for the `*.spec.json` manifests: members keep their order, and numbers their text.

use std::fmt::Write;

#[derive(Clone, Debug)]
pub enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut parser = Parser { text, at: 0 };
        let value = parser.value()?;
        parser.space();
        if parser.at < text.len() {
            return Err(parser.error("text after the value"));
        }
        Ok(value)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        let Json::Object(members) = self else {
            return None;
        };
        members.iter().find(|(name, _)| name == key).map(|it| &it.1)
    }

    pub fn field(&self, key: &str) -> Result<&Json, String> {
        self.get(key).ok_or_else(|| format!("needs \"{key}\""))
    }

    pub fn text(&self, key: &str) -> Result<&str, String> {
        self.field(key)?
            .as_str()
            .ok_or_else(|| format!("\"{key}\" must be a string"))
    }

    pub fn number(&self, key: &str) -> Result<&str, String> {
        match self.field(key)? {
            Json::Number(number) => Ok(number),
            _ => Err(format!("\"{key}\" must be a number")),
        }
    }

    pub fn list(&self, key: &str) -> Result<&[Json], String> {
        match self.field(key)? {
            Json::Array(items) => Ok(items),
            _ => Err(format!("\"{key}\" must be a list")),
        }
    }

    pub fn texts(&self, key: &str) -> Result<Vec<&str>, String> {
        let texts = self.list(key)?.iter().map(Json::as_str);
        texts
            .collect::<Option<_>>()
            .ok_or_else(|| format!("\"{key}\" must hold strings"))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(text) => Some(text),
            _ => None,
        }
    }

    /// Replaces a member where it is, or adds it last.
    pub fn set(&mut self, key: &str, value: Json) {
        if let Json::Object(members) = self {
            set(members, key.to_owned(), value);
        }
    }

    /// Indented by two spaces.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, "\n");
        out
    }

    fn write(&self, out: &mut String, newline: &str) {
        let inside = format!("{newline}  ");
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Number(number) => out.push_str(number),
            Json::String(text) => out.push_str(&quote(text)),
            Json::Array(items) if items.is_empty() => out.push_str("[]"),
            Json::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    out.push(if i == 0 { '[' } else { ',' });
                    out.push_str(&inside);
                    item.write(out, &inside);
                }
                out.push_str(newline);
                out.push(']');
            }
            Json::Object(members) if members.is_empty() => out.push_str("{}"),
            Json::Object(members) => {
                for (i, (key, value)) in members.iter().enumerate() {
                    out.push(if i == 0 { '{' } else { ',' });
                    out.push_str(&inside);
                    out.push_str(&quote(key));
                    out.push_str(": ");
                    value.write(out, &inside);
                }
                out.push_str(newline);
                out.push('}');
            }
        }
    }
}

fn set(members: &mut Vec<(String, Json)>, key: String, value: Json) {
    match members.iter_mut().find(|(name, _)| *name == key) {
        Some(member) => member.1 = value,
        None => members.push((key, value)),
    }
}

/// A JSON string literal, escaped as `JSON.stringify` does it.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for char in text.chars() {
        match char {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\0'..' ' => write!(out, "\\u{:04x}", char as u32).expect("a String takes all"),
            _ => out.push(char),
        }
    }
    out.push('"');
    out
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn error(&self, problem: &str) -> String {
        let line = self.text[..self.at].matches('\n').count() + 1;
        format!("line {line}: not JSON: {problem}")
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    /// Takes `token`, after any space, if it is next.
    fn take(&mut self, token: &str) -> bool {
        self.space();
        let is_next = self.text[self.at..].starts_with(token);
        if is_next {
            self.at += token.len();
        }
        is_next
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.take("{") {
            let mut members = Vec::new();
            if self.take("}") {
                return Ok(Json::Object(members));
            }
            loop {
                self.space();
                let key = self.string()?;
                if !self.take(":") {
                    return Err(self.error("expected `:`"));
                }
                set(&mut members, key, self.value()?);
                if self.take("}") {
                    return Ok(Json::Object(members));
                }
                if !self.take(",") {
                    return Err(self.error("expected `,` or `}`"));
                }
            }
        }
        if self.take("[") {
            let mut items = Vec::new();
            if self.take("]") {
                return Ok(Json::Array(items));
            }
            loop {
                items.push(self.value()?);
                if self.take("]") {
                    return Ok(Json::Array(items));
                }
                if !self.take(",") {
                    return Err(self.error("expected `,` or `]`"));
                }
            }
        }
        for (word, value) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
        ] {
            if self.take(word) {
                return Ok(value);
            }
        }
        if self.peek() == Some(b'"') {
            return Ok(Json::String(self.string()?));
        }
        self.number()
    }

    fn digits(&mut self) -> Result<(), String> {
        let start = self.at;
        while self.peek().is_some_and(|it| it.is_ascii_digit()) {
            self.at += 1;
        }
        if self.at == start {
            return Err(self.error("expected a value"));
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            self.digits()?;
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            self.digits()?;
        }
        Ok(Json::Number(self.text[start..self.at].to_owned()))
    }

    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(self.error("expected a string"));
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            let Some(char) = self.text[self.at..].chars().next() else {
                return Err(self.error("a string that doesn't end"));
            };
            match char {
                '\0'..' ' => return Err(self.error("a control character in a string")),
                '"' => {
                    self.at += 1;
                    return Ok(out);
                }
                '\\' => out.push(self.escape()?),
                _ => {
                    self.at += char.len_utf8();
                    out.push(char);
                }
            }
        }
    }

    fn escape(&mut self) -> Result<char, String> {
        let escaped = self.text.as_bytes().get(self.at + 1).copied();
        let char = match escaped {
            Some(char @ (b'"' | b'\\' | b'/')) => char as char,
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                let mut units = vec![self.unit()?];
                if (0xd800..0xdc00).contains(&units[0]) {
                    units.push(self.unit()?);
                }
                return String::from_utf16(&units)
                    .ok()
                    .and_then(|it| it.chars().next())
                    .ok_or_else(|| self.error("half a surrogate pair"));
            }
            _ => return Err(self.error("an unknown escape")),
        };
        self.at += 2;
        Ok(char)
    }

    /// One `\uXXXX`.
    fn unit(&mut self) -> Result<u16, String> {
        let digits = self.text[self.at..]
            .strip_prefix("\\u")
            .and_then(|rest| rest.get(..4))
            .filter(|it| it.bytes().all(|digit| digit.is_ascii_hexdigit()));
        let Some(digits) = digits else {
            return Err(self.error("expected `\\u` and four digits"));
        };
        let unit = u16::from_str_radix(digits, 16).map_err(|_| self.error("not a number"))?;
        self.at += 6;
        Ok(unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_order_numbers_escapes_and_surrogates() {
        let input = r#"{
  "z": null,
  "a": true,
  "b": false,
  "num": -1.25e+10,
  "empty": [],
  "obj": {},
  "text": "line1\n\t\"\\\/\b\f\r\u0001café\uD83D\uDE00",
  "list": [
    0,
    "ok"
  ]
}"#;
        let parsed = Json::parse(input).unwrap();
        assert_eq!(parsed.number("num").unwrap(), "-1.25e+10");
        assert_eq!(
            parsed.text("text").unwrap(),
            "line1\n\t\"\\/\u{8}\u{c}\r\u{1}café😀"
        );
        let formatted = parsed.pretty();
        let reparsed = Json::parse(&formatted).unwrap();
        assert_eq!(reparsed.pretty(), formatted);
    }

    #[test]
    fn set_updates_in_place_or_appends() {
        let mut value = Json::parse(r#"{"a": 1, "b": 2}"#).unwrap();
        value.set("a", Json::Number("10".to_owned()));
        value.set("c", Json::Bool(true));
        assert_eq!(
            value.pretty(),
            "{\n  \"a\": 10,\n  \"b\": 2,\n  \"c\": true\n}"
        );
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        for bad in [
            "",
            "{",
            "[1,]",
            r#"{"a": 1,}"#,
            r#"{"a" 1}"#,
            "01",
            "-",
            "1.",
            "1e+",
            "truefalse",
            "1 2",
            r#""unclosed"#,
            "\"raw\nnewline\"",
            r#""\q""#,
            r#""\u123""#,
            r#""\uD83D""#,
            r#""\uD83D\u0041""#,
            r#""\uDC00""#,
            "\"\\uéé\"",
        ] {
            assert!(Json::parse(bad).is_err(), "expected error for {bad:?}");
        }
    }
}
