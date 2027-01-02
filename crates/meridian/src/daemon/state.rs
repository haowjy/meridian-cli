//! What a thread's journal adds up to, and what follows from it. No I/O: entries in, answers out, so
//! a restarted daemon that reads the same journal and log decides the same.
//!
//! **After `harness.exited` an assignment ends only with its process.** Until cleanup is done nobody can say why the
//! CLI died, and the lines just before it look like an ordinary failure.

use super::from::Chosen;
use super::held::{HeldMessage, HeldMessages};
use super::offers::{ChatOffer, Offers};
use super::permissions::shortened;
use super::receipts::Receipts;
use crate::hub::keys::Kind;
use crate::limits::{Audience, Limits, Who, is_handle};
use crate::places::Places;
use crate::transport::error;
use crate::wire::Fate;
use crate::wire::{
    Awaited, CommandKind, LeftoverProcess, Permission, RefusedBy, RefusedTool, RemoteStart,
    ShimCommand, Status, TerminalInfo, Undelivered,
};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{
    Approval, ChatClient, HarnessKind, LaunchRequest, SessionMode, capabilities,
};
use meridian_engine::core::ExecutionText;
use meridian_engine::events::HarnessEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

/// How far into a process's log something goes: past this line, which ends at this byte.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: u64,
    pub offset: u64,
    /// The last command the shim had taken by then. It takes them in order.
    pub taken: u64,
}

/// One line of the journal. All of it takes effect or none of it does. Lines are only ever added, and none is written again.
///
/// **A build reads past what a later one wrote and it doesn't know**: a field, a [`Fact`] or an event in one. Nothing of the
/// thread's state changes by that ([`State::apply`]), and the build goes on and adds its own lines below. So what may come without another
/// [`STATE_VERSION`](super::STATE_VERSION) is only what still holds when a build that ignored it has written on.
#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub ts_ms: u64,
    /// For what was learned from the log: up to where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<Position>,
    /// The client's request that this is the effect of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestRecord>,
    /// The number of the process that the facts are about, when that isn't the last one: a chat's that
    /// went on in another conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<u32>,
    pub facts: Vec<Fact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestRecord {
    pub caller: String,
    pub key: String,
    pub input_hash: String,
    /// What the client was answered.
    pub answer: Value,
}

/// How a process was started. No environment, and nothing secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    pub harness: HarnessKind,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    /// By the name that is the same in every harness.
    pub model: Option<String>,
    /// What the harness itself calls it, where that is another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_model: Option<String>,
    /// The model that was asked for. A thread that starts `--from` this one goes by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    /// The harness was asked for, and is no default or an agent's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub harness_chosen: bool,
    #[serde(flatten)]
    pub places: Places,
    /// Its profile and skills say whether it may start spawns. One without any may.
    pub limits: Limits,
    /// See [`State::native_store`]. Of the launch itself, whatever it goes on from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_store: Option<String>,
    /// The name of a file in `inputs/`, which is the hash of what it holds.
    pub system_prompt_hash: Option<String>,
    pub resume: Option<String>,
    /// Without one to resume: the native session that the thread begins as a copy of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
    pub mode: LaunchMode,
    /// Of a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalInfo>,
    /// The resolved policy, in `inputs/` as the system prompt is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_hash: Option<String>,
    /// What its agent is held to, by all that has a say in it (`daemon/policy.rs`), in `inputs/` too. Its CLI's hook reads it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_to_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// As they were asked for, without what they bring along: that may be something else the next time that Mars is asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// What it came to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// These two were asked for by hand, as `model_override` was. What they come to is worked out at each start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_override: Option<Approval>,
}

impl Recipe {
    /// For an engine to plan, less what its thread adds.
    pub fn request(&self) -> LaunchRequest {
        let mode = match (&self.resume, &self.fork) {
            (Some(native_id), _) => SessionMode::Resume(native_id.clone()),
            (None, Some(parent)) => SessionMode::Fork(parent.clone()),
            (None, None) => SessionMode::Fresh,
        };
        LaunchRequest {
            model: self.model_there().map(str::to_owned),
            cli_path: self.program.clone(),
            ..LaunchRequest::new(self.harness, mode, self.places.cwd.clone())
        }
    }

    /// What to tell the harness.
    pub fn model_there(&self) -> Option<&str> {
        self.harness_model.as_deref().or(self.model.as_deref())
    }

    /// Whether its conversation was there before it.
    fn goes_on(&self) -> bool {
        self.resume.is_some() || self.fork.is_some()
    }

    /// The name of its instructions. Having none has one too, the empty: a conversation can be known for that, and be told it.
    pub fn instructions(&self) -> &str {
        self.system_prompt_hash.as_deref().unwrap_or_default()
    }

    /// Whether it goes on with a conversation, known to go by the instructions `held`, that may not go by its own.
    pub fn may_miss_in(&self, held: Option<&str>) -> bool {
        self.goes_on() && held != Some(self.instructions())
    }

    /// For the copy of a conversation that a TUI with this recipe made. Its agent knows what `parent`'s was told, so it goes on
    /// as that would. The CLI and its screen are those of the TUI.
    pub fn of_copy(&self, parent: Self) -> Self {
        Self {
            program: self.program.clone(),
            args: self.args.clone(),
            mode: self.mode,
            terminal: self.terminal.clone(),
            native_store: self.native_store.clone(),
            fork: None,
            ..parent
        }
    }

    /// Everything else is left to the harness.
    pub fn new(harness: HarnessKind, mode: LaunchMode, places: Places, limits: Limits) -> Self {
        Self {
            harness,
            program: None,
            args: Vec::new(),
            model: None,
            harness_model: None,
            model_override: None,
            harness_chosen: false,
            places,
            limits,
            native_store: None,
            system_prompt_hash: None,
            resume: None,
            fork: None,
            mode,
            terminal: None,
            policy_hash: None,
            held_to_hash: None,
            account: None,
            cache_ttl_seconds: None,
            agent: None,
            skills: Vec::new(),
            effort: None,
            effort_override: None,
            approval_override: None,
        }
    }
}

/// Where a process runs, and so who follows it.
#[derive(Debug, Clone)]
pub enum Runs {
    /// Its CLI was started here, by this recipe.
    Here(Box<Recipe>),
    /// Another machine runs it, and this one has asked for it.
    There(Box<Remote>),
}

/// How it stands with a process of another machine's.
#[derive(Debug, Clone)]
pub struct Remote {
    pub asked: There,
    /// What it is called there, once that machine has taken it.
    pub handle: Option<String>,
    /// What that machine said on taking it.
    pub warnings: Vec<String>,
    pub harness: Option<HarnessKind>,
    /// Somebody who waited was told that the machine can't be reached.
    pub is_told: bool,
    /// The file in `answers/` with what that machine said of it at its end.
    pub report: Option<String>,
    /// It was given up while it may have run, so that machine is still to be told to cancel it.
    pub owes_cancel: bool,
}

impl Remote {
    fn new(asked: There) -> Self {
        Self {
            harness: asked.chosen().harness,
            asked,
            handle: None,
            warnings: Vec::new(),
            is_told: false,
            report: None,
            owes_cancel: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct There {
    /// The machine's ID, as its name can change.
    pub machine: String,
    /// Random, so that with this machine's ID it means this start and no other for good.
    pub key: String,
    /// Whom it is for. That machine is told so each time.
    pub who: Who,
    /// The [`RemoteStart`], except for the prompt, which is the first message. As it was written: of one that says more than this build
    /// knows the rest counts too, so it isn't sent by this one.
    start: Value,
}

impl There {
    pub fn new(
        machine: String,
        key: String,
        who: Who,
        start: &RemoteStart,
    ) -> serde_json::Result<Self> {
        let mut start = serde_json::to_value(start)?;
        start["task"]
            .as_object_mut()
            .expect("a serialized Task is an object")
            .remove("prompt");
        Ok(Self {
            machine,
            key,
            who,
            start,
        })
    }

    /// An error when this build doesn't know all of it.
    pub fn start(&self, prompt: &str) -> serde_json::Result<RemoteStart> {
        let mut start = self.start.clone();
        if let Some(task) = start.get_mut("task").and_then(Value::as_object_mut) {
            task.insert("prompt".into(), Value::from(prompt));
        }
        serde_json::from_value(start)
    }

    pub fn chosen(&self) -> Chosen {
        let spawn = &self.start["spawn"];
        let text = |name: &str| spawn[name].as_str().map(str::to_owned);
        Chosen {
            agent: text("agent"),
            harness: HarnessKind::deserialize(&spawn["harness"]).ok(),
            model: text("model"),
            effort: text("effort"),
            approval: Approval::deserialize(&spawn["approval"]).ok(),
        }
    }
}

/// The first fact of every journal. A thread that was over when it got here, and of which no process ran by itself, has a
/// [`Fact::ProcessEnded`] in the same line: a conversation that began in another chat's TUI, or a session of Python Meridian's. Without a
/// recipe it is listed and shown, and [`State::recipe_to_go_on`] says why nothing continues it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Created {
    pub handle: String,
    pub project: String,
    pub parent: Option<String>,
    /// How many more levels of spawns fit below it, at the most and for good.
    pub remaining_depth: u32,
    /// And how much its agent may do unasked, at the most, until the person says otherwise.
    #[serde(default, skip_serializing_if = "Approval::is_open")]
    pub approval: Approval,
    /// Of one that was over when it got here: how to continue it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<Recipe>,
    /// The thread whose conversation it began as a copy of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// The threads whose work it was told of at its start. Those know nothing of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from_threads: Vec<String>,
    /// The project's ID is the one its own config gives, the same on every machine.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub project_shared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    /// This and the next five are for a thread without a recipe. Every other's says them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// See [`State::work_dir_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What Python Meridian called it. They mean this thread for good.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub old_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by: Option<CallerRecord>,
}

impl Created {
    pub fn new(handle: String, project: String, at_birth: Limits) -> Self {
        Self {
            handle,
            project,
            parent: None,
            remaining_depth: at_birth.remaining_depth,
            approval: at_birth.approval,
            recipe: None,
            forked_from: None,
            from_threads: Vec::new(),
            project_shared: false,
            project_root: None,
            task_dir: None,
            cwd: None,
            agent: None,
            harness: None,
            native_store: None,
            model: None,
            work_dir_name: None,
            description: None,
            old_ids: Vec::new(),
            asked_by: None,
        }
    }
}

/// Who asked for a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallerRecord {
    Thread {
        handle: String,
        proc_num: u32,
    },
    Remote {
        machine: String,
    },
    /// It had no token: a person, or an agent that lost its own.
    Local {
        program: Option<String>,
    },
}

impl Idle {
    pub fn new(since_ms: u64, ttl_seconds: Option<u64>, context_tokens: Option<u64>) -> Self {
        Self {
            idle_since_ms: since_ms,
            cache_deadline_ms: ttl_seconds.map(|it| since_ms + it * 1000),
            provider_ttl_seconds: ttl_seconds,
            context_tokens,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub op: String,
    /// The thread it was asked of.
    pub target: Option<String>,
    pub reason: String,
    /// How often in a row, so far.
    pub count: u64,
}

/// Since when a thread has had nothing to do, and until when its provider keeps its prompt cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Idle {
    pub idle_since_ms: u64,
    /// Absent where nothing but the configuration or an estimate says how long that is.
    pub cache_deadline_ms: Option<u64>,
    pub provider_ttl_seconds: Option<u64>,
    /// How long the conversation was then, if that is known: all that is read again once the cache is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
}

/// One that a build before it may ignore can come without more. So can a field that such a build may ignore: it is left out while it is
/// empty, and is `#[serde(default)]`. **Anything else raises [`STATE_VERSION`](super::STATE_VERSION)**: a fact without which a thread would be
/// taken for something it isn't, such as one that starts, ends, owes or asks a process for something, another value for a field that is
/// here, and another meaning or name of anything. What lists show of it raises `index::VERSION` too.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Fact {
    #[serde(rename = "thread.created")]
    ThreadCreated(Box<Created>),
    /// Continued by another thread, whose spawn it is from here on.
    #[serde(rename = "thread.adopted")]
    ThreadAdopted { parent: Option<String> },
    #[serde(rename = "process.started")]
    ProcessStarted {
        proc_num: u32,
        attempt_id: String,
        recipe: Box<Recipe>,
        /// It gives the conversation its instructions anew.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        instructions_changed: bool,
    },
    /// The same, of one that another machine is to run.
    #[serde(rename = "process.asked")]
    ProcessAsked {
        proc_num: u32,
        attempt_id: String,
        there: Box<There>,
    },
    /// From here on a CLI may be running.
    #[serde(rename = "cli.authorized")]
    CliAuthorized { build: String },
    /// A TUI was in this conversation, so what runs in it may act as that.
    #[serde(rename = "process.held")]
    ProcessHeld(Conversation),
    /// A TUI has this conversation on its screen now, and so holds it too.
    #[serde(rename = "process.shown")]
    ProcessShown(Conversation),
    /// The server behind a TUI listens here.
    #[serde(rename = "server.ready")]
    ServerReady { url: String },
    /// Its TUI may still run.
    #[serde(rename = "server.ended")]
    ServerEnded {
        /// Absent when it ended because it was told to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The next command. It joins the open assignment or opens one.
    #[serde(rename = "message.accepted")]
    Message(Message),
    /// A message that didn't wake the thread. Another one brings it.
    #[serde(rename = "message.held")]
    MessageHeld(HeldMessage),
    /// The next command, when it isn't a message.
    #[serde(rename = "command")]
    Command { command: CommandKind },
    /// Copied from the log. Of an execution's text it keeps none: that is in the answer.
    #[serde(rename = "log")]
    Log {
        event: HarnessEvent,
        /// When the shim wrote it, where it did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ms: Option<u64>,
    },
    #[serde(rename = "answer.saved")]
    Answer(Answer),
    /// Interrupted between executions.
    #[serde(rename = "assignment.interrupted")]
    AssignmentInterrupted,
    /// `spawn done`: nothing but its own messages keeps the assignment open. The debts are let go of for good, and
    /// keep no later one open either.
    #[serde(rename = "assignment.waived")]
    AssignmentWaived { debts: Vec<Debt> },
    /// `spawn rearm`, or, without one, that its time was up and the agent is asked again.
    #[serde(rename = "assignment.kept_open")]
    AssignmentKeptOpen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rearm: Option<Rearm>,
    },
    #[serde(rename = "assignment.ended")]
    AssignmentEnded {
        outcome: Outcome,
        reason: Option<String>,
        /// Spawns it had started that still ran.
        running: Vec<String>,
    },
    /// A thread here that joins the assignment on the machine where it runs gets its report too. Journaled before that
    /// machine is asked, as its answer may never come.
    #[serde(rename = "report.owed_to")]
    ReportOwedTo { assignment: String, to: String },
    /// Once for each of those whose message that machine didn't take.
    #[serde(rename = "report.not_owed_to")]
    ReportNotOwedTo { assignment: String, to: String },
    /// An answer to this thread's `spawn wait` gives it these reports, or an offer to the chat that shows it. The two
    /// after it say what became of that.
    #[serde(rename = "reports.given")]
    ReportsGiven {
        id: String,
        debts: Vec<Debt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer: Option<ChatOffer>,
    },
    #[serde(rename = "reports.confirmed")]
    ReportsConfirmed { id: String },
    /// Nobody can tell.
    #[serde(rename = "reports.lost")]
    ReportsLost {
        id: String,
        /// It is certain that they didn't arrive.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        never_arrived: bool,
    },
    /// The machine that asked for this assignment has its report.
    #[serde(rename = "report.taken")]
    ReportTaken { assignment: String },
    /// It asked for the assignment again, so it may have lost the report.
    #[serde(rename = "report.owed")]
    ReportOwed { assignment: String },
    #[serde(rename = "process.ended")]
    ProcessEnded(ProcessEnd),
    /// The other machine has it on disk, by this name.
    #[serde(rename = "there.accepted")]
    AcceptedThere {
        handle: String,
        warnings: Vec<String>,
    },
    /// That machine couldn't be reached for so long that whoever waits is told, once.
    #[serde(rename = "there.told")]
    ToldThere,
    /// How it went there, which is in this file.
    #[serde(rename = "there.reported")]
    ReportedThere {
        file: String,
        harness: Option<HarnessKind>,
        model: Option<String>,
    },
    /// The process ends here, and may go on where it runs until that machine has taken the cancel.
    #[serde(rename = "there.given_up")]
    GivenUpThere,
    #[serde(rename = "there.cancel_taken")]
    CancelTakenThere,
    /// Covers these processes, this thread's and those below it.
    #[serde(rename = "cancel.requested")]
    CancelRequested { covers: Vec<(String, u32)> },
    /// Every CLI it covers is proved gone.
    #[serde(rename = "cancel.completed")]
    CancelCompleted,
    /// The next process is to be started by the config of then, and not by the last one's recipe.
    #[serde(rename = "recipe.rebuild_on_next_start")]
    RecipeRebuildOnNextStart,
    /// This thread asked for something it may not have. See [`State::refuse`].
    #[serde(rename = "request.refused")]
    RequestRefused(Refusal),
    #[serde(rename = "work.changed")]
    WorkChanged { work_dir_name: Option<String> },
    #[serde(rename = "idle.marked")]
    IdleMarked(Idle),
    /// The conversation is known to go by the instructions with this name from here on.
    #[serde(rename = "instructions.held")]
    InstructionsHeld { name: String },
    /// The person began the thread's conversation in a TUI that showed this other thread, and went on there.
    #[serde(rename = "thread.moved_from")]
    MovedFrom { thread: String },
    /// From a later build. Only ever read.
    #[serde(other, skip_serializing)]
    Unknown,
}

impl Fact {
    fn is_known(&self) -> bool {
        let unknown_event = matches!(
            self,
            Self::Log {
                event: HarnessEvent::Unknown,
                ..
            }
        );
        !unknown_event && !matches!(self, Self::Unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub thread: String,
    pub native_id: String,
}

/// A report that a thread is owed, as it knows it: for one assignment of a spawn that it gave work to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Debt {
    pub spawn: String,
    pub assignment: String,
}

impl Debt {
    /// For the agent that is owed it. Without the assignment it could show a later one.
    pub fn show_command(&self) -> String {
        let Self { spawn, assignment } = self;
        let program = Audience::Agent.program();
        format!("{program} spawn show {spawn} --assignment {assignment}")
    }

    /// Each once.
    pub fn spawns(debts: &[Self]) -> Vec<String> {
        let mut spawns: Vec<_> = debts.iter().map(|it| it.spawn.clone()).collect();
        spawns.sort();
        spawns.dedup();
        spawns
    }
}

impl From<&Debt> for Awaited {
    fn from(debt: &Debt) -> Self {
        Self {
            handle: debt.spawn.clone(),
            assignment: debt.assignment.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessEnd {
    /// Why it never got as far as starting its CLI.
    pub error: Option<String>,
    /// The same for a program, when another machine never took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub cancelled: bool,
    pub leftovers: Vec<LeftoverProcess>,
    pub leftovers_may_be_incomplete: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub purpose: Purpose,
    /// The sender is a thread that gets the report.
    pub owed: bool,
    pub text: String,
    /// What Meridian tells the agent before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub may_join: bool,
    /// The reports that it brings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<Debt>,
    /// The held messages whose text it brings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carries: Vec<String>,
    /// Its own text is that of one of these, which says what became of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_is_held: bool,
    /// The start on another machine that it came with, which gets the assignment's report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_to: Option<ReportTo>,
    /// When it was journaled.
    #[serde(skip)]
    pub taken_ms: u64,
    #[serde(skip)]
    pub state: MessageState,
    /// The CLI has it for good. That is how it arrived: an execution may carry one and be cut off before.
    #[serde(skip)]
    pub is_saved: bool,
    #[serde(skip)]
    interrupt_asked: bool,
}

/// Why a message is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// The assignment is to answer it.
    Request,
    /// Something to know about somebody else's request.
    Note,
    /// Reports that the thread is owed. One that doesn't arrive is sent again.
    Reports,
}

/// A start as the machine that asked for it knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTo {
    /// Its ID.
    pub machine: String,
    /// What it was when it asked.
    pub kind: Kind,
    pub key: String,
    /// What the spawn is called there.
    pub handle: String,
}

impl Message {
    pub fn new(
        id: String,
        from: String,
        purpose: Purpose,
        owed: bool,
        text: String,
        notice: Option<String>,
        may_join: bool,
    ) -> Self {
        Self {
            id,
            from,
            purpose,
            owed,
            text,
            notice,
            may_join,
            reports: Vec::new(),
            carries: Vec::new(),
            text_is_held: false,
            report_to: None,
            taken_ms: 0,
            state: MessageState::Waiting,
            is_saved: false,
            interrupt_asked: false,
        }
    }

    /// Of reports that a thread is owed, put together in this text, or of none when it is asked about its [`Rearm`]. It
    /// starts an execution of its own, so that nothing is interrupted.
    pub fn of_reports(id: String, reports: Vec<Debt>, text: String) -> Self {
        let from = "meridian".to_owned();
        Self {
            reports,
            ..Self::new(id, from, Purpose::Reports, false, text, None, false)
        }
    }

    /// Whether somebody wrote it, and not Meridian.
    pub fn is_from_someone(&self) -> bool {
        matches!(self.purpose, Purpose::Request | Purpose::Note)
    }

    /// Of what it brings, once that is settled.
    fn fate(&self) -> Option<Fate> {
        match &self.state {
            _ if self.is_saved => Some(Fate::Arrived),
            MessageState::Unknown => Some(Fate::Unknown),
            it => it.is_settled().then_some(Fate::NotArrived),
        }
    }

    /// Why its CLI won't take it, whenever it is given it.
    fn refusal(&self) -> Option<&str> {
        match &self.state {
            // One that failed in an execution was saved, or nobody can tell.
            MessageState::Failed(reason) if !self.is_saved => Some(reason),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum MessageState {
    #[default]
    Waiting,
    /// It is being given to the CLI, or was, and no execution is known to carry it.
    Sending,
    InExecution,
    Answered,
    Interrupted,
    Failed(String),
    Unknown,
    NotSent,
}

impl MessageState {
    pub fn is_settled(&self) -> bool {
        !matches!(self, Self::Waiting | Self::Sending | Self::InExecution)
    }
}

/// The saved text of one execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    /// In the thread's `answers/`.
    pub file: String,
    /// What it answers. None in an execution the CLI started by itself.
    pub message_ids: Vec<String>,
    pub unfinished: bool,
    /// The agent did something since its last answer, beyond writing this one.
    pub worked: bool,
}

/// Why an agent keeps its assignment open past the end of its turn. What it is sent meanwhile changes nothing about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rearm {
    pub reason: String,
    /// Once it has had nothing to do for so long, and nothing else keeps the assignment open, it is asked again.
    pub idle_seconds: u64,
}

#[derive(Debug)]
pub struct Assignment {
    /// The message that opened it.
    pub id: String,
    pub messages: Vec<Message>,
    pub answers: Vec<Answer>,
    pub waived: bool,
    pub rearm: Option<Rearm>,
    interrupted: bool,
    /// An execution failed that no message is known to be in: the CLI started it, or was cut off too early.
    failure: Option<String>,
    pub refusals: Vec<RefusedTool>,
    pub outcome: Option<(Outcome, Option<String>)>,
    /// When it ended, and so since when its report is ready.
    pub ended_ms: Option<u64>,
    pub running: Vec<String>,
    /// Threads that joined it where it runs, on another machine, or may have: once for each message.
    joined_there: Vec<String>,
    /// The process that it was opened in.
    pub proc_num: u32,
    /// The machine that asked for it has its report.
    pub is_taken: bool,
}

impl Assignment {
    /// The start on another machine that it answers.
    pub fn report_to(&self) -> Option<&ReportTo> {
        self.messages.first()?.report_to.as_ref()
    }

    /// To whom its report is still to go, once there is one.
    pub fn untaken(&self) -> Option<&ReportTo> {
        self.report_to().filter(|_| !self.is_taken)
    }
}

#[derive(Debug)]
pub struct Execution {
    /// The text is always read again from here: a line in its middle, such as a permission request,
    /// moves the journal's position past text that isn't saved yet.
    pub started: Position,
    pub said: ExecutionText,
    /// The model has answered something in it, so its provider keeps the conversation in the cache from then on.
    is_answered: bool,
    /// The tool calls that run, by the harness's IDs.
    pub tools: BTreeSet<String>,
}

#[derive(Debug)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub struct State {
    pub handle: String,
    pub project: String,
    pub parent: Option<String>,
    depth_at_birth: u32,
    approval_at_birth: Approval,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// With `harness` and `native_store` it names the conversation for good.
    pub native_id: Option<String>,
    /// Where its harness keeps it, as [`crate::stores`] writes that. Absent where nothing tells.
    pub native_store: Option<String>,
    /// Its harness has something of it on disk. A CLI names a conversation before it has written any of it.
    is_saved: bool,
    pub assignments: Vec<Assignment>,
    /// What became of the reports that it is owed.
    pub receipts: Receipts,
    pub held: HeldMessages,
    /// What it was given while a chat had it open.
    pub offers: Offers,
    /// The processes of a cancel made here that isn't complete.
    pub cancel: Option<Vec<(String, u32)>>,

    pub forked_from: Option<String>,
    pub from_threads: Vec<String>,
    /// The thread that its person had on the screen when they began this one there.
    pub moved_from: Option<String>,
    pub project_shared: bool,
    pub project_root: Option<PathBuf>,
    /// As last set, by a process's recipe too. So are `cwd`, `agent`, `harness` and `model`.
    pub task_dir: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub agent: Option<String>,
    /// Absent of one that another machine runs.
    pub harness: Option<HarnessKind>,
    pub model: Option<String>,
    /// Which Work it is for: what the Work's directory is called, below `context.work.path` or its archive. **It never changes, and isn't
    /// the Work's name**, though the two are the same word as long as nothing names a Work otherwise.
    pub work_dir_name: Option<String>,
    pub description: Option<String>,
    pub old_ids: Vec<String>,
    pub asked_by: Option<CallerRecord>,
    pub rebuild_recipe_on_next_start: bool,
    /// The instructions that its conversation is known to go by ([`Recipe::instructions`]). Absent where nobody knows it.
    pub instructions_held: Option<String>,
    /// Absent once anything else was journaled.
    pub last_refusal: Option<Refusal>,
    /// Absent while it works.
    pub idle: Option<Idle>,
    /// As it was before that.
    last_idle: Option<Idle>,
    /// How long its conversation is, by its last model call that said so.
    context_tokens: Option<u64>,

    pub process: ProcessState,
    /// Last recipe whose process proved itself (bound a conversation, started an execution, held a
    /// TUI conversation, started its server, or exited cleanly). A failed launch never poisons
    /// later continues or messages.
    last_good_recipe: Option<Recipe>,
    /// Those before it that still run: a chat can be opened again once its TUI has gone on in another
    /// conversation.
    pub moved_on: Vec<ProcessState>,
}

/// How the server behind a TUI stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Server {
    Ready(String),
    Ended(Option<String>),
}

/// Of one process alone: the next one starts with none of it.
#[derive(Debug, Default)]
pub struct ProcessState {
    /// 0 for none: the thread's conversation ran somewhere else before it got here.
    pub proc_num: u32,
    pub attempt_id: String,
    /// Absent before the first.
    pub runs: Option<Runs>,
    /// It gives the conversation that it goes on with its instructions anew.
    pub instructions_changed: bool,
    /// Started to satisfy `rebuild_recipe_on_next_start`; restored if it fails before proving itself.
    rebuilt_recipe: bool,
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    /// Its CLI may run.
    pub authorized: bool,
    /// Covered by an unfinished cancel, which may be in the journal of a thread above.
    pub cancelling: bool,
    pub ended: Option<ProcessEnd>,
    pub exit: Option<Exit>,
    /// How far its log was read.
    pub read: Position,
    pub execution: Option<Execution>,
    /// When its last execution completed, by the journal.
    pub rested_ms: Option<u64>,
    pub executions: u32,
    pub worked: bool,
    /// Until the execution that answers it has ended.
    pub background: bool,
    pub permissions: Vec<Permission>,
    /// Of a TUI: every conversation it was in, and the one on its screen. A subagent's is held for the thread that it works for.
    pub held: Vec<Conversation>,
    pub shown: Option<Conversation>,
    /// Native IDs of those with an execution running in it. Known only where the TUI has a server.
    pub active: BTreeSet<String>,
    /// Its shim has lost sight of what runs, so there may be others.
    pub is_active_unsure: bool,
    /// Absent until it listens, and where there is none.
    pub server: Option<Server>,
    commands: BTreeMap<u64, CommandKind>,
    last_seq: u64,
}

const START: u64 = 1;

pub fn server_ended(what: &str, error: Option<&str>) -> String {
    match error {
        Some(error) => format!("{what}: {error}"),
        None => what.to_owned(),
    }
}

/// The ID of the message that a process is started with.
pub fn first_message_id(attempt_id: &str) -> String {
    format!("{attempt_id}.{}", START + 1)
}

impl ProcessState {
    pub fn new(proc_num: u32, attempt_id: String, runs: Runs) -> Self {
        Self {
            proc_num,
            attempt_id,
            runs: Some(runs),
            last_seq: START,
            ..Self::default()
        }
    }

    /// Of one that runs here.
    pub fn recipe(&self) -> Option<&Recipe> {
        match &self.runs {
            Some(Runs::Here(recipe)) => Some(recipe),
            _ => None,
        }
    }

    /// Of one that another machine runs.
    pub fn remote(&self) -> Option<&Remote> {
        match &self.runs {
            Some(Runs::There(remote)) => Some(remote),
            _ => None,
        }
    }

    fn on_remote(&mut self, change: impl FnOnce(&mut Remote)) {
        if let Some(Runs::There(remote)) = &mut self.runs {
            change(remote);
        }
    }

    pub fn is_tui(&self) -> bool {
        self.recipe()
            .is_some_and(|recipe| recipe.mode == LaunchMode::NativeTui)
    }

    /// Who follows it, if it is a chat's TUI.
    pub fn chat_client(&self) -> Option<ChatClient> {
        let recipe = self.recipe().filter(|_| self.is_tui())?;
        Some(capabilities(recipe.harness).chat_client)
    }

    /// Whether the TUI is a client of a server that a shim runs, so that there is a log.
    pub fn has_server(&self) -> bool {
        self.chat_client() == Some(ChatClient::ServersShim)
    }

    /// Whether it is known how it exited, or why it never ran.
    pub fn is_exit_known(&self) -> bool {
        let exit = self.exit.as_ref();
        exit.is_some_and(|it| it.code.is_some() || it.signal.is_some() || it.error.is_some())
    }

    fn hold(&mut self, conversation: Conversation) {
        if !self.held.contains(&conversation) {
            self.held.push(conversation);
        }
    }

    /// A subagent that works for a conversation here. The shim names none that isn't held yet.
    pub fn subagent(&self, native_id: String, works_for: &str) -> Option<Conversation> {
        let held = self.held.iter().find(|it| it.native_id == works_for)?;
        Some(Conversation {
            thread: held.thread.clone(),
            native_id,
        })
    }

    fn command_id(&self, seq: u64) -> String {
        format!("{}.{seq}", self.attempt_id)
    }

    fn show(&mut self, conversation: Conversation) {
        self.hold(conversation.clone());
        self.shown = Some(conversation);
    }
}

impl State {
    /// The most that a process of it gets, before its profile has a say.
    pub fn at_birth(&self) -> Limits {
        Limits {
            may_spawn: true,
            remaining_depth: self.depth_at_birth,
            approval: self.approval_at_birth,
        }
    }

    pub fn limits(&self) -> Option<Limits> {
        self.process.runs.as_ref().map(|runs| match runs {
            Runs::Here(recipe) => recipe.limits,
            // What its profile says only that machine knows.
            Runs::There(_) => self.at_birth(),
        })
    }

    pub fn apply(&mut self, entry: Entry) {
        // One may be the effect of a request and have no fact.
        if entry.facts.is_empty() || entry.facts.iter().any(Fact::is_known) {
            self.updated_ms = entry.ts_ms;
            let is_refusal = |fact: &Fact| matches!(fact, Fact::RequestRefused(_));
            if !entry.facts.iter().any(is_refusal) {
                self.last_refusal = None;
            }
        }
        let last = self.process.proc_num;
        self.with_process(entry.process.unwrap_or(last), |state| {
            if let Some(position) = entry.log {
                state.advance(position);
            }
            for fact in entry.facts {
                state.apply_fact(fact, entry.ts_ms);
            }
        });
        self.moved_on.retain(|it| it.ended.is_none());
        self.settle_brought();
    }

    /// Of the answer to a wait, or an offer to a chat.
    fn settle_intent(&mut self, id: &str, fate: Fate) {
        self.receipts.settle(id, fate);
        self.offers.settle(id, fate);
        self.held.settle(id, fate, None);
    }

    /// What has become of all that messages bring.
    fn settle_brought(&mut self) {
        let messages = self.assignments.last().map(|it| &it.messages);
        for message in messages.into_iter().flatten() {
            let Some(fate) = message.fate() else {
                continue;
            };
            if message.purpose == Purpose::Reports {
                self.receipts.settle(&message.id, fate);
            }
            if !message.carries.is_empty() {
                self.held.settle(&message.id, fate, message.refusal());
            }
        }
    }

    /// The process with this number stands in for the last one meanwhile. Nothing is left to say of an
    /// earlier one that has ended.
    pub fn with_process(&mut self, proc_num: u32, act: impl FnOnce(&mut Self)) {
        if proc_num == self.process.proc_num {
            return act(self);
        }
        let mut earlier = self.moved_on.iter();
        let Some(at) = earlier.position(|it| it.proc_num == proc_num) else {
            return;
        };
        std::mem::swap(&mut self.process, &mut self.moved_on[at]);
        act(self);
        std::mem::swap(&mut self.process, &mut self.moved_on[at]);
    }

    /// Its processes that haven't ended.
    pub fn running(&self) -> impl Iterator<Item = &ProcessState> {
        let last = std::iter::once(&self.process);
        let all = self.moved_on.iter().chain(last);
        all.filter(|it| it.runs.is_some() && it.ended.is_none())
    }

    pub fn running_process(&self, proc_num: u32) -> Option<&ProcessState> {
        self.running().find(|it| it.proc_num == proc_num)
    }

    pub fn advance(&mut self, position: Position) {
        if position.taken > self.process.read.taken {
            self.process.commands = self.process.commands.split_off(&(position.taken + 1));
        }
        self.process.read = position;
    }

    fn apply_fact(&mut self, fact: Fact, ts_ms: u64) {
        match fact {
            Fact::ThreadCreated(created) => {
                self.handle = created.handle;
                self.project = created.project;
                self.parent = created.parent;
                self.depth_at_birth = created.remaining_depth;
                self.approval_at_birth = created.approval;
                self.created_ms = ts_ms;
                self.forked_from = created.forked_from;
                self.from_threads = created.from_threads;
                self.project_shared = created.project_shared;
                self.project_root = created.project_root;
                self.work_dir_name = created.work_dir_name;
                self.description = created.description;
                self.old_ids = created.old_ids;
                self.asked_by = created.asked_by;
                self.task_dir = created.task_dir;
                self.cwd = created.cwd;
                self.agent = created.agent;
                self.harness = created.harness;
                self.native_store = created.native_store;
                self.model = created.model;
                if let Some(recipe) = created.recipe {
                    self.follow_recipe(&recipe);
                    self.last_good_recipe = Some(recipe.clone());
                    self.process.runs = Some(Runs::Here(Box::new(recipe)));
                }
            }
            Fact::ThreadAdopted { parent } => self.parent = parent,
            Fact::ProcessStarted {
                proc_num,
                attempt_id,
                recipe,
                instructions_changed,
            } => {
                self.follow_recipe(&recipe);
                let own = recipe.instructions();
                // One that begins again in place of a conversation that couldn't be found may fail, and that one be there after
                // all.
                let is_first = self.process.runs.is_none() || self.native_id.is_none();
                if is_first && !recipe.goes_on() {
                    self.instructions_held = Some(own.to_owned());
                } else if self.instructions_held.as_deref() != Some(own) {
                    // Its CLI may be given them, and be gone before that is known.
                    self.instructions_held = None;
                }
                self.start(proc_num, attempt_id, Runs::Here(recipe), ts_ms);
                self.process.instructions_changed = instructions_changed;
            }
            Fact::ProcessAsked {
                proc_num,
                attempt_id,
                there,
            } => {
                let runs = Runs::There(Box::new(Remote::new(*there)));
                self.start(proc_num, attempt_id, runs, ts_ms);
            }
            Fact::ProcessHeld(conversation) => {
                self.process.hold(conversation);
                self.record_good_recipe();
            }
            Fact::ProcessShown(conversation) => self.process.show(conversation),
            Fact::ServerReady { url } => {
                self.process.server = Some(Server::Ready(url));
                self.record_good_recipe();
            }
            Fact::ServerEnded { error } => {
                self.process.server = Some(Server::Ended(error));
                self.process.active.clear();
                self.process.is_active_unsure = false;
            }
            Fact::CliAuthorized { .. } => self.process.authorized = true,
            Fact::Message(mut message) => {
                message.taken_ms = ts_ms;
                if message.purpose == Purpose::Reports {
                    self.receipts.intend(&message.id, &message.reports);
                }
                self.held.carry(&message.carries, &message.id);
                self.process.last_seq += 1;
                let text = match &message.notice {
                    Some(notice) => format!("{notice}\n\n{}", message.text),
                    None => message.text.clone(),
                };
                let may_join = message.may_join;
                let command = CommandKind::Message { text, may_join };
                self.process.commands.insert(self.process.last_seq, command);
                match self.assignments.last_mut() {
                    Some(assignment) if assignment.outcome.is_none() => {
                        assignment.messages.push(message)
                    }
                    _ => self.assignments.push(Assignment {
                        id: message.id.clone(),
                        messages: vec![message],
                        answers: Vec::new(),
                        waived: false,
                        rearm: None,
                        interrupted: false,
                        failure: None,
                        refusals: Vec::new(),
                        outcome: None,
                        ended_ms: None,
                        running: Vec::new(),
                        joined_there: Vec::new(),
                        proc_num: self.process.proc_num,
                        is_taken: false,
                    }),
                }
            }
            Fact::MessageHeld(mut message) => {
                message.at_ms = ts_ms;
                self.held.hold(message);
            }
            Fact::Command { command } => {
                self.process.last_seq += 1;
                match &command {
                    CommandKind::Interrupt {
                        target_message_id: Some(id),
                    } => {
                        if let Some(message) = self.message(id) {
                            message.interrupt_asked = true;
                        }
                    }
                    CommandKind::Answer {
                        request_id,
                        allow,
                        message,
                        unattended,
                    } => {
                        let (by, why) = match unattended {
                            true => (RefusedBy::Nobody, None),
                            false => (RefusedBy::Person, message.clone()),
                        };
                        self.answer_permission(request_id, *allow, by, why);
                    }
                    _ => {}
                }
                self.process.commands.insert(self.process.last_seq, command);
            }
            Fact::Log { event, at_ms } => self.see(event, ts_ms, at_ms.unwrap_or(ts_ms)),
            Fact::Answer(answer) => {
                self.process.worked = false;
                if let Some(assignment) = self.assignments.last_mut() {
                    assignment.answers.push(answer);
                }
            }
            Fact::AssignmentInterrupted => {
                self.on_open_assignment(|assignment| assignment.interrupted = true)
            }
            Fact::AssignmentWaived { debts } => {
                self.receipts.let_go(debts);
                self.on_open_assignment(|assignment| {
                    assignment.waived = true;
                    assignment.rearm = None;
                });
            }
            Fact::AssignmentKeptOpen { rearm } => {
                self.on_open_assignment(|assignment| assignment.rearm = rearm)
            }
            Fact::AssignmentEnded {
                outcome,
                reason,
                running,
            } => self.on_open_assignment(|assignment| {
                assignment.outcome = Some((outcome, reason));
                assignment.running = running;
                assignment.ended_ms = Some(ts_ms);
            }),
            Fact::ReportOwedTo { assignment, to } => {
                let mut assignments = self.assignments.iter_mut();
                if let Some(it) = assignments.find(|it| it.id == assignment) {
                    it.joined_there.push(to);
                }
            }
            Fact::ReportNotOwedTo { assignment, to } => {
                let mut assignments = self.assignments.iter_mut();
                if let Some(it) = assignments.find(|it| it.id == assignment)
                    && let Some(at) = it.joined_there.iter().position(|it| *it == to)
                {
                    it.joined_there.remove(at);
                }
            }
            Fact::ReportsGiven { id, debts, offer } => {
                self.receipts.intend(&id, &debts);
                if let Some(offer) = offer {
                    self.held.carry(&offer.held, &id);
                    self.offers.make(&id, offer);
                }
            }
            Fact::ReportsConfirmed { id } => self.settle_intent(&id, Fate::Arrived),
            Fact::ReportsLost { id, never_arrived } => self.settle_intent(
                &id,
                match never_arrived {
                    true => Fate::NotArrived,
                    false => Fate::Unknown,
                },
            ),
            Fact::ReportTaken { assignment } => self.report_is_taken(&assignment, true),
            Fact::ReportOwed { assignment } => self.report_is_taken(&assignment, false),
            Fact::AcceptedThere { handle, warnings } => self.process.on_remote(|it| {
                it.handle = Some(handle);
                it.warnings = warnings;
            }),
            Fact::ToldThere => self.process.on_remote(|it| it.is_told = true),
            Fact::ReportedThere {
                file,
                harness,
                model,
            } => {
                self.model = model;
                self.process.on_remote(|it| {
                    it.report = Some(file);
                    it.harness = harness;
                });
            }
            Fact::GivenUpThere => self.process.on_remote(|it| it.owes_cancel = true),
            Fact::CancelTakenThere => self.process.on_remote(|it| it.owes_cancel = false),
            Fact::ProcessEnded(end) => {
                self.settle();
                self.process.cancelling = false;
                self.process.permissions.clear();
                let is_current = !self
                    .moved_on
                    .iter()
                    .any(|it| it.proc_num > self.process.proc_num);
                if is_current {
                    let proved = self.process.executions > 0
                        || !self.process.held.is_empty()
                        || self.process.server.is_some()
                        || (end.error.is_none()
                            && !end.cancelled
                            && self.process.exit.as_ref().is_none_or(|it| {
                                it.code == Some(0) && it.signal.is_none() && it.error.is_none()
                            }));
                    if proved {
                        self.record_good_recipe();
                    } else {
                        if self.process.rebuilt_recipe {
                            self.rebuild_recipe_on_next_start = true;
                        }
                        if let Some(good) = self.last_good_recipe.clone() {
                            self.follow_recipe(&good);
                        }
                    }
                }
                self.process.ended = Some(end);
                self.process.ended_ms = Some(ts_ms);
            }
            Fact::CancelRequested { covers } => self.cancel = Some(covers),
            Fact::CancelCompleted => self.cancel = None,
            Fact::RecipeRebuildOnNextStart => self.rebuild_recipe_on_next_start = true,
            Fact::RequestRefused(refusal) => self.last_refusal = Some(refusal),
            Fact::WorkChanged { work_dir_name } => self.work_dir_name = work_dir_name,
            Fact::IdleMarked(idle) => {
                self.context_tokens = idle.context_tokens;
                self.last_idle = Some(idle.clone());
                self.idle = Some(idle);
            }
            Fact::InstructionsHeld { name } => self.instructions_held = Some(name),
            Fact::MovedFrom { thread } => self.moved_from = Some(thread),
            Fact::Unknown => {}
        }
    }

    /// Whether a process by this recipe goes on with a conversation that may not go by its instructions.
    pub fn may_lack(&self, recipe: &Recipe) -> bool {
        recipe.may_miss_in(self.instructions_held.as_deref())
    }

    fn start(&mut self, proc_num: u32, attempt_id: String, runs: Runs, ts_ms: u64) {
        let rebuilt = std::mem::take(&mut self.rebuild_recipe_on_next_start);
        self.idle = None;
        let mut started = ProcessState::new(proc_num, attempt_id, runs);
        started.started_ms = Some(ts_ms);
        started.rebuilt_recipe = rebuilt;
        let last = std::mem::replace(&mut self.process, started);
        if last.runs.is_some() && last.ended.is_none() {
            self.moved_on.push(last);
        }
        self.show_own();
    }

    fn record_good_recipe(&mut self) {
        let is_current = !self
            .moved_on
            .iter()
            .any(|it| it.proc_num > self.process.proc_num);
        if is_current && let Some(recipe) = self.process.recipe() {
            self.last_good_recipe = Some(recipe.clone());
        }
    }

    fn follow_recipe(&mut self, recipe: &Recipe) {
        self.is_saved |= recipe.resume.is_some();
        self.harness = Some(recipe.harness);
        self.native_store.clone_from(&recipe.native_store);
        self.model = recipe.model.clone();
        self.task_dir = Some(recipe.places.task_dir.clone());
        self.cwd = Some(recipe.places.cwd.clone());
        if recipe.agent.is_some() {
            self.agent = recipe.agent.clone();
        }
    }

    /// Count a request of this thread's that was refused, and say what to journal of it: the first, and then
    /// each time its count has doubled, or an agent that keeps trying would fill the journal.
    pub fn refuse(&mut self, op: &str, target: Option<&str>, reason: &str) -> Option<Fact> {
        let last = self.last_refusal.as_mut();
        let same = |it: &&mut Refusal| {
            it.op == op && it.target.as_deref() == target && it.reason == reason
        };
        let Some(last) = last.filter(same) else {
            return Some(Fact::RequestRefused(Refusal {
                op: op.to_owned(),
                target: target.map(str::to_owned),
                reason: reason.to_owned(),
                count: 1,
            }));
        };
        last.count += 1;
        let refusal = last.clone();
        let is_due = refusal.count.is_power_of_two();
        is_due.then_some(Fact::RequestRefused(refusal))
    }

    /// Whether a process of it runs or its prompt cache may still be warm.
    pub fn is_warm_or_live(&self, now_ms: u64, fallback_ttl_ms: u64) -> bool {
        self.running().next().is_some() || self.cold_at(fallback_ttl_ms) > now_ms
    }

    /// Until when its prompt cache is kept, if nothing is asked of its model before. The fallback is for where nothing
    /// says how long its provider keeps it.
    pub fn cold_at(&self, fallback_ttl_ms: u64) -> u64 {
        let since = self.idle.as_ref().map(|it| it.idle_since_ms);
        let since = since.unwrap_or(self.updated_ms);
        let deadline = self.idle.as_ref().and_then(|it| it.cache_deadline_ms);
        deadline.unwrap_or(since.saturating_add(fallback_ttl_ms))
    }

    /// How it stands once the running execution ends at this moment. One that was cut off before the model answered
    /// anything has kept no cache warm, so it leaves things as they were.
    pub fn idle_from(&self, now_ms: u64, is_finished: bool) -> Option<Fact> {
        let execution = self.process.execution.as_ref()?;
        let ttl = self.process.recipe()?.cache_ttl_seconds;
        let anew = || Idle::new(now_ms, ttl, self.context_tokens);
        let as_before = self
            .last_idle
            .clone()
            .filter(|_| !is_finished && !execution.is_answered);
        Some(Fact::IdleMarked(as_before.unwrap_or_else(anew)))
    }

    pub fn is_idle_since(&self, at_ms: u64) -> bool {
        self.idle.as_ref().map(|it| it.idle_since_ms) == Some(at_ms)
    }

    pub fn context_tokens(&self) -> Option<u64> {
        self.context_tokens
    }

    /// How its next process, or a copy's, is started. Why there can't be one says what is known of the conversation: whoever wants to can go on
    /// with it in its harness.
    pub fn recipe_to_go_on(&self) -> io::Result<&Recipe> {
        let handle = &self.handle;
        let unknown = self.harness.filter(|it| !it.is_known());
        let recipe = if self.process.ended.is_some() {
            self.last_good_recipe
                .as_ref()
                .or_else(|| self.process.recipe())
        } else {
            self.process.recipe()
        };
        let mut why = match (unknown, recipe) {
            (None, Some(recipe)) => return Ok(recipe),
            (Some(cli), _) => format!(
                "this build of Meridian can't run {}, so it can't continue {handle}",
                cli.name()
            ),
            (None, None) => {
                format!("nothing here says how {handle} was started, so Meridian can't continue it")
            }
        };
        if let (Some(harness), Some(native_id)) = (self.harness, &self.native_id) {
            let store = self.native_store.as_ref();
            why += &format!(
                ". Its conversation is {native_id} in {}{}, which can resume it",
                harness.name(),
                store.map_or(String::new(), |it| format!(" ({it})")),
            );
        }
        Err(error(io::ErrorKind::InvalidInput, why))
    }

    /// Its conversation in its harness, unless it ended before there was one to go on with. Of a chat only the harness
    /// itself knows that.
    pub fn conversation(&self) -> Option<&String> {
        let may_exist = self.is_saved || self.is_chat() || self.process.ended.is_none();
        self.native_id.as_ref().filter(|_| may_exist)
    }

    /// Take in an event of the log: when it was taken in, and when it happened, which may be long before.
    pub fn see(&mut self, event: HarnessEvent, ts_ms: u64, at_ms: u64) {
        // Child tools belong to the feed, not to the parent's execution.
        if matches!(
            event,
            HarnessEvent::ToolStart {
                subagent: Some(_),
                ..
            } | HarnessEvent::ToolEnd {
                subagent: Some(_),
                ..
            }
        ) {
            return;
        }
        if let Some(execution) = &mut self.process.execution {
            execution.said.take_in(&event);
            execution.is_answered |= matches!(
                event,
                HarnessEvent::Stream { .. }
                    | HarnessEvent::ToolStart { .. }
                    | HarnessEvent::ResponseCompleted { .. }
            );
        }
        match event {
            // For good: what the CLI does later can't make it another conversation.
            HarnessEvent::NativeBound { native_id } => {
                // Whoever says it of one that ran somewhere else found it there.
                self.is_saved |= self.process.proc_num == 0;
                self.native_id.get_or_insert(native_id);
                self.record_good_recipe();
                self.show_own();
            }
            HarnessEvent::ExecutionStarted { message_ids } => {
                self.idle = None;
                self.process.executions += 1;
                self.record_good_recipe();
                self.process.execution = Some(Execution {
                    started: self.process.read,
                    said: ExecutionText::default(),
                    is_answered: false,
                    tools: BTreeSet::new(),
                });
                self.set(&message_ids, &MessageState::InExecution);
            }
            HarnessEvent::ExecutionJoined { message_ids } => {
                self.set(&message_ids, &MessageState::InExecution)
            }
            HarnessEvent::MessageSending { id } => self.set(&[id], &MessageState::Sending),
            HarnessEvent::MessageRefused { id } => self.set(&[id], &MessageState::Waiting),
            HarnessEvent::MessageFailed { id, reason } => {
                self.set(&[id], &MessageState::Failed(reason));
            }
            HarnessEvent::MessageUnknown { id } => self.set(&[id], &MessageState::Unknown),
            HarnessEvent::MessageSaved { ids } => {
                self.is_saved = true;
                for id in &ids {
                    if let Some(message) = self.message(id) {
                        message.is_saved = true;
                    }
                }
            }
            HarnessEvent::MessageWithdrawn { id } => {
                if let Some(message) = self.message(&id) {
                    message.state = match message.interrupt_asked {
                        true => MessageState::Interrupted,
                        false => MessageState::NotSent,
                    };
                }
            }
            HarnessEvent::ToolStart { id, .. } => {
                self.process.worked = true;
                if let Some(execution) = &mut self.process.execution {
                    execution.tools.insert(id);
                }
            }
            HarnessEvent::ToolEnd { id, .. } => {
                if let Some(execution) = &mut self.process.execution {
                    execution.tools.remove(&id);
                }
            }
            HarnessEvent::BackgroundChanged { running } => self.process.background = running,
            HarnessEvent::PermissionOpened {
                id,
                tool,
                detail,
                summary,
            } => {
                let (process, line) = (self.process.proc_num, self.process.read.line);
                self.process.permissions.push(Permission {
                    id: format!("{process}.{line}"),
                    harness_id: id,
                    tool,
                    detail,
                    summary,
                    opened_ms: at_ms,
                })
            }
            HarnessEvent::PermissionClosed { id, .. } => {
                self.process.permissions.retain(|it| it.harness_id != id)
            }
            HarnessEvent::PermissionRefused {
                tool,
                detail,
                summary,
                why,
                ..
            } => {
                self.refused(tool, detail, summary, RefusedBy::Cli, Some(why));
            }
            HarnessEvent::ExecutionCompleted { .. } => {
                self.end_execution(&MessageState::Answered);
                self.process.rested_ms = Some(ts_ms);
            }
            HarnessEvent::ExecutionCancelled { .. } => {
                self.end_execution(&MessageState::Interrupted)
            }
            HarnessEvent::ExecutionError { reason, detail, .. } => {
                let reason = match detail {
                    Some(detail) => format!("{reason}: {detail}"),
                    None => reason,
                };
                let has_any = self.in_execution().any(|it| it.is_saved);
                if self.process.execution.is_some() && !has_any {
                    self.on_open_assignment(|assignment| assignment.failure = Some(reason.clone()));
                }
                self.end_execution(&MessageState::Failed(reason));
            }
            HarnessEvent::ResponseCompleted {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
            } => {
                let read = input_tokens + cache_read_tokens + cache_write_tokens;
                self.context_tokens = Some(read + output_tokens);
            }
            HarnessEvent::HarnessExited {
                code,
                signal,
                error,
                ..
            } => {
                self.process.exit = Some(Exit {
                    code,
                    signal,
                    error,
                });
            }
            HarnessEvent::ConversationActive { native_id, active } => {
                match active {
                    true => self.process.active.insert(native_id),
                    false => self.process.active.remove(&native_id),
                };
            }
            HarnessEvent::ActivityKnown { is_known } => self.process.is_active_unsure = !is_known,
            // The daemon finds their threads, and the facts name those.
            HarnessEvent::ConversationHeld { .. }
            | HarnessEvent::ConversationShown { .. }
            | HarnessEvent::SubagentHeld { .. }
            | HarnessEvent::InstructionsHeld { .. }
            | HarnessEvent::Phase { .. }
            | HarnessEvent::Stream { .. }
            | HarnessEvent::UnknownMessage { .. }
            | HarnessEvent::Unknown => {}
        }
    }

    /// A TUI begins with its own thread's conversation on the screen.
    fn show_own(&mut self) {
        if let Some(native_id) = &self.native_id
            && self.process.is_tui()
            && self.process.shown.is_none()
        {
            self.process.show(Conversation {
                thread: self.handle.clone(),
                native_id: native_id.clone(),
            });
        }
    }

    /// One that wasn't saved before its execution failed may never have been read.
    fn end_execution(&mut self, state: &MessageState) {
        let failed = matches!(state, MessageState::Failed(_));
        self.is_saved |= !failed && self.process.execution.is_some();
        self.on_open_assignment(|assignment| {
            for message in &mut assignment.messages {
                if message.state == MessageState::InExecution {
                    message.is_saved |= !failed;
                    message.state = match message.is_saved {
                        true => state.clone(),
                        false => MessageState::Unknown,
                    };
                }
            }
        });
        self.process.execution = None;
        self.process.permissions.clear();
    }

    /// The process is gone, so what hasn't settled never will.
    fn settle(&mut self) {
        self.end_execution(&MessageState::Failed("process_exited".to_owned()));
        self.on_open_assignment(|assignment| {
            for message in &mut assignment.messages {
                message.state = match message.state {
                    MessageState::Sending => MessageState::Unknown,
                    MessageState::Waiting => MessageState::NotSent,
                    _ => continue,
                };
            }
        });
    }

    fn answer_permission(&mut self, id: &str, allow: bool, by: RefusedBy, why: Option<String>) {
        let Some(at) = self
            .process
            .permissions
            .iter()
            .position(|it| it.harness_id == id)
        else {
            return;
        };
        let permission = self.process.permissions.remove(at);
        if !allow {
            self.refused(
                permission.tool,
                permission.detail,
                permission.summary,
                by,
                why,
            );
        }
    }

    fn refused(
        &mut self,
        tool: String,
        detail: Value,
        summary: Option<String>,
        by: RefusedBy,
        why: Option<String>,
    ) {
        let detail = shortened(detail);
        let summary = summary.map(|text| match shortened(Value::String(text)) {
            Value::String(text) => text,
            _ => unreachable!(),
        });
        let refusal = RefusedTool {
            tool,
            by,
            detail,
            summary,
            why,
        };
        self.on_open_assignment(|assignment| assignment.refusals.push(refusal));
    }

    pub fn open_assignment(&self) -> Option<&Assignment> {
        self.assignments.last().filter(|it| it.outcome.is_none())
    }

    fn on_open_assignment(&mut self, change: impl FnOnce(&mut Assignment)) {
        let last = self.assignments.last_mut();
        last.filter(|it| it.outcome.is_none()).map(change);
    }

    fn message(&mut self, id: &str) -> Option<&mut Message> {
        let messages = &mut self.assignments.last_mut()?.messages;
        messages.iter_mut().find(|message| message.id == id)
    }

    fn set(&mut self, ids: &[String], state: &MessageState) {
        for id in ids {
            if let Some(message) = self.message(id) {
                message.state = state.clone();
            }
        }
    }

    /// The messages in the running execution.
    pub fn carried(&self) -> Vec<String> {
        self.in_execution().map(|it| it.id.clone()).collect()
    }

    fn in_execution(&self) -> impl Iterator<Item = &Message> {
        let messages = self
            .open_assignment()
            .map_or(&[][..], |assignment| &assignment.messages);
        let carried = |it: &&Message| it.state == MessageState::InExecution;
        messages.iter().filter(carried)
    }

    /// What an interrupt ends: the running execution, or else the next message. `None` between executions.
    pub fn interrupt_target(&self) -> Option<CommandKind> {
        let messages = &self.open_assignment()?.messages;
        let target = match &self.process.execution {
            Some(_) => self.carried().into_iter().next(),
            None => {
                let next = messages.iter().find(|it| !it.state.is_settled());
                Some(next?.id.clone())
            }
        };
        Some(CommandKind::Interrupt {
            target_message_id: target,
        })
    }

    /// Whether this process's CLI is to end: it has nothing left to do, or was cancelled. The server behind
    /// a TUI goes with the TUI.
    pub fn is_closing(&self, process: &ProcessState) -> bool {
        match process.is_tui() {
            true => process.exit.is_some(),
            false => process.cancelling || self.open_assignment().is_none(),
        }
    }

    /// Whether anything about it may still change by itself.
    pub fn is_alive(&self) -> bool {
        self.process.ended.is_none()
            || !self.moved_on.is_empty()
            || self.open_assignment().is_some()
            || self.cancel.is_some()
    }

    /// Whether another machine is still to be told something of it, though it is over here.
    pub fn owes(&self) -> bool {
        let owes_cancel = self.process.remote().is_some_and(|it| it.owes_cancel);
        owes_cancel || self.owed_reports().next().is_some()
    }

    fn report_is_taken(&mut self, assignment: &str, is_taken: bool) {
        let mut assignments = self.assignments.iter_mut();
        if let Some(it) = assignments.find(|it| it.id == assignment) {
            it.is_taken = is_taken;
        }
    }

    /// The machines that don't have the report yet of what has ended.
    pub fn owed_reports(&self) -> impl Iterator<Item = &str> {
        let ended = self.assignments.iter().filter(|it| it.outcome.is_some());
        ended.filter_map(|it| Some(it.untaken()?.machine.as_str()))
    }

    /// The start on another machine that this process answers, until it is over.
    pub fn runs_for(&self, proc_num: u32) -> Option<&ReportTo> {
        let open = self.open_assignment();
        open.filter(|it| it.proc_num == proc_num)?.report_to()
    }

    /// Whether the daemon has something to do for it, so that it stays in memory and the next daemon reads it.
    pub fn is_open(&self) -> bool {
        self.is_alive() || self.owes() || self.offers.open().next().is_some()
    }

    /// The ID of the next message to be journaled.
    pub fn next_id(&self) -> String {
        self.process.command_id(self.process.last_seq + 1)
    }

    /// The threads the assignment's report goes to, each once. Other callers have no journal to say what they got.
    pub fn owed_to(assignment: &Assignment) -> BTreeSet<&str> {
        let owed = assignment.messages.iter().filter(|message| message.owed);
        let owed = owed.map(|message| message.from.as_str());
        let joined = assignment.joined_there.iter().map(String::as_str);
        owed.chain(joined).filter(|it| is_handle(it)).collect()
    }

    /// This process's first command after `sent` that its log doesn't show as taken. Closing covers all
    /// others.
    pub fn next_command(&self, process: &ProcessState, sent: u64) -> Option<ShimCommand> {
        let sent = sent.max(process.read.taken);
        let (seq, kind) = if self.is_closing(process) {
            (process.last_seq + 1, CommandKind::Close)
        } else if sent < START {
            (START, CommandKind::Start)
        } else {
            let (seq, kind) = process.commands.range(sent + 1..).next()?;
            (*seq, kind.clone())
        };
        let id = process.command_id(seq);
        (seq > sent).then_some(ShimCommand { id, seq, kind })
    }

    /// The interrupt or close that its shim should be quick to take.
    pub fn urgent(&self, process: &ProcessState) -> Option<u64> {
        if self.is_closing(process) {
            let close = process.last_seq + 1;
            return (process.read.taken < close).then_some(close);
        }
        let is_interrupt = |kind: &CommandKind| matches!(kind, CommandKind::Interrupt { .. });
        let mut commands = process.commands.iter();
        commands
            .find(|(_, kind)| is_interrupt(kind))
            .map(|(seq, _)| *seq)
    }

    /// Since when it has had nothing to do though its assignment is open, if that is so and its CLI can be given
    /// something.
    pub fn idle_since(&self) -> Option<u64> {
        let process = &self.process;
        let assignment = self.open_assignment()?;
        let is_there = process.recipe().is_some()
            && process.ended.is_none()
            && process.exit.is_none()
            && !process.cancelling;
        let settled = assignment.messages.iter().all(|it| it.state.is_settled());
        let is_idle = is_there && settled && process.execution.is_none();
        process.rested_ms.filter(|_| is_idle)
    }

    /// When its agent is asked again about what it keeps the open assignment open for, if nothing else does.
    pub fn rearm_due(&self, holds: &[Debt]) -> Option<(u64, &Rearm)> {
        let assignment = self.open_assignment()?;
        let rearm = assignment.rearm.as_ref()?;
        let is_alone = holds.is_empty() && (assignment.waived || !self.process.background);
        let since = self.idle_since().filter(|_| is_alone)?;
        Some((
            since.saturating_add(rearm.idle_seconds.saturating_mul(1_000)),
            rearm,
        ))
    }

    /// How the open assignment ends now, if it does. `holds` are the reports that it waits for.
    pub fn ending(&self, holds: &[Debt]) -> Option<(Outcome, Option<String>)> {
        let assignment = self.open_assignment()?;
        // What a cancelled CLI still finished belongs in the report, so its log is read out first.
        // One that exited has a cause of death, known once it is cleaned up after.
        let ending = self.process.cancelling || self.process.exit.is_some();
        if ending && self.process.ended.is_none() {
            return None;
        }
        let is = |wanted: fn(&Message) -> bool| assignment.messages.iter().any(wanted);
        let answered = is(|it| it.state == MessageState::Answered);
        let interrupted = assignment.interrupted || is(|it| it.state == MessageState::Interrupted);
        let interrupt_counts = assignment.interrupted
            || is(|it| it.state == MessageState::Interrupted && it.owed)
            || (interrupted && !answered);
        let mut problems: Vec<String> = assignment.failure.iter().cloned().collect();
        // What it isn't asked to answer may be lost, unless it was woken for that. A CLI that takes no reports would
        // be given them again and again.
        let counts = |at: usize, it: &Message| {
            let is_refused = matches!(it.state, MessageState::Failed(_));
            at == 0
                || it.is_saved
                || match it.purpose {
                    Purpose::Request => true,
                    Purpose::Note => false,
                    Purpose::Reports => is_refused,
                }
        };
        let messages = assignment.messages.iter().enumerate();
        for (_, message) in messages.filter(|(at, it)| counts(*at, it)) {
            let problem = match &message.state {
                MessageState::Failed(reason) => reason.clone(),
                MessageState::Unknown => "nobody can tell if it read a message".to_owned(),
                MessageState::NotSent => "a message was not sent".to_owned(),
                _ => continue,
            };
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        let background = self.process.background && !assignment.waived;
        let is_kept_open = background || !holds.is_empty() || assignment.rearm.is_some();
        if let Some(end) = &self.process.ended {
            if end.cancelled {
                return Some((Outcome::Cancelled, Some("cancelled".to_owned())));
            }
            if is_kept_open && problems.is_empty() && !interrupted {
                let mut waited = Debt::spawns(holds);
                if background {
                    waited.push("a command of its own".to_owned());
                }
                waited.extend(assignment.rearm.iter().map(|it| it.reason.clone()));
                problems.push(format!("it was waiting for {}", waited.join(", ")));
            }
            if !problems.is_empty() {
                // Said by the cause already.
                problems.retain(|problem| problem != "process_exited");
                problems.insert(0, self.cause_of_death());
            }
        } else {
            let settled = assignment.messages.iter().all(|it| it.state.is_settled());
            let ends_early = !problems.is_empty() || interrupted;
            if self.process.execution.is_some() || !settled || (is_kept_open && !ends_early) {
                return None;
            }
        }
        if interrupt_counts {
            problems.insert(0, "interrupted".to_owned());
            return Some((Outcome::Cancelled, Some(problems.join("; "))));
        }
        if problems.is_empty() {
            return Some((Outcome::Ok, None));
        }
        Some((Outcome::Failed, Some(problems.join("; "))))
    }

    /// Whether a person drives its CLI. It has no assignments, and a shim only for a server behind it.
    pub fn is_chat(&self) -> bool {
        self.process.is_tui()
    }

    /// How a thread without assignments stands by its own last process, and why that didn't end well.
    pub fn status_of_process(&self) -> (Status, Option<String>) {
        let code = self.process.exit.as_ref().and_then(|exit| exit.code);
        match (&self.process.ended, code) {
            (None, _) => {
                let problem = match &self.process.server {
                    Some(Server::Ended(error)) => Some(server_ended(
                        "the server behind its TUI has ended, so the TUI can only be quit",
                        error.as_deref(),
                    )),
                    _ => None,
                };
                (Status::Running, problem)
            }
            (Some(end), _) if end.cancelled => (Status::Cancelled, None),
            (Some(_), Some(0)) => (Status::Ok, None),
            // Nobody saw how it exited, which is no failure.
            (Some(end), None) if end.error.is_none() && !self.process.is_exit_known() => {
                (Status::Ok, None)
            }
            (Some(_), _) => (Status::Failed, Some(self.cause_of_death())),
        }
    }

    fn cause_of_death(&self) -> String {
        let end = self
            .process
            .ended
            .as_ref()
            .and_then(|end| end.error.clone());
        let exit = self.process.exit.as_ref();
        if let Some(error) = exit.and_then(|exit| exit.error.clone()).or(end) {
            return error;
        }
        match exit.map_or((None, None), |exit| (exit.signal, exit.code)) {
            (Some(9), _) => "process_exited: the CLI was killed (signal 9). When nobody did that, the machine often ran out of memory".to_owned(),
            (Some(signal), _) => format!("process_exited: signal {signal} ended the CLI"),
            (None, Some(code)) => format!("process_exited: the CLI exited with code {code}"),
            (None, None) => "process_exited".to_owned(),
        }
    }

    pub fn status(&self, assignment: &Assignment) -> Status {
        match assignment.outcome {
            // Its own CLI may be gone, and one below it not yet.
            _ if self.cancel.is_some() && assignment.proc_num == self.process.proc_num => {
                Status::Cancelling
            }
            Some((Outcome::Ok, _)) => Status::Ok,
            Some((Outcome::Failed, _)) => Status::Failed,
            Some((Outcome::Cancelled, _)) => Status::Cancelled,
            None if self.process.cancelling => Status::Cancelling,
            None if self.process.execution.is_some() => Status::Running,
            None if self.process.remote().is_some_and(|it| it.handle.is_some()) => Status::Running,
            None if assignment.messages.iter().all(|it| it.state.is_settled()) => Status::Waiting,
            None => Status::Starting,
        }
    }

    pub fn undelivered(assignment: &Assignment) -> Vec<Undelivered> {
        let is_undelivered = |it: &&Message| {
            // Reports stay owed.
            it.is_from_someone()
                && !it.is_saved
                && !it.text_is_held
                && matches!(it.state, MessageState::Unknown | MessageState::NotSent)
        };
        let undelivered = assignment.messages.iter().filter(is_undelivered);
        let undelivered = undelivered.map(|it| Undelivered {
            message: it.id.clone(),
            from: it.from.clone(),
            text: it.text.clone(),
            unknown: it.state == MessageState::Unknown,
        });
        undelivered.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::places::Places;
    use meridian_engine::adapter::HarnessKind;

    fn entry(ts_ms: u64, facts: Vec<Fact>) -> Entry {
        Entry {
            ts_ms,
            request: None,
            process: None,
            log: None,
            facts,
        }
    }

    fn recipe(model: &str, effort: &str) -> Recipe {
        let places = Places {
            task_dir: PathBuf::from("/tmp"),
            cwd: PathBuf::from("/tmp"),
        };
        let limits = Limits {
            may_spawn: true,
            remaining_depth: 1,
            approval: Approval::Open,
        };
        Recipe {
            model: Some(model.to_owned()),
            harness_model: Some(model.to_owned()),
            effort: Some(effort.to_owned()),
            effort_override: Some(effort.to_owned()),
            ..Recipe::new(HarnessKind::Agy, LaunchMode::Contained, places, limits)
        }
    }

    #[test]
    fn failed_start_does_not_poison_recipe_to_go_on() {
        let mut state = State::default();
        state.apply(entry(
            1,
            vec![Fact::ProcessStarted {
                proc_num: 1,
                attempt_id: "a1".into(),
                recipe: Box::new(recipe("gemini-helium-medium", "medium")),
                instructions_changed: false,
            }],
        ));
        state.see(
            HarnessEvent::NativeBound {
                native_id: "conv-1".into(),
            },
            2,
            2,
        );
        state.apply(entry(3, vec![Fact::ProcessEnded(ProcessEnd::default())]));

        // A later continue with a conflicting effort fails at CLI startup.
        state.apply(entry(
            4,
            vec![Fact::ProcessStarted {
                proc_num: 2,
                attempt_id: "a2".into(),
                recipe: Box::new(recipe("gemini-helium-medium", "high")),
                instructions_changed: false,
            }],
        ));
        state.see(
            HarnessEvent::HarnessExited {
                code: Some(1),
                signal: None,
                killed: 0,
                error: Some("--model gemini-helium-medium conflicts with --effort=high".into()),
            },
            5,
            5,
        );
        state.apply(entry(6, vec![Fact::ProcessEnded(ProcessEnd::default())]));

        let next = state.recipe_to_go_on().unwrap();
        assert_eq!(next.effort.as_deref(), Some("medium"));
        assert_eq!(next.effort_override.as_deref(), Some("medium"));
        assert_eq!(state.model.as_deref(), Some("gemini-helium-medium"));
    }
}
