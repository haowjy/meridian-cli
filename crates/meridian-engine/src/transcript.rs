//! What a saved conversation says, as numbered turns and items. Each CLI's `transcript.rs` reads its own format into
//! [`Message`]s, and [`Builder`] alone numbers them.
//!
//! **A number, once told, is cited**: in people's notes, by scripts, and by Python Meridian, which numbers the same. What a CLI's
//! reader passes on, and in which turn it falls, stays as it is.
//!
//! A conversation can be larger than memory should hold, so [`Builder`] passes each [`Step`] on as it is read and keeps none. The number
//! of the last turn is only known at the end.

pub(crate) mod lines;
pub(crate) mod text;

pub use lines::head;
use serde_json::{Map, Value};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
pub use text::{is_space, preview, squeezed, strip};

/// How one CLI keeps its conversations.
pub struct Conversations {
    pub kept: Kept,
    /// A message for a person to read, without the markup that the CLI puts around some.
    pub readable: fn(&str) -> String,
}

pub enum Kept {
    /// Each in a file of JSON lines.
    InFiles {
        /// Those with this ID in a store: more than one where a person copied it.
        find: fn(&Path, &str) -> io::Result<Vec<PathBuf>>,
        /// Every one's ID in a store, by the names of its files alone.
        all: fn(&Path) -> io::Result<Vec<String>>,
        /// Whether one of its files can have this line at its beginning, and no other CLI's.
        begins_with: fn(&Map<String, Value>) -> bool,
        /// The conversation's ID by the file's path. Absent where the name isn't one that the CLI gives.
        id_of: fn(&Path) -> Option<String>,
        read: fn(File, &mut Builder) -> io::Result<()>,
    },
    /// All in one database, which is the store itself.
    InDatabase {
        has: fn(&dyn Database, &str) -> io::Result<bool>,
        all: fn(&dyn Database) -> io::Result<Vec<String>>,
        read: fn(&dyn Database, &str, &mut Builder) -> io::Result<()>,
    },
}

/// A CLI's SQLite database, which the host opens: this crate stays without SQLite. It has to be read-only and in one transaction, since the
/// CLI writes to it meanwhile.
pub trait Database {
    /// Every row's columns, all of them text.
    fn rows(
        &self,
        query: &str,
        values: &[&str],
        row: &mut dyn FnMut(&[Option<&str>]),
    ) -> io::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// What a person typed, or the prompt of a spawn.
    User,
    /// In the user's place, by a hook, a scheduler, another agent or Meridian.
    Injected,
    Assistant,
    /// Instructions. They count among the messages, and aren't shown.
    Unseen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// In lower case, and the same for every CLI where it is the same tool: `bash`, `read`, `edit`.
    pub name: String,
    /// What the call is about, such as its command or its path. All of its arguments where nothing says.
    pub body: String,
    /// All of its arguments.
    pub input: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Said {
        by: Speaker,
        text: String,
    },
    Call {
        id: Option<String>,
        /// `[tool: Bash ls]`, with the CLI's own name for the tool.
        marker: String,
        tool: ToolCall,
    },
    Result {
        /// Of the call. Without one it is of the oldest that waits.
        id: Option<String>,
        text: String,
    },
    /// Neither side said it: something that happened to the conversation.
    Note(String),
}

impl Message {
    pub(crate) fn call(id: Option<String>, name: &str, about: &str, tool: ToolCall) -> Self {
        let name = Some(strip(name)).filter(|it| !it.is_empty());
        let name = name.unwrap_or("tool");
        let marker = match about.is_empty() {
            true => format!("[tool: {name}]"),
            false => format!("[tool: {name} {}]", preview(about, 120)),
        };
        Self::Call { id, marker, tool }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The first of each segment: the instructions, or the summary that a compaction left. It has a number even where nobody
    /// knows its text.
    Setup,
    User,
    Injected,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Setup(String),
    Said {
        by: Speaker,
        text: String,
    },
    Call {
        marker: String,
        tool: ToolCall,
    },
    /// The result of a call that isn't in this turn.
    Output,
    Note(String),
}

/// Turns count from 0 through the whole conversation, their items from 1. `message` counts the messages of the segment, from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `number` is one more than that of the turn before.
    Turn {
        number: usize,
        /// How many compactions came before it.
        segment: usize,
        role: Role,
    },
    /// In order within a turn. **Those of a segment's setup come only when the segment ends**, as its text may be known late.
    Item {
        turn: usize,
        item: usize,
        message: usize,
        content: Content,
    },
    /// Of an item that was told before.
    Result {
        turn: usize,
        item: usize,
        message: usize,
        text: String,
    },
}

struct Turn {
    number: usize,
    role: Role,
    items: usize,
    /// The calls without a result yet, the oldest first.
    waiting: Vec<(Option<String>, usize)>,
}

pub struct Builder<'a> {
    tell: &'a mut dyn FnMut(Step),
    turns: usize,
    segment: usize,
    messages: usize,
    setup_turn: usize,
    setup: Option<String>,
    /// What belongs to the setup turn beside its text, as nobody had said anything yet.
    before_the_first: Vec<(usize, Content)>,
    turn: Option<Turn>,
    /// The last that was said is the assistant's text, so it may have been done.
    has_replied: bool,
    unread: Option<String>,
    gaps: Vec<&'static str>,
}

impl<'a> Builder<'a> {
    pub fn new(tell: &'a mut dyn FnMut(Step)) -> Self {
        let mut new = Self {
            tell,
            turns: 0,
            segment: 0,
            messages: 0,
            setup_turn: 0,
            setup: None,
            before_the_first: Vec::new(),
            turn: None,
            has_replied: false,
            unread: None,
            gaps: Vec::new(),
        };
        new.setup_turn = new.begin(Role::Setup);
        new
    }

    /// Everything was read. Returns what a reader has to know of what is missing.
    pub fn finish(mut self) -> Vec<String> {
        self.settle();
        let gaps = self.gaps.iter().map(|it| format!("partial: {it}"));
        self.unread.into_iter().chain(gaps).collect()
    }

    /// A compaction: what follows is a new segment, and this is its summary, if it is known already.
    pub(crate) fn compact(&mut self, summary: Option<String>) {
        self.settle();
        self.segment += 1;
        self.messages = 0;
        self.turn = None;
        self.has_replied = false;
        self.setup = summary;
        self.setup_turn = self.begin(Role::Setup);
    }

    pub(crate) fn set_setup(&mut self, text: String) {
        self.setup = Some(text);
    }

    pub(crate) fn suggest_setup(&mut self, text: impl FnOnce() -> Option<String>) {
        if self.setup.is_none() {
            self.setup = text();
        }
    }

    /// Something of it isn't shown, and why. The last one counts.
    pub(crate) fn leave_out(&mut self, why: &str) {
        if self.unread.as_deref() != Some(why) {
            self.unread = Some(why.to_owned());
        }
    }

    /// The file itself has a gap, by a word for programs.
    pub(crate) fn miss(&mut self, what: &'static str) {
        if !self.gaps.contains(&what) {
            self.gaps.push(what);
        }
    }

    pub(crate) fn say(&mut self, message: Message) {
        self.messages += 1;
        let message = match message {
            Message::Said {
                by: Speaker::User,
                text,
            } if text::is_meridians(&text) => Message::Said {
                by: Speaker::Injected,
                text,
            },
            message => message,
        };
        let is_first = self.turn.is_none();
        let open = self.turn.as_ref().map(|it| it.role);
        let role = match &message {
            Message::Said {
                by: Speaker::Unseen,
                ..
            } => return,
            Message::Note(text) => {
                let note = Content::Note(text.clone());
                return match is_first {
                    true => self.before_the_first.push((self.messages, note)),
                    false => drop(self.add(note)),
                };
            }
            Message::Said {
                by: by @ Speaker::Injected,
                text,
            } if is_first => {
                let (by, text) = (*by, text.clone());
                let said = Content::Said { by, text };
                return self.before_the_first.push((self.messages, said));
            }
            Message::Said {
                by: Speaker::User, ..
            } => Role::User,
            Message::Said {
                by: Speaker::Injected,
                ..
            } => match open {
                Some(Role::Assistant) if self.has_replied => Role::Injected,
                Some(role) => role,
                None => unreachable!("said before the first turn"),
            },
            _ => Role::Assistant,
        };
        self.has_replied = matches!(
            message,
            Message::Said {
                by: Speaker::Assistant,
                ..
            }
        );
        if open != Some(role) {
            let number = self.begin(role);
            self.turn = Some(Turn {
                number,
                role,
                items: 0,
                waiting: Vec::new(),
            });
        }
        match message {
            Message::Said { by, text } => {
                self.add(Content::Said { by, text });
            }
            Message::Call { id, marker, tool } => {
                let item = self.add(Content::Call { marker, tool });
                if let Some(turn) = &mut self.turn {
                    turn.waiting.push((id, item));
                }
            }
            Message::Result { id, text } => self.answer(id.as_deref(), text),
            Message::Note(_) => unreachable!("it opens no turn"),
        }
    }

    fn begin(&mut self, role: Role) -> usize {
        let number = self.turns;
        self.turns += 1;
        (self.tell)(Step::Turn {
            number,
            segment: self.segment,
            role,
        });
        number
    }

    fn add(&mut self, content: Content) -> usize {
        let turn = self.turn.as_mut().expect("a turn is open");
        turn.items += 1;
        let (turn, item) = (turn.number, turn.items);
        (self.tell)(Step::Item {
            turn,
            item,
            message: self.messages,
            content,
        });
        item
    }

    /// One with an ID that no call has stays by itself: under another call it would be a wrong answer.
    fn answer(&mut self, id: Option<&str>, text: String) {
        let turn = self.turn.as_mut().expect("a turn is open");
        let number = turn.number;
        let mut waiting = turn.waiting.iter();
        let at = waiting.position(|(call, _)| id.is_none() || call.as_deref() == id);
        let item = match at {
            Some(at) => turn.waiting.remove(at).1,
            None => self.add(Content::Output),
        };
        (self.tell)(Step::Result {
            turn: number,
            item,
            message: self.messages,
            text,
        });
    }

    /// The segment is over, so what its setup says is known for good.
    fn settle(&mut self) {
        let setup = self.setup.take();
        let setup = setup.map(|it| strip(&it).to_owned());
        let setup = setup.filter(|it| !it.is_empty());
        let setup = setup.map(|it| (0, Content::Setup(it)));
        let items = setup.into_iter().chain(self.before_the_first.drain(..));
        for (at, (message, content)) in items.enumerate() {
            (self.tell)(Step::Item {
                turn: self.setup_turn,
                item: at + 1,
                message,
                content,
            });
        }
    }
}

/// Whether a file's name can be made of it. One that can't is no CLI's ID.
pub fn is_native_id(id: &str) -> bool {
    let is_fine = |it: char| it.is_ascii_alphanumeric() || matches!(it, '-' | '_' | '.');
    id.starts_with(|it: char| it.is_ascii_alphanumeric())
        && id.chars().all(is_fine)
        && !id.contains("..")
}

/// What is in each of these directories, and nothing of one that isn't there.
pub(crate) fn entries_of(directories: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for directory in directories {
        let found = match std::fs::read_dir(&directory) {
            Ok(found) => found,
            Err(error) if is_absent(&error) => continue,
            Err(error) => return Err(error),
        };
        for entry in found {
            entries.push(entry?.path());
        }
    }
    Ok(entries)
}

fn is_absent(error: &io::Error) -> bool {
    use io::ErrorKind::{NotADirectory, NotFound};
    matches!(error.kind(), NotFound | NotADirectory)
}

/// Of a file whose name is the ID.
pub(crate) fn stem_of(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    Some(stem.to_owned())
}
