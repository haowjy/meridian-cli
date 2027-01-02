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
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
pub use text::{preview, squeezed};

/// How one CLI keeps its conversations.
pub struct Conversations {
    pub kept: Kept,
    /// Whether this CLI could have given a conversation this ID.
    pub gives: fn(&str) -> bool,
    /// A message for a person to read, without the markup that the CLI puts around some.
    pub readable: fn(&str) -> String,
}

pub enum Kept {
    /// Each in a file of JSON lines.
    InFiles {
        /// Every one in a store.
        files: fn(&Path) -> io::Result<Vec<PathBuf>>,
        /// **Which conversation a file is of, by its path.** Absent where that isn't one that the CLI gives. Nothing else says it: neither who
        /// resumes nor who reads looks for a name of its own making.
        id_of: fn(&Path) -> Option<String>,
        /// Whether one of its files can have this line at its beginning, and no other CLI's.
        begins_with: fn(&Map<String, Value>) -> bool,
        read: fn(File, &mut Builder) -> io::Result<()>,
    },
    /// All in one database, which is the store itself.
    InDatabase {
        has: fn(&dyn Database, &str) -> io::Result<bool>,
        /// The ID of every one, with something that is another as soon as the conversation has changed.
        all: fn(&dyn Database) -> io::Result<HashMap<String, String>>,
        read: fn(&dyn Database, &str, &mut Builder) -> io::Result<()>,
    },
}

impl Conversations {
    /// The files with this conversation in a store: more than one where a person copied it. None of a CLI that has a database.
    pub fn files_of(&self, store: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
        let Kept::InFiles { files, id_of, .. } = &self.kept else {
            return Ok(Vec::new());
        };
        let mut files = files(store)?;
        files.retain(|it| id_of(it).as_deref() == Some(id));
        Ok(files)
    }
}

/// What a single-pass read learned about the conversation itself.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The conversation's own ID, as the file's identifying record states it.
    pub id: Option<String>,
    /// Whether any part of the conversation couldn't be read (corrupt JSON, unusable entry, missing parent).
    pub incomplete: bool,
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
        tool: ToolCall,
    },
    Result {
        /// Of the call. Without one it is of the oldest that waits.
        id: Option<String>,
        text: String,
        /// Whether the CLI itself marked this call as failed.
        failed: bool,
    },
    /// Neither side said it: something that happened to the conversation.
    Note(String),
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
    Call(ToolCall),
    /// The result of a call that isn't in this turn.
    Output,
    Note(String),
}

/// Turns count from 0 through the whole conversation, their items from 1.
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
        content: Content,
    },
    /// Of an item that was told before.
    Result {
        turn: usize,
        item: usize,
        text: String,
        failed: bool,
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
    setup_turn: usize,
    setup: Option<String>,
    /// What belongs to the setup turn beside its text, as nobody had said anything yet.
    before_the_first: Vec<Content>,
    turn: Option<Turn>,
    /// The last that was said is the assistant's text, so it may have been done.
    has_replied: bool,
    summary: Summary,
}

impl<'a> Builder<'a> {
    pub fn new(tell: &'a mut dyn FnMut(Step)) -> Self {
        let mut new = Self {
            tell,
            turns: 0,
            segment: 0,
            setup_turn: 0,
            setup: None,
            before_the_first: Vec::new(),
            turn: None,
            has_replied: false,
            summary: Summary::default(),
        };
        new.setup_turn = new.begin(Role::Setup);
        new
    }

    /// Everything was read.
    pub fn finish(mut self) -> Summary {
        self.settle();
        self.summary
    }

    /// A compaction: what follows is a new segment, and this is its summary, if it is known already.
    pub(crate) fn compact(&mut self, summary: Option<String>) {
        self.settle();
        self.segment += 1;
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

    /// The ID that the conversation itself states, recorded once from its identifying record.
    pub(crate) fn set_id(&mut self, id: &str) {
        if self.summary.id.is_none() && !id.is_empty() {
            self.summary.id = Some(id.to_owned());
        }
    }

    /// A part of the conversation couldn't be read.
    pub(crate) fn mark_incomplete(&mut self) {
        self.summary.incomplete = true;
    }

    pub(crate) fn say(&mut self, message: Message) {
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
                    true => self.before_the_first.push(note),
                    false => drop(self.add(note)),
                };
            }
            Message::Said {
                by: by @ Speaker::Injected,
                text,
            } if is_first => {
                let (by, text) = (*by, text.clone());
                let said = Content::Said { by, text };
                return self.before_the_first.push(said);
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
            Message::Call { id, tool } => {
                let item = self.add(Content::Call(tool));
                if let Some(turn) = &mut self.turn {
                    turn.waiting.push((id, item));
                }
            }
            Message::Result { id, text, failed } => self.answer(id.as_deref(), text, failed),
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
            content,
        });
        item
    }

    /// One with an ID that no call has stays by itself: under another call it would be a wrong answer.
    fn answer(&mut self, id: Option<&str>, text: String, failed: bool) {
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
            text,
            failed,
        });
    }

    /// The segment is over, so what its setup says is known for good.
    fn settle(&mut self) {
        let setup = self.setup.take();
        let setup = setup.map(|it| it.trim().to_owned());
        let setup = setup.filter(|it| !it.is_empty());
        let setup = setup.map(Content::Setup);
        let items = setup.into_iter().chain(self.before_the_first.drain(..));
        for (at, content) in items.enumerate() {
            (self.tell)(Step::Item {
                turn: self.setup_turn,
                item: at + 1,
                content,
            });
        }
    }
}

pub(crate) fn is_uuid(id: &str) -> bool {
    let mut parts = id.split('-');
    let is_hex = |it: &str| it.bytes().all(|it| it.is_ascii_hexdigit());
    let has_all = [8, 4, 4, 4, 12].iter().all(|length| {
        parts
            .next()
            .is_some_and(|it| it.len() == *length && is_hex(it))
    });
    has_all && parts.next().is_none()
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

/// The name of a file of JSON lines.
pub(crate) fn stem_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    name.strip_suffix(".jsonl").map(str::to_owned)
}
