//! What a CLI and its adapter may do next, for the generated conversations of `core_trace.rs` and of
//! `crates/meridian`'s `state_trace.rs`. It knows only what the core asked of it, as an adapter does.

use meridian_engine::core::Action;
use meridian_engine::events::HarnessEvent as Event;
use proptest::prelude::*;
use std::collections::BTreeSet;

/// One that makes no sense at that moment does nothing.
#[derive(Debug, Clone)]
pub enum Move {
    /// A turn takes up the message it was given.
    Carry,
    /// A turn starts by itself.
    Begin,
    Refuse,
    Fail,
    Lose,
    Complete,
    Cancel,
    Break,
    Say {
        reasoning: bool,
    },
    UseTool,
    Ask,
    /// The oldest question is withdrawn.
    Withdraw,
    Work(bool),
    Mumble,
    Exit,
}

/// What happens at one moment, usually one thing.
pub fn moment() -> impl Strategy<Value = Vec<Move>> {
    let one = prop_oneof![
        12 => Just(Move::Carry),
        4 => Just(Move::Begin),
        4 => Just(Move::Refuse),
        1 => Just(Move::Fail),
        1 => Just(Move::Lose),
        4 => Just(Move::Complete),
        3 => Just(Move::Cancel),
        2 => Just(Move::Break),
        5 => any::<bool>().prop_map(|reasoning| Move::Say { reasoning }),
        2 => Just(Move::UseTool),
        4 => Just(Move::Ask),
        3 => Just(Move::Withdraw),
        3 => any::<bool>().prop_map(Move::Work),
        1 => Just(Move::Mumble),
        1 => Just(Move::Exit),
    ];
    prop_oneof![
        5 => one.clone().prop_map(|it| vec![it]),
        1 => prop::collection::vec(one, 2..4),
    ]
}

#[derive(Debug, Default)]
pub struct Cli {
    /// Codex's adapter closes a turn's questions with it. Claude's waits to be told.
    questions_end_with_turn: bool,
    pub exited: bool,
    given: Option<String>,
    in_turn: bool,
    working: bool,
    asking: BTreeSet<String>,
    said: u32,
}

impl Cli {
    pub fn new(questions_end_with_turn: bool) -> Self {
        Self {
            questions_end_with_turn,
            ..Self::default()
        }
    }

    /// Carry out what the core decided.
    pub fn receive(&mut self, action: &Action) -> Option<Event> {
        match action {
            Action::Send { id, .. } => {
                assert!(self.given.is_none(), "it still holds {:?}", self.given);
                self.given = Some(id.clone());
                None
            }
            Action::Answer { id, allow, .. } => {
                assert!(self.asking.remove(id), "{id} is not open");
                let decision = if *allow { "allow" } else { "deny" }.into();
                let id = id.clone();
                Some(Event::PermissionClosed { id, decision })
            }
            Action::Stop | Action::CloseStdin => None,
        }
    }

    pub fn act(&mut self, moves: &[Move]) -> Vec<Event> {
        let mut events = Vec::new();
        for it in moves {
            self.make(it, &mut events);
        }
        events
    }

    fn make(&mut self, it: &Move, out: &mut Vec<Event>) {
        if self.exited {
            return;
        }
        match it {
            Move::Carry => {
                let Some(id) = self.given.take() else { return };
                let message_ids = vec![id];
                out.push(match std::mem::replace(&mut self.in_turn, true) {
                    true => Event::TurnJoined { message_ids },
                    false => Event::TurnStarted { message_ids },
                });
            }
            Move::Begin if !self.in_turn => {
                self.in_turn = true;
                let message_ids = Vec::new();
                out.push(Event::TurnStarted { message_ids });
            }
            Move::Refuse => out.extend(self.given.take().map(|id| Event::MessageRefused { id })),
            Move::Fail => out.extend(self.given.take().map(|id| {
                let reason = "dropped".into();
                Event::MessageFailed { id, reason }
            })),
            Move::Lose => out.extend(self.given.take().map(|id| Event::MessageUnknown { id })),
            Move::Complete | Move::Cancel | Move::Break if self.in_turn => {
                self.in_turn = false;
                while self.questions_end_with_turn && !self.asking.is_empty() {
                    self.withdraw(out);
                }
                let text = "the adapter's".into();
                out.push(match it {
                    Move::Complete => Event::TurnCompleted { text },
                    Move::Cancel => Event::TurnCancelled {
                        stop_id: None,
                        text,
                    },
                    _ => Event::TurnError {
                        reason: "api_error".into(),
                        detail: None,
                        text,
                    },
                });
            }
            Move::Say { reasoning } if self.in_turn => {
                let text = format!("[{}]", self.number());
                let reasoning = *reasoning;
                out.push(Event::Stream { text, reasoning });
            }
            Move::UseTool if self.in_turn => out.push(Event::ToolStart {
                id: format!("tool-{}", self.number()),
                name: "Bash".into(),
            }),
            Move::Ask if self.in_turn => {
                let id = format!("ask-{:03}", self.number());
                self.asking.insert(id.clone());
                out.push(Event::PermissionOpened {
                    id,
                    tool: "Bash".into(),
                    detail: "ls".into(),
                });
            }
            Move::Withdraw => self.withdraw(out),
            Move::Work(running) if *running != self.working => {
                self.working = *running;
                let running = *running;
                out.push(Event::NativeWorkChanged { running });
            }
            Move::Mumble => out.push(Event::UnknownMessage {
                kind: "new".into(),
                raw_preview: String::new(),
            }),
            Move::Exit => {
                self.exited = true;
                out.push(Event::HarnessExited {
                    code: None,
                    signal: Some(9),
                    killed: 0,
                    error: None,
                });
            }
            _ => {}
        }
    }

    fn withdraw(&mut self, out: &mut Vec<Event>) {
        out.extend(self.asking.pop_first().map(|id| {
            let decision = "withdrawn".into();
            Event::PermissionClosed { id, decision }
        }));
    }

    fn number(&mut self) -> u32 {
        self.said += 1;
        self.said
    }
}
