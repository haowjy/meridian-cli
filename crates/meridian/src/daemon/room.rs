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
                let whole = whole.display();
                return format!("{kept}\n\n[Cut here. All {length} bytes are in {whole}]");
            }
            self.0 -= size;
        }
        text.to_owned()
    }

    pub fn fit_value(&mut self, value: &mut Value, whole: &Path) {
        match value {
            Value::String(text) => *text = self.fit(text, whole),
            Value::Array(items) => items.iter_mut().for_each(|it| self.fit_value(it, whole)),
            Value::Object(fields) => fields.values_mut().for_each(|it| self.fit_value(it, whole)),
            _ => {}
        }
    }
}
