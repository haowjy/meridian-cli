//! Keeps a reply within the longest line the wire carries, whatever an agent wrote.

use super::state::{Debt, ProcessState};
use crate::limits::Caller;
use serde_json::Value;
use std::path::Path;

/// How a reader comes to what a reply leaves out. All of it is in files below `state/`, which is closed to a limited agent and to
/// whoever reads on another machine.
#[derive(Debug, Clone)]
pub enum Rest {
    InFiles,
    /// This command shows more.
    By(String),
    /// This is all that the reader can have, so nothing is left out for being short.
    Nowhere,
}

impl Rest {
    /// Who asks for it, perhaps by just that command.
    pub fn of(caller: &Caller) -> Self {
        match caller.is_limited() || caller.machine.is_some() {
            true => Self::Nowhere,
            false => Self::InFiles,
        }
    }

    /// An agent that is told something by itself, about this assignment.
    pub fn told(agent: &ProcessState, about: &Debt) -> Self {
        match agent.limits().is_some_and(|it| it.sandbox().is_limited()) {
            true => Self::By(about.show_command()),
            false => Self::InFiles,
        }
    }
}

/// What is left for the texts of one reply, counted as the JSON they become.
pub struct Room {
    size: usize,
    left: usize,
    rest: Rest,
}

impl Room {
    /// For everything in a thread's state that an agent or a sender wrote.
    pub const REPLY: usize = 1 << 20;
    /// For one line of a log.
    pub const LINE: usize = 2 << 20;
    /// For what an agent is told of its own cut-off execution.
    pub const NOTICE: usize = 64 << 10;

    pub fn new(bytes: usize, rest: Rest) -> Self {
        Self {
            size: bytes,
            left: bytes,
            rest,
        }
    }

    pub fn rest(&self) -> &Rest {
        &self.rest
    }

    /// The text, or as much of it as there is room for and then where all of it is: in this file.
    pub fn fit(&mut self, text: &str, whole: &Path) -> String {
        for (at, character) in text.char_indices() {
            let size = match character {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                other => other.len_utf8(),
            };
            if size > self.left {
                self.left = 0;
                let (kept, length) = (&text[..at], text.len());
                return format!("{kept}\n\n{}", self.note(length, whole));
            }
            self.left -= size;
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
                if length > self.left {
                    *value = self.note(length, whole).into();
                } else {
                    self.left -= length;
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

    fn note(&self, length: usize, whole: &Path) -> String {
        match &self.rest {
            Rest::InFiles => {
                let whole = whole.display();
                format!("[Cut here. All {length} bytes are in {whole}]")
            }
            // Its own answer has no more room than a reply.
            Rest::By(command) if self.size < Self::REPLY => {
                format!("[Cut here, of {length} bytes. To read on: {command}]")
            }
            Rest::By(_) | Rest::Nowhere => format!(
                "[Cut here, of {length} bytes. The rest is in a file that this session can't read]"
            ),
        }
    }
}
