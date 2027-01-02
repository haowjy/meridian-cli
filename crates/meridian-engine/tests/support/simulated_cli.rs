//! What a CLI and its adapter may do next, for the generated conversations of `core_trace.rs` and of
//! `crates/meridian`'s `state_trace.rs`. It knows only what the core asked of it, as an adapter does.

use meridian_engine::core::Action;
use meridian_engine::events::HarnessEvent as Event;
use proptest::prelude::*;
use std::collections::BTreeSet;

/// One that makes no sense at that moment does nothing.
#[derive(Debug, Clone)]
pub enum Move {
    /// An execution takes up the message it was given.
    Carry,
    /// An execution starts by itself.
    Begin,
    /// It has written down all that its execution carries.
    Save,
    Refuse,
    /// Where it holds none, the next that waits.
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
        8 => Just(Move::Save),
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
    /// Codex's adapter closes an execution's questions with it. Claude's waits to be told.
    questions_end_with_execution: bool,
    pub exited: bool,
    given: Option<String>,
    refuses_next: bool,
    in_execution: bool,
    unsaved: Vec<String>,
    working: bool,
    asking: BTreeSet<String>,
    said: u32,
}

impl Cli {
    pub fn new(questions_end_with_execution: bool) -> Self {
        Self {
            questions_end_with_execution,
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
                Some(Event::PermissionClosed {
                    id,
                    decision,
                    tool_id: None,
                })
            }
            Action::Prepare { id } if std::mem::take(&mut self.refuses_next) => {
                let (id, reason) = (id.clone(), "no such model".into());
                Some(Event::MessageFailed { id, reason })
            }
            Action::Prepare { .. } | Action::Interrupt | Action::CloseStdin => None,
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
                self.unsaved.push(id.clone());
                let message_ids = vec![id];
                out.push(match std::mem::replace(&mut self.in_execution, true) {
                    true => Event::ExecutionJoined { message_ids },
                    false => Event::ExecutionStarted { message_ids },
                });
            }
            Move::Begin if !self.in_execution => {
                self.in_execution = true;
                let message_ids = Vec::new();
                out.push(Event::ExecutionStarted { message_ids });
            }
            Move::Save if !self.unsaved.is_empty() => {
                let ids = std::mem::take(&mut self.unsaved);
                out.push(Event::MessageSaved { ids });
            }
            Move::Refuse => out.extend(self.given.take().map(|id| Event::MessageRefused { id })),
            Move::Fail => match self.given.take() {
                Some(id) => {
                    let reason = "dropped".into();
                    out.push(Event::MessageFailed { id, reason });
                }
                None => self.refuses_next = true,
            },
            Move::Lose => out.extend(self.given.take().map(|id| Event::MessageUnknown { id })),
            Move::Complete | Move::Cancel | Move::Break if self.in_execution => {
                self.in_execution = false;
                self.unsaved.clear();
                while self.questions_end_with_execution && !self.asking.is_empty() {
                    self.withdraw(out);
                }
                let text = "the adapter's".into();
                out.push(match it {
                    Move::Complete => Event::ExecutionCompleted { text },
                    Move::Cancel => Event::ExecutionCancelled {
                        interrupt_id: None,
                        text,
                    },
                    _ => Event::ExecutionError {
                        reason: "api_error".into(),
                        detail: None,
                        text,
                    },
                });
            }
            Move::Say { reasoning } if self.in_execution => {
                let text = format!("[{}]", self.number());
                let reasoning = *reasoning;
                out.push(Event::Stream { text, reasoning });
            }
            Move::UseTool if self.in_execution => out.push(Event::ToolStart {
                id: format!("tool-{}", self.number()),
                name: "Bash".into(),
                subagent: None,
                input: None,
            }),
            Move::Ask if self.in_execution => {
                let id = format!("ask-{:03}", self.number());
                self.asking.insert(id.clone());
                out.push(Event::PermissionOpened {
                    id,
                    tool: "Bash".into(),
                    detail: "ls".into(),
                    summary: Some("ls".into()),
                });
            }
            Move::Withdraw => self.withdraw(out),
            Move::Work(running) if *running != self.working => {
                self.working = *running;
                let running = *running;
                out.push(Event::BackgroundChanged { running });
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
            Event::PermissionClosed {
                id,
                decision,
                tool_id: None,
            }
        }));
    }

    fn number(&mut self) -> u32 {
        self.said += 1;
        self.said
    }
}
