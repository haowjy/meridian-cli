//! `EngineCore` against the Quint model it was designed with (`specs/shim_engine.qnt`): over
//! generated conversations, next to the same model written here, and over histories that Quint made.

#[path = "support/simulated_cli.rs"]
mod simulated_cli;

use meridian_engine::adapter::Readiness;
use meridian_engine::core::{
    Action, CoreStep, EngineCore, Input, MessageState as Status, ProcessState,
};
use meridian_engine::events::HarnessEvent as Event;
use proptest::prelude::*;
use serde_json::Value;
use simulated_cli::{Cli, Move, moment};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// ---- Generated conversations ----

/// IDs come from a small pool, so that some are given twice and some interrupts name nothing.
const IDS: u8 = 12;

#[derive(Debug, Clone)]
enum Op {
    Open,
    Message {
        id: u8,
        may_join: bool,
    },
    Interrupt(Option<u8>),
    InterruptLatest,
    Answer {
        allow: bool,
    },
    AnswerNothing,
    Close,
    /// The CLI ended by itself, and what it wrote is still coming.
    Ended,
    Adapter(Readiness),
    Cli(Vec<Move>),
}

fn conversation() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        8 => (0..IDS, any::<bool>()).prop_map(|(id, may_join)| Op::Message { id, may_join }),
        2 => prop::option::of(0..IDS).prop_map(Op::Interrupt),
        2 => Just(Op::InterruptLatest),
        1 => any::<bool>().prop_map(|allow| Op::Answer { allow }),
        1 => Just(Op::AnswerNothing),
        2 => Just(Op::Adapter(Readiness::NotYet)),
        2 => Just(Op::Adapter(Readiness::Behind)),
        6 => Just(Op::Adapter(Readiness::Ready)),
        20 => moment().prop_map(Op::Cli),
    ];
    let ops = prop::collection::vec(op, 1..60);
    // It opens early, and its adapter is ready soon after. Most are never told to close, nor break.
    let end = || prop::option::weighted(0.3, 5..60_usize);
    (ops, 0..10_usize, 0..4_usize, end(), end(), end()).prop_map(
        |(mut ops, ready, open, close, ended, breaks)| {
            ops.insert(ready.min(ops.len()), Op::Adapter(Readiness::Ready));
            ops.insert(open.min(ops.len()), Op::Open);
            for (at, op) in [
                (close, Op::Close),
                (ended, Op::Ended),
                (breaks, Op::Adapter(Readiness::Never("broken".into()))),
            ] {
                if let Some(at) = at.filter(|at| *at < ops.len()) {
                    ops.insert(at, op);
                }
            }
            ops
        },
    )
}

#[derive(Debug)]
struct Mail {
    id: String,
    may_join: bool,
    status: Status,
    saved: bool,
    interrupted: Option<String>,
    /// By the running execution. The model leaves it out: there, a refused message may be offered again
    /// at once.
    refused: bool,
}

/// `Engine` in `shim_engine.qnt`, with the text and the IDs that it leaves out.
struct Model {
    can_join: bool,
    /// With a person. The Quint model doesn't know it yet.
    is_shared: bool,
    adapter: Readiness,
    process: ProcessState,
    mail: Vec<Mail>,
    active: bool,
    members: Vec<String>,
    began_alone: bool,
    interrupting: Option<String>,
    interrupt_sent: bool,
    /// Of the execution's text. A tool ends one.
    paragraphs: Vec<String>,
    permissions: BTreeSet<String>,
    /// Given and not sent, by the request.
    answers: BTreeMap<String, Action>,
    background: bool,
}

impl Model {
    fn new(can_join: bool, is_shared: bool) -> Self {
        Self {
            can_join,
            is_shared,
            adapter: Readiness::NotYet,
            process: ProcessState::Starting,
            mail: Vec::new(),
            active: false,
            members: Vec::new(),
            began_alone: false,
            interrupting: None,
            interrupt_sent: false,
            paragraphs: Vec::new(),
            permissions: BTreeSet::new(),
            answers: BTreeMap::new(),
            background: false,
        }
    }

    fn mail(&mut self, id: &str) -> Option<&mut Mail> {
        self.mail.iter_mut().find(|it| it.id == id)
    }

    fn with_status(&self, status: Status) -> Vec<String> {
        let mail = self.mail.iter().filter(|it| it.status == status);
        mail.map(|it| it.id.clone()).collect()
    }

    fn can_offer(&self, mail: &Mail) -> bool {
        self.process == ProcessState::Open
            && self.interrupting.is_none()
            && self.with_status(Status::Sending).is_empty()
            && mail.status == Status::Waiting
            && (!self.active || (self.can_join && mail.may_join && !mail.refused))
    }

    /// All that the core must say and do about this input.
    fn step(&mut self, input: &Input) -> CoreStep {
        let mut out = CoreStep::default();
        match input {
            Input::Opened => self.process = ProcessState::Open,
            Input::Message { id, may_join, .. } => {
                if self.mail(id).is_none() {
                    self.mail.push(Mail {
                        id: id.clone(),
                        may_join: *may_join,
                        status: Status::Waiting,
                        saved: false,
                        interrupted: None,
                        refused: false,
                    });
                }
            }
            Input::Interrupt {
                interrupt_id,
                target_message_id: None,
            } => {
                if self.began_alone {
                    self.interrupt_execution(interrupt_id);
                }
            }
            Input::Interrupt {
                interrupt_id,
                target_message_id: Some(id),
            } => match self.mail(id).map(|it| (it.status, it)) {
                Some((Status::Waiting, mail)) => {
                    mail.status = Status::Withdrawn;
                    out.events.push(Event::MessageWithdrawn { id: id.clone() });
                }
                Some((Status::Sending, mail)) => {
                    mail.interrupted.get_or_insert(interrupt_id.clone());
                }
                Some((Status::Started, _)) => self.interrupt_execution(interrupt_id),
                _ => {}
            },
            Input::Answer { id, allow, message } => {
                if self.permissions.contains(id) {
                    let (request, allow, message) = (id.clone(), *allow, message.clone());
                    let id = id.clone();
                    let answer = Action::Answer { id, allow, message };
                    self.answers.entry(request).or_insert(answer);
                }
            }
            Input::Close | Input::Ended => {
                if [ProcessState::Starting, ProcessState::Open].contains(&self.process) {
                    self.process = ProcessState::Closing;
                    if *input == Input::Close {
                        out.actions.push(Action::CloseStdin);
                    }
                }
            }
            Input::Events(events) => {
                for event in events {
                    self.event(event, &mut out);
                }
            }
        }
        match self.adapter {
            Readiness::Behind => self.interrupt_sent = false,
            _ => {
                out.actions
                    .extend(std::mem::take(&mut self.answers).into_values());
                if self.interrupting.is_some() && !self.interrupt_sent {
                    self.interrupt_sent = true;
                    out.actions.push(Action::Interrupt);
                }
            }
        }
        while let Some(at) = self.mail.iter().position(|it| self.can_offer(it)) {
            let id = self.mail[at].id.clone();
            match self.adapter.clone() {
                Readiness::Ready => {}
                Readiness::NotYet | Readiness::Behind => {
                    out.actions.push(Action::Prepare { id });
                    break;
                }
                Readiness::Never(reason) => {
                    self.mail[at].status = Status::Failed;
                    out.events.push(Event::MessageFailed { id, reason });
                    continue;
                }
            }
            self.mail[at].status = Status::Sending;
            out.events.push(Event::MessageSending { id: id.clone() });
            out.actions.push(Action::Send {
                text: text_of(&id),
                id,
                join_active: self.active,
            });
        }
        out
    }

    fn interrupt_execution(&mut self, interrupt_id: &str) {
        if self.interrupting.is_none() && !(self.is_shared && self.began_alone) {
            self.interrupting = Some(interrupt_id.to_owned());
        }
    }

    fn event(&mut self, event: &Event, out: &mut CoreStep) {
        let is_ours = self.active && !self.began_alone;
        match event {
            Event::PermissionOpened { .. } if self.is_shared && !is_ours => return,
            Event::PermissionClosed { id, .. } if !self.permissions.contains(id) => return,
            Event::HarnessExited { .. } => self.exit(out),
            Event::ExecutionCancelled { .. } => {
                let (interrupt_id, text) = (self.interrupting.clone(), self.said());
                out.events
                    .push(Event::ExecutionCancelled { interrupt_id, text });
            }
            Event::ExecutionError {
                reason,
                detail,
                text,
            } => out.events.push(Event::ExecutionError {
                reason: reason.clone(),
                detail: detail.clone(),
                text: match self.said() {
                    said if said.is_empty() => text.clone(),
                    said => said,
                },
            }),
            _ => out.events.push(event.clone()),
        }
        match event {
            Event::ExecutionStarted { message_ids } | Event::ExecutionJoined { message_ids } => {
                if !self.active {
                    self.active = true;
                    self.began_alone = message_ids.is_empty();
                }
                for id in message_ids {
                    let mail = self.mail(id).unwrap();
                    mail.status = Status::Started;
                    let interrupted = mail.interrupted.clone();
                    self.members.push(id.clone());
                    if let Some(interrupt_id) = interrupted {
                        self.interrupt_execution(&interrupt_id);
                    }
                }
            }
            Event::ExecutionCompleted { .. } | Event::ExecutionCancelled { .. } => {
                self.end_execution(true);
            }
            Event::ExecutionError { .. } => self.end_execution(false),
            Event::MessageSaved { ids } => {
                for id in ids {
                    self.mail(id).unwrap().saved = true;
                }
            }
            Event::MessageRefused { id } => {
                let active = self.active;
                let mail = self.mail(id).unwrap();
                if mail.interrupted.is_some() {
                    mail.status = Status::Withdrawn;
                    out.events.push(Event::MessageWithdrawn { id: id.clone() });
                } else {
                    mail.status = Status::Waiting;
                    mail.refused = active;
                }
            }
            Event::MessageFailed { id, .. } => self.mail(id).unwrap().status = Status::Failed,
            Event::MessageUnknown { id } => self.mail(id).unwrap().status = Status::Unknown,
            Event::Stream {
                text,
                reasoning: false,
            } => match self.paragraphs.last_mut() {
                Some(last) => last.push_str(text),
                None => self.paragraphs.push(text.clone()),
            },
            Event::ToolStart { .. } => {
                if self.paragraphs.last().is_some_and(|it| !it.is_empty()) {
                    self.paragraphs.push(String::new());
                }
            }
            Event::PermissionOpened { id, .. } => {
                self.permissions.insert(id.clone());
            }
            Event::PermissionClosed { id, .. } => {
                self.permissions.remove(id);
                self.answers.remove(id);
            }
            Event::BackgroundChanged { running } => self.background = *running,
            _ => {}
        }
    }

    fn said(&self) -> String {
        let said = self.paragraphs.iter().filter(|it| !it.is_empty());
        said.cloned().collect::<Vec<_>>().join("\n\n")
    }

    /// `proves` that the CLI has what the execution carried.
    fn end_execution(&mut self, proves: bool) {
        for id in std::mem::take(&mut self.members) {
            let mail = self.mail(&id).unwrap();
            mail.saved |= proves;
            mail.status = match mail.saved {
                true => Status::Ended,
                false => Status::Unknown,
            };
        }
        for mail in &mut self.mail {
            mail.refused = false;
        }
        self.active = false;
        self.began_alone = false;
        self.interrupting = None;
        self.interrupt_sent = false;
        self.paragraphs.clear();
    }

    /// As `finishMail` in `shim_protocol.qnt`, so that nothing stays open.
    fn exit(&mut self, out: &mut CoreStep) {
        self.answers.clear();
        for id in std::mem::take(&mut self.permissions) {
            let decision = "withdrawn".into();
            out.events.push(Event::PermissionClosed { id, decision });
        }
        for mail in &mut self.mail {
            let id = mail.id.clone();
            match mail.status {
                Status::Sending => {
                    mail.status = Status::Unknown;
                    out.events.push(Event::MessageUnknown { id });
                }
                Status::Waiting => match self.adapter.clone() {
                    Readiness::Never(reason) => {
                        mail.status = Status::Failed;
                        out.events.push(Event::MessageFailed { id, reason });
                    }
                    _ => {
                        mail.status = Status::Withdrawn;
                        out.events.push(Event::MessageWithdrawn { id });
                    }
                },
                _ => {}
            }
        }
        if self.active {
            out.events.push(Event::ExecutionError {
                reason: "process_exited".into(),
                detail: None,
                text: self.said(),
            });
            self.end_execution(false);
        }
        out.events.push(Event::HarnessExited {
            code: None,
            signal: Some(9),
            killed: 0,
            error: None,
        });
        self.process = ProcessState::None;
        self.background = false;
    }
}

fn text_of(id: &str) -> String {
    format!("text of {id}")
}

fn statuses(core: &EngineCore) -> Vec<(&str, Status, bool)> {
    let messages = core.messages.iter();
    messages
        .map(|it| (it.id.as_str(), it.state, it.is_saved))
        .collect()
}

struct Conversation {
    core: EngineCore,
    model: Model,
    /// Fed what the core reported and nothing else, as a reader of the log is.
    reader: EngineCore,
    cli: Cli,
    /// The adapter was behind since the last interrupt went out.
    was_behind: bool,
    /// So that every interrupt has an ID of its own, and an execution's end shows which one counted.
    inputs: u32,
}

impl Conversation {
    fn new(can_join: bool, is_shared: bool, questions_end_with_execution: bool) -> Self {
        let mut core = EngineCore::new(can_join, None);
        core.is_shared = is_shared;
        Self {
            core,
            model: Model::new(can_join, is_shared),
            reader: EngineCore::new(can_join, None),
            cli: Cli::new(questions_end_with_execution),
            was_behind: false,
            inputs: 0,
        }
    }

    fn run(&mut self, op: Op) -> Result<(), TestCaseError> {
        self.inputs += 1;
        let id = |number: u8| format!("m{number}");
        let interrupt = |target_message_id| Input::Interrupt {
            interrupt_id: format!("interrupt-{}", self.inputs),
            target_message_id,
        };
        let mut next = Some(match op {
            Op::Open => Input::Opened,
            Op::Message { id: number, .. } if self.model.mail(&id(number)).is_some() => {
                Input::Message {
                    id: id(number),
                    text: "another text".into(),
                    may_join: true,
                }
            }
            Op::Message {
                id: number,
                may_join,
            } => Input::Message {
                text: text_of(&id(number)),
                id: id(number),
                may_join,
            },
            Op::Interrupt(target) => interrupt(target.map(id)),
            Op::InterruptLatest => interrupt(self.core.messages.last().map(|it| it.id.clone())),
            Op::Answer { allow } => Input::Answer {
                id: self.core.permissions.first().cloned().unwrap_or_default(),
                allow,
                message: None,
            },
            Op::AnswerNothing => Input::Answer {
                id: "never asked".into(),
                allow: true,
                message: None,
            },
            Op::Close => Input::Close,
            Op::Ended => Input::Ended,
            Op::Adapter(readiness) => {
                // One that broke stays so.
                if !matches!(self.model.adapter, Readiness::Never(_)) {
                    self.model.adapter = readiness;
                }
                Input::Events(Vec::new())
            }
            Op::Cli(moves) => Input::Events(self.cli.act(&moves)),
        });
        while let Some(input) = next.take() {
            let step = self.step(input)?;
            let replies = step.actions.iter().filter_map(|it| self.cli.receive(it));
            let replies: Vec<_> = replies.collect();
            next = (!replies.is_empty()).then_some(Input::Events(replies));
        }
        Ok(())
    }

    fn step(&mut self, input: Input) -> Result<CoreStep, TestCaseError> {
        let interrupting_before = self
            .core
            .execution
            .as_ref()
            .is_some_and(|it| it.interrupting);
        let expected = self.model.step(&input);
        if let Input::Message { .. } = input {
            // It never opens, so it sends nothing.
            prop_assert_eq!(
                self.reader.step(input.clone(), &Readiness::Ready),
                CoreStep::default()
            );
        }
        let step = self.core.step(input, &self.model.adapter);
        prop_assert_eq!(&step, &expected);
        for event in &step.events {
            self.reader.apply(event);
        }
        self.check_state()?;
        self.check_actions(&step, interrupting_before)?;
        self.was_behind &= !step.actions.contains(&Action::Interrupt);
        self.was_behind |= self.model.adapter == Readiness::Behind;
        Ok(step)
    }

    fn check_state(&self) -> Result<(), TestCaseError> {
        let (core, model) = (&self.core, &self.model);
        let expected: Vec<_> = model
            .mail
            .iter()
            .map(|it| (it.id.as_str(), it.status, it.saved))
            .collect();
        prop_assert_eq!(statuses(core), expected);
        prop_assert_eq!(core.process, model.process);
        prop_assert_eq!(&core.permissions, &model.permissions);
        prop_assert_eq!(core.background_running, model.background);
        prop_assert_eq!(core.execution.is_some(), model.active);
        if let Some(execution) = &core.execution {
            prop_assert_eq!(&execution.message_ids, &model.members);
            prop_assert_eq!(execution.began_alone, model.began_alone);
            prop_assert_eq!(&execution.interrupt_id, &model.interrupting);
            prop_assert_eq!(execution.interrupting, model.interrupting.is_some());
            prop_assert_eq!(&execution.said.text, &model.said());
        }
        prop_assert!(model.with_status(Status::Sending).len() <= 1);
        prop_assert_eq!(model.with_status(Status::Started), {
            let mut members = model.members.clone();
            members.sort_by_key(|id| model.mail.iter().position(|it| it.id == *id));
            members
        });
        if core.process == ProcessState::None {
            prop_assert!(core.is_idle() && core.permissions.is_empty());
        }

        let reader = &self.reader;
        prop_assert_eq!(statuses(reader), statuses(core));
        prop_assert_eq!(&reader.permissions, &core.permissions);
        prop_assert_eq!(reader.background_running, core.background_running);
        let carried = |core: &EngineCore| {
            let execution = core.execution.as_ref()?;
            Some((
                execution.message_ids.clone(),
                execution.began_alone,
                execution.said.clone(),
            ))
        };
        prop_assert_eq!(carried(reader), carried(core));
        prop_assert_eq!(
            reader.process == ProcessState::None,
            core.process == ProcessState::None
        );
        Ok(())
    }

    /// What may never be asked of a CLI, whatever the model says.
    fn check_actions(&self, step: &CoreStep, interrupted: bool) -> Result<(), TestCaseError> {
        let ended = step.events.iter().any(|it| {
            matches!(
                it,
                Event::ExecutionCompleted { .. }
                    | Event::ExecutionCancelled { .. }
                    | Event::ExecutionError { .. }
            )
        });
        let is_behind = self.model.adapter == Readiness::Behind;
        for action in &step.actions {
            match action {
                Action::Send {
                    id, join_active, ..
                } => {
                    let message = self.core.message(id).unwrap();
                    let execution = self.core.execution.as_ref();
                    prop_assert_eq!(self.core.process, ProcessState::Open);
                    prop_assert_eq!(&self.model.adapter, &Readiness::Ready);
                    prop_assert_eq!(message.state, Status::Sending);
                    prop_assert!(execution.is_none_or(|it| !it.interrupting));
                    prop_assert_eq!(*join_active, execution.is_some());
                    prop_assert!(!join_active || (self.model.can_join && message.may_join));
                }
                Action::Interrupt => {
                    let execution = self.core.execution.as_ref();
                    let is_wanted = execution.is_some_and(|it| {
                        it.interrupting && !(self.model.is_shared && it.began_alone)
                    });
                    prop_assert!(is_wanted, "an interrupt of nothing, or of a person's");
                    prop_assert!(
                        !interrupted || ended || self.was_behind,
                        "an execution was interrupted twice"
                    );
                    prop_assert!(!is_behind, "an interrupt while the adapter is behind");
                }
                Action::Answer { .. } => {
                    prop_assert!(!is_behind, "an answer while the adapter is behind");
                }
                Action::Prepare { .. } | Action::CloseStdin => {}
            }
        }
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn the_core_does_what_the_model_says(
        can_join in any::<bool>(),
        is_shared in any::<bool>(),
        questions_end_with_execution in any::<bool>(),
        ops in conversation(),
    ) {
        let mut conversation = Conversation::new(can_join, is_shared, questions_end_with_execution);
        for op in ops {
            conversation.run(op)?;
            // A shim leaves then.
            if conversation.cli.exited {
                break;
            }
        }
    }
}

// ---- Histories that Quint made ----

/// Undo the Informal Trace Format's wrapping, but for maps, which become lists of pairs.
fn plain(value: &Value) -> Value {
    if let Some(number) = value.get("#bigint") {
        return number.as_str().unwrap().parse::<i64>().unwrap().into();
    }
    if let Some(items) = ["#map", "#set", "#tup"].iter().find_map(|it| value.get(it)) {
        return plain(items);
    }
    match value {
        Value::Array(items) => items.iter().map(plain).collect(),
        Value::Object(fields) => {
            let fields = fields.iter();
            fields.map(|(name, it)| (name.clone(), plain(it))).collect()
        }
        _ => value.clone(),
    }
}

fn pairs(map: &Value) -> impl Iterator<Item = (i64, &Value)> {
    let pairs = map.as_array().unwrap().iter();
    pairs.map(|pair| (pair[0].as_i64().unwrap(), &pair[1]))
}

/// One attempt, taken in twice: by a core that decides what follows, as the shim's does, and by one
/// that reads what the first reported.
struct Replay {
    core: EngineCore,
    reader: EngineCore,
}

const QUESTION: &str = "the one open question";

impl Replay {
    fn step(&mut self, input: Input) {
        let step = self.core.step(input, &Readiness::Ready);
        for event in &step.events {
            self.reader.apply(event);
        }
    }

    fn take(&mut self, commands: &[Value], line: &Value) {
        let (tag, value) = (line["tag"].as_str().unwrap(), &line["value"]);
        let id = || value.to_string();
        // -1 stands for no message.
        let ids = || Vec::from_iter((*value != -1).then(id));
        let event = match tag {
            "Taken" => return,
            "Applied" => {
                let command = &commands[value.as_u64().unwrap() as usize];
                return self.command(id(), command);
            }
            "MessageSending" => Event::MessageSending { id: id() },
            "MessageRefused" => Event::MessageRefused { id: id() },
            "MessageFailed" => Event::MessageFailed {
                id: id(),
                reason: String::new(),
            },
            "MessageUnknown" => Event::MessageUnknown { id: id() },
            "MessageSaved" => Event::MessageSaved { ids: ids() },
            "MessageWithdrawn" => Event::MessageWithdrawn { id: id() },
            "ExecutionStarted" => Event::ExecutionStarted { message_ids: ids() },
            "ExecutionJoined" => Event::ExecutionJoined { message_ids: ids() },
            "ExecutionEnded" => {
                // The model closes it with the execution. Here the adapter says so first.
                if self.core.permissions.contains(QUESTION) {
                    self.step(Input::Events(vec![closed()]));
                }
                let text = String::new();
                match value["tag"].as_str().unwrap() {
                    "Completed" => Event::ExecutionCompleted { text },
                    "Cancelled" => Event::ExecutionCancelled {
                        interrupt_id: None,
                        text,
                    },
                    "ProcessExited" => Event::ExecutionError {
                        reason: "process_exited".into(),
                        detail: None,
                        text,
                    },
                    outcome => panic!("the model has a new outcome: {outcome}"),
                }
            }
            "Stream" => Event::Stream {
                text: "text".into(),
                reasoning: false,
            },
            "PermissionOpened" => Event::PermissionOpened {
                id: QUESTION.into(),
                tool: "Bash".into(),
                detail: Value::Null,
            },
            "PermissionClosed" => closed(),
            "Background" => Event::BackgroundChanged {
                running: value.as_bool().unwrap(),
            },
            "CheckWork" => Event::ToolStart {
                id: "tool".into(),
                name: "Bash".into(),
            },
            "Unfamiliar" => Event::UnknownMessage {
                kind: "new".into(),
                raw_preview: String::new(),
            },
            "Exited" => Event::HarnessExited {
                code: Some(0),
                signal: None,
                killed: 0,
                error: None,
            },
            tag => panic!("the model has a new event: {tag}"),
        };
        self.step(Input::Events(vec![event]));
    }

    fn command(&mut self, id: String, command: &Value) {
        let value = &command["value"];
        let input = match command["tag"].as_str().unwrap() {
            // A core that never opens sends nothing by itself: when to is in the model's log.
            "Start" => return,
            "Give" => {
                let input = Input::Message {
                    id,
                    text: "text".into(),
                    may_join: value["mayJoin"].as_bool().unwrap(),
                };
                self.reader.step(input.clone(), &Readiness::Ready);
                input
            }
            // Its effect is an event of its own in the log.
            "Answer" => return,
            "Interrupt" => Input::Interrupt {
                interrupt_id: id,
                target_message_id: (*value != -1).then(|| value.to_string()),
            },
            "Close" => Input::Close,
            tag => panic!("the model has a new command: {tag}"),
        };
        self.step(input);
    }

    fn check(&self, engine: &Value, history: &str) {
        let flag = |name: &str| engine[name].as_bool().unwrap();
        let mail: BTreeMap<_, _> = pairs(&engine["mail"])
            .map(|(id, mail)| {
                let status = mail["status"]["tag"].as_str().unwrap();
                let saved = mail["saved"].as_bool().unwrap();
                (id.to_string(), (status.to_owned(), saved))
            })
            .collect();
        let members = engine["members"].as_array().unwrap().iter();
        let members: BTreeSet<_> = members.map(Value::to_string).collect();
        for core in [&self.core, &self.reader] {
            let messages = core.messages.iter();
            let messages: BTreeMap<_, _> = messages
                .map(|it| (it.id.clone(), (format!("{:?}", it.state), it.is_saved)))
                .collect();
            assert_eq!(messages, mail, "mail: {history}");
            let execution = core.execution.clone();
            assert_eq!(execution.is_some(), flag("active"), "active: {history}");
            let execution = execution.unwrap_or_default();
            assert_eq!(
                BTreeSet::from_iter(execution.message_ids),
                members,
                "members: {history}"
            );
            assert_eq!(
                execution.began_alone,
                flag("beganAlone"),
                "beganAlone: {history}"
            );
            let asks = !core.permissions.is_empty();
            assert_eq!(asks, flag("permission"), "permission: {history}");
            let exited = core.process == ProcessState::None;
            assert_eq!(exited, flag("exited"), "exited: {history}");
            // A dead CLI's work is over for the core. The model keeps it for the assignment's outcome.
            let works = flag("background") && !exited;
            assert_eq!(core.background_running, works, "background: {history}");
        }
        // These two are the first core's alone: neither is in the log.
        let interrupting = self
            .core
            .execution
            .as_ref()
            .is_some_and(|it| it.interrupting);
        assert_eq!(
            interrupting,
            flag("interrupting"),
            "interrupting: {history}"
        );
        let closing = self.core.process == ProcessState::Closing;
        let expected = flag("closing") && !flag("exited");
        assert_eq!(closing, expected, "closing: {history}");
    }
}

fn closed() -> Event {
    Event::PermissionClosed {
        id: QUESTION.into(),
        decision: "withdrawn".into(),
    }
}

/// Replays every attempt in every state of a trace, and returns how many it had.
fn replay_trace(path: &Path) -> usize {
    let trace: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut replayed = 0;
    for (at, state) in trace["states"].as_array().unwrap().iter().enumerate() {
        for (attempt, it) in pairs(&plain(&state["s"]["attempts"])) {
            let log = it["log"].as_array().unwrap();
            if log.is_empty() {
                continue;
            }
            let mut replay = Replay {
                core: EngineCore::new(true, None),
                reader: EngineCore::new(true, None),
            };
            for line in log {
                replay.take(it["commands"].as_array().unwrap(), line);
            }
            let history = format!("{} state {at}, attempt {attempt}", path.display());
            replay.check(&it["engine"], &history);
            replayed += 1;
        }
    }
    replayed
}

/// The checked-in traces, or those in `QUINT_ITF_DIR` (`fixtures/README.md` says how to make either).
#[test]
fn the_core_ends_where_quint_says() {
    let directory = std::env::var_os("QUINT_ITF_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/quint"),
        PathBuf::from,
    );
    let files = std::fs::read_dir(&directory).unwrap();
    let mut replayed = 0;
    for path in files.map(|it| it.unwrap().path()) {
        if path.to_string_lossy().ends_with(".itf.json") {
            replayed += replay_trace(&path);
        }
    }
    assert!(replayed > 0, "no trace in {}", directory.display());
}
