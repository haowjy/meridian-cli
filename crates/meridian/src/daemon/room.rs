//! Keeps a reply within the longest line the wire carries, whatever an agent wrote.

use serde_json::Value;
use std::path::Path;

/// What is left for the texts of one reply, counted as the JSON they become.
pub struct Room(usize);

impl Room {
    /// For everything in a thread's state that an agent or a sender wrote.
    pub const REPLY: usize = 1 << 20;
    /// For one line of a log.
    pub const LINE: usize = 2 << 20;
    /// For what an agent is told of its own cut-off execution.
    pub const NOTICE: usize = 64 << 10;

    pub fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    /// The text, or as much of it as there is room for and then where all of it is.
    pub fn fit(&mut self, text: &str, whole: &Path) -> String {
        for (at, character) in text.char_indices() {
            let size = match character {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                other => other.len_utf8(),
            };
            if size > self.0 {
                self.0 = 0;
                let (kept, length) = (&text[..at], text.len());
                return format!("{kept}\n\n{}", note(length, whole));
            }
            self.0 -= size;
        }
        text.to_owned()
    }

    /// A structured value is kept or replaced as a whole: cut in its middle it would be a different one, and
    /// a note for each of its texts could be more than there is room for.
    pub fn fit_value(&mut self, value: &mut Value, whole: &Path) {
        match value {
            Value::String(text) => *text = self.fit(text, whole),
            Value::Array(_) | Value::Object(_) => {
                let length = value.to_string().len();
                if length > self.0 {
                    *value = note(length, whole).into();
                } else {
                    self.0 -= length;
                }
            }
            _ => {}
        }
    }

    /// A line of a log. The short fields come first: once a text is cut nothing more fits, and without the
    /// event's type nobody could read the line.
    pub fn fit_line(&mut self, line: &mut Value, whole: &Path) {
        let fields = line.get_mut("event").and_then(Value::as_object_mut);
        let mut fields: Vec<_> = fields.into_iter().flat_map(|it| it.values_mut()).collect();
        fields.sort_by_cached_key(|field| field.to_string().len());
        fields.into_iter().for_each(|it| self.fit_value(it, whole));
    }
}

fn note(length: usize, whole: &Path) -> String {
    let whole = whole.display();
    format!("[Cut here. All {length} bytes are in {whole}]")
}
