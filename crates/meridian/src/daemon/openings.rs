//! Where a thread can be given something: whether that joins what it does or starts it, and which process takes it.
//!
//! **What a thread is given follows from its opening** (`Daemon::next_step`), and nobody looks for that at its assignment
//! or its process again. One that has none is given nothing.

use super::state::State;

pub struct Opening {
    pub kind: OpeningKind,
    /// The process that takes it, by its thread and number.
    pub process: (String, u32),
    pub taker: Taker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taker {
    /// It is sent a message.
    Spawn,
    /// Its client is made an offer, which answers this word of it.
    Chat { word: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpeningKind {
    /// It works on something, or is about to. What it is given joins that.
    Busy,
    /// It has had nothing to do since then. What it is given starts it.
    Idle { since_ms: u64 },
    /// The person's own prompt takes it along.
    Prompt,
}

impl Opening {
    /// Of a spawn, while its assignment is open and its CLI is there.
    pub fn of_spawn(state: &State) -> Option<Self> {
        let process = &state.process;
        let is_there =
            process.ended.is_none() && process.exit.is_none() && !state.is_closing(process);
        is_there.then(|| Self {
            kind: match state.idle_since() {
                Some(since_ms) => OpeningKind::Idle { since_ms },
                None => OpeningKind::Busy,
            },
            process: (state.handle.clone(), process.proc_num),
            taker: Taker::Spawn,
        })
    }
}
