//! A file of JSON lines that another program is still writing.

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};

pub(crate) type Fields = Map<String, Value>;

/// Every line that was there when this began, with the place where it starts. The last may still be in the writing: then it doesn't end
/// with a line break.
pub(crate) fn each_line(
    file: &File,
    mut take: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let length = file.metadata()?.len();
    let mut lines = BufReader::with_capacity(1 << 18, file).take(length);
    let mut line = Vec::new();
    let mut at = 0;
    loop {
        line.clear();
        let read = lines.read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        take(at, &line)?;
        at += read as u64;
    }
}

/// Of every whole line that is a JSON object, the fields that are wanted. `wants` is also given those that were read before, as most CLIs
/// write first what kind of line it is: what isn't needed is passed over without a copy. Returns whether any complete non-blank line
/// couldn't be read as a JSON object.
pub(crate) fn each_object(
    file: &File,
    wants: impl Fn(&str, &Fields) -> bool,
    mut take: impl FnMut(Fields),
) -> io::Result<bool> {
    let mut incomplete = false;
    each_line(file, |_, line| {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            return Ok(());
        }
        match object(line, &wants) {
            Some(fields) => take(fields),
            None => incomplete = true,
        }
        Ok(())
    })?;
    Ok(incomplete)
}

/// The first non-blank JSON objects of a file, for telling which CLI wrote it (`--file`). It is read from its beginning again afterwards.
pub fn head(mut file: &File) -> io::Result<Vec<Fields>> {
    const LONGEST: u64 = 1 << 20;
    const OBJECTS: usize = 20;
    let mut lines = BufReader::new(file).take(LONGEST);
    let mut found = Vec::new();
    let mut line = Vec::new();
    while found.len() < OBJECTS {
        line.clear();
        if lines.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        found.extend(object(&line, &|_, _| true));
    }
    file.rewind()?;
    Ok(found)
}

pub(crate) fn object(line: &[u8], wants: &dyn Fn(&str, &Fields) -> bool) -> Option<Fields> {
    let read = |line: &[u8]| {
        let mut json = serde_json::Deserializer::from_slice(line);
        let fields = Wanted(wants).deserialize(&mut json).ok()?;
        json.end().ok().map(|()| fields)
    };
    read(line).or_else(|| read(&mended(line)?))
}

/// The line without what makes `serde_json` refuse it and no other program: bytes that aren't UTF-8, and halves of a character, which
/// JavaScript writes where it cut a text.
fn mended(line: &[u8]) -> Option<Vec<u8>> {
    let text: Cow<str> = match std::str::from_utf8(line) {
        Ok(text) => text.into(),
        Err(_) => line.utf8_chunks().map(|it| it.valid()).collect(),
    };
    let mut mended = String::with_capacity(text.len());
    let mut rest = &*text;
    let mut is_changed = matches!(text, Cow::Owned(_));
    while let Some(at) = rest.find('\\') {
        let (before, escape) = rest.split_at(at);
        mended += before;
        let unit = |text: &str| {
            let digits = text.strip_prefix("\\u")?.get(..4)?;
            u16::from_str_radix(digits, 16).ok()
        };
        let length = match unit(escape) {
            Some(0xd800..=0xdbff) => match escape.get(6..).and_then(unit) {
                Some(0xdc00..=0xdfff) => 12,
                _ => 0,
            },
            Some(0xdc00..=0xdfff) => 0,
            Some(_) => 6,
            // With what it escapes, which may be another one.
            None => 1 + escape[1..].chars().next().map_or(0, char::len_utf8),
        };
        is_changed |= length == 0;
        mended += match length {
            0 => "\\ufffd",
            _ => &escape[..length],
        };
        rest = &escape[if length == 0 { 6 } else { length }..];
    }
    mended += rest;
    is_changed.then(|| mended.into_bytes())
}

struct Wanted<'a>(&'a dyn Fn(&str, &Fields) -> bool);

impl<'de> DeserializeSeed<'de> for Wanted<'_> {
    type Value = Fields;

    fn deserialize<D: Deserializer<'de>>(self, json: D) -> Result<Fields, D::Error> {
        json.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Wanted<'_> {
    type Value = Fields;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Fields::new();
        while let Some(name) = map.next_key::<Cow<str>>()? {
            match (self.0)(&name, &fields) {
                true => drop(fields.insert(name.into_owned(), map.next_value()?)),
                false => drop(map.next_value::<IgnoredAny>()?),
            }
        }
        Ok(fields)
    }
}
