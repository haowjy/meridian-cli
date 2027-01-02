//! What can be found in a conversation: each item that `session log` shows, by the number that it has there.

use crate::session_log::{Readable, call, role_of};
use meridian::transcripts::Transcript;
use meridian_engine::transcript::{Content, Step, Summary, squeezed};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub turn: usize,
    pub item: usize,
    pub segment: usize,
    /// As `session log` calls it.
    pub role: String,
    /// On one line. Of a call, what it was about and then what came back.
    pub text: String,
}

/// Read a conversation, and pass on each of its items once all of it is known. They come nearly in order, and **those before never
/// change when a conversation goes on**, but for calls that wait and the setup of its last segment.
pub fn read(transcript: Transcript, tell: &mut dyn FnMut(Unit)) -> io::Result<Summary> {
    let readable = Readable(transcript.readable());
    let mut segment = 0;
    let mut waiting: Vec<Unit> = Vec::new();
    let summary = transcript.read(&mut |step| match step {
        Step::Turn { segment: of, .. } => {
            waiting.drain(..).for_each(&mut *tell);
            segment = of;
        }
        Step::Item {
            turn,
            item,
            content,
        } => {
            let unit = |text| Unit {
                turn,
                item,
                segment,
                role: role_of(&content).to_owned(),
                text,
            };
            match &content {
                Content::Call(tool) => waiting.push(unit(call(tool, None))),
                Content::Output => waiting.push(unit(String::new())),
                Content::Setup(text) | Content::Said { text, .. } | Content::Note(text) => {
                    tell(unit(squeezed(&readable.of(text))));
                }
            }
        }
        Step::Result {
            turn, item, text, ..
        } => {
            let is_it = |it: &Unit| (it.turn, it.item) == (turn, item);
            if let Some(at) = waiting.iter().position(is_it) {
                let mut unit = waiting.remove(at);
                if !unit.text.is_empty() {
                    unit.text.push(' ');
                }
                unit.text += &squeezed(&readable.of(&text));
                tell(unit);
            }
        }
    })?;
    waiting.drain(..).for_each(tell);
    Ok(summary)
}
