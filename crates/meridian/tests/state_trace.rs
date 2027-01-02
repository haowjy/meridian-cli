//! The daemon's state over generated lives of one thread: a real `EngineCore` stands in for the
//! shim, its events reach the state through a log, and all the rest through a journal. No processes,
//! no files.

#[path = "../../meridian-engine/tests/support/simulated_cli.rs"]
mod simulated_cli;

use meridian::daemon::held::HeldMessage;
use meridian::daemon::offers::ChatOffer;
use meridian::daemon::receipts::Receipts;
use meridian::daemon::state::{
    Debt, Entry, Fact, Message, MessageState, Outcome, Position, ProcessEnd, Purpose, Rearm,
    Recipe, State, first_message_id,
};
use meridian::limits::Limits;
use meridian::places::Places;
use meridian::wire::Fate;
use meridian::wire::{CommandKind, Status};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::Readiness;
use meridian_engine::adapter::{Approval, HarnessKind};
use meridian_engine::core::{EngineCore, Input, MessageState as Told, ProcessState};
use meridian_engine::events::HarnessEvent as Event;
use proptest::prelude::*;
use serde_json::json;
use simulated_cli::{Cli, Move, moment};
use std::collections::BTreeSet;

const THREAD: &str = "t1";

#[derive(Debug, Clone)]
enum Op {
    /// A first message, or one to a thread whose CLI is gone.
    Start {
        owed: bool,
    },
    Authorize,
    Message {
        may_join: bool,
        owed: bool,
    },
    Interrupt,
    Answer {
        allow: bool,
    },
    Waive,
    /// Its agent keeps it open, or is asked about that.
    Rearm {
        asked: bool,
    },
    /// What it is owed and isn't on its way: one report, or both.
    Report {
        both: bool,
    },
    /// The answer to a wait takes them instead.
    Wait {
        both: bool,
    },
    /// The client says that it printed the answer, or is gone.
    Printed {
        confirmed: bool,
    },
    /// A message is held for it.
    Hold,
    /// A chat that shows it is offered what waits for it, with none of the reports or up to both.
    Offer {
        reports: Option<bool>,
    },
    /// A chat's client says what became of the offer that was made this many before the last, perhaps once more.
    Say {
        back: usize,
        fate: Fate,
    },
    Cancel,
    /// The next command goes to the shim, which takes it.
    Send,
    Cli(Vec<Move>),
    /// The shim is killed, and its CLI is seen to by whoever cleans up.
    ShimDies,
    /// The daemon reads this many lines of the log.
    Read(usize),
    /// The CLI is proved gone.
    EndProcess,
    /// What follows from how things stand.
    FollowUp {
        holding: bool,
    },
    Restart,
}

fn life() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        2 => any::<bool>().prop_map(|owed| Op::Start { owed }),
        3 => Just(Op::Authorize),
        5 => any::<(bool, bool)>().prop_map(|(may_join, owed)| Op::Message { may_join, owed }),
        2 => Just(Op::Interrupt),
        2 => any::<bool>().prop_map(|allow| Op::Answer { allow }),
        1 => Just(Op::Waive),
        1 => any::<bool>().prop_map(|asked| Op::Rearm { asked }),
        3 => any::<bool>().prop_map(|both| Op::Report { both }),
        1 => any::<bool>().prop_map(|both| Op::Wait { both }),
        2 => any::<bool>().prop_map(|confirmed| Op::Printed { confirmed }),
        2 => Just(Op::Hold),
        2 => any::<Option<bool>>().prop_map(|reports| Op::Offer { reports }),
        3 => (0..3_usize, fate()).prop_map(|(back, fate)| Op::Say { back, fate }),
        1 => Just(Op::Cancel),
        12 => Just(Op::Send),
        14 => moment().prop_map(Op::Cli),
        1 => Just(Op::ShimDies),
        12 => (1..12_usize).prop_map(Op::Read),
        3 => Just(Op::EndProcess),
        4 => any::<bool>().prop_map(|holding| Op::FollowUp { holding }),
        1 => Just(Op::Restart),
    ];
    prop::collection::vec(op, 1..90).prop_map(|mut ops| {
        ops.splice(0..0, [Op::Start { owed: true }, Op::Authorize]);
        ops
    })
}

fn fate() -> impl Strategy<Value = Fate> {
    prop_oneof![
        Just(Fate::Arrived),
        Just(Fate::NotArrived),
        Just(Fate::Unknown)
    ]
}

/// What a chat was offered, and what its client said of it so far.
struct Offered {
    id: String,
    debts: Vec<Debt>,
    held: Vec<String>,
    said: Vec<Fate>,
}

enum Logged {
    Taken(u64),
    Harness(Event),
}

struct World {
    state: State,
    journal: Vec<String>,
    clock: u64,
    /// The last command sent on the daemon's present connection.
    sent: u64,
    /// Requests whose answer is on its way to the CLI. For the core they are still open.
    answered: BTreeSet<String>,
    offers: Vec<Offered>,

    // Of the last process alone.
    log: Vec<Logged>,
    core: EngineCore,
    cli: Cli,
    shim_lives: bool,
    taken: BTreeSet<u64>,
}

impl World {
    fn new() -> Self {
        Self {
            state: State::default(),
            journal: Vec::new(),
            clock: 0,
            sent: 0,
            answered: BTreeSet::new(),
            offers: Vec::new(),
            log: Vec::new(),
            core: EngineCore::new(true, None),
            cli: Cli::new(true),
            shim_lives: false,
            taken: BTreeSet::new(),
        }
    }

    fn record(&mut self, facts: Vec<Fact>) {
        self.append(None, facts);
    }

    fn append(&mut self, log: Option<Position>, facts: Vec<Fact>) {
        self.clock += 1;
        let entry = Entry {
            ts_ms: self.clock,
            log,
            request: None,
            process: None,
            facts,
        };
        self.journal.push(serde_json::to_string(&entry).unwrap());
        self.state.apply(entry);
    }

    fn message(&self, id: String, may_join: bool, owed: bool) -> Fact {
        let (from, text) = ("t0".to_owned(), format!("text of {id}"));
        let notice = owed.then(|| "from another agent".to_owned());
        let purpose = match owed {
            true => Purpose::Request,
            false => Purpose::Note,
        };
        Fact::Message(Message::new(
            id, from, purpose, owed, text, notice, may_join,
        ))
    }

    /// A process of the thread's that isn't proved gone.
    fn runs(&self) -> bool {
        self.state.process.runs.is_some() && self.state.process.ended.is_none()
    }

    /// As the daemon finds them for either.
    fn owed(&self, both: bool, is_due: fn(&Receipts, &Debt) -> bool) -> Vec<Debt> {
        let debts = [debt(), other_debt()];
        let debts = debts.into_iter().take(1 + usize::from(both));
        debts
            .filter(|it| is_due(&self.state.receipts, it))
            .collect()
    }

    fn has_read_all(&self) -> bool {
        self.state.process.read.line == self.log.len() as u64
    }

    /// Does nothing when the daemon, or whatever does it, couldn't at this moment.
    fn run(&mut self, op: Op, can_join: bool) {
        match op {
            Op::Start { owed } => {
                let state = &self.state;
                if self.runs() || state.open_assignment().is_some() || state.cancel.is_some() {
                    return;
                }
                let proc_num = state.process.proc_num + 1;
                let attempt_id = format!("{THREAD}-{proc_num}");
                let message = self.message(first_message_id(&attempt_id), true, owed);
                let started = Fact::ProcessStarted {
                    proc_num,
                    attempt_id,
                    recipe: Box::new(recipe()),
                    instructions_changed: false,
                };
                self.record(vec![started, message]);
                self.sent = 0;
                self.answered.clear();
                self.log.clear();
                self.core = EngineCore::new(can_join, None);
                self.cli = Cli::new(true);
                self.shim_lives = true;
                self.taken.clear();
            }
            Op::Authorize => {
                if self.runs() && !self.state.process.authorized && !self.state.process.cancelling {
                    let build = "1".to_owned();
                    self.record(vec![Fact::CliAuthorized { build }]);
                }
            }
            Op::Message { may_join, owed } => {
                if self.runs() && !self.state.is_closing(&self.state.process) {
                    let message = self.message(self.state.next_id(), may_join, owed);
                    self.record(vec![message]);
                }
            }
            Op::Interrupt => {
                if !self.state.is_closing(&self.state.process) {
                    let command = self.state.interrupt_target();
                    let interrupt = command.map(|command| Fact::Command { command });
                    self.record(vec![interrupt.unwrap_or(Fact::AssignmentInterrupted)]);
                }
            }
            Op::Answer { allow } => {
                let Some(asked) = self.state.process.permissions.first() else {
                    return;
                };
                let request_id = asked.harness_id.clone();
                self.answered.insert(request_id.clone());
                let command = CommandKind::Answer {
                    request_id,
                    allow,
                    message: None,
                    unattended: false,
                };
                self.record(vec![Fact::Command { command }]);
            }
            Op::Waive => {
                if self.state.open_assignment().is_some() {
                    let debts = vec![debt()];
                    self.record(vec![Fact::AssignmentWaived { debts }]);
                }
            }
            Op::Rearm { asked } => {
                let rearm = (!asked).then(|| Rearm {
                    reason: "CI".to_owned(),
                    idle_seconds: 270,
                });
                self.record(vec![Fact::AssignmentKeptOpen { rearm }]);
            }
            Op::Report { both } => {
                let is_due = |receipts: &Receipts, debt: &Debt| {
                    receipts.keeps_open(debt) && receipts.is_free(debt)
                };
                let reports = self.owed(both, is_due);
                if self.runs() && self.state.open_assignment().is_some() && !reports.is_empty() {
                    let id = self.state.next_id();
                    let message = Message::of_reports(id, reports, "reports".to_owned());
                    self.record(vec![Fact::Message(message)]);
                }
            }
            Op::Wait { both } => {
                let debts = self.owed(both, Receipts::is_free);
                if !debts.is_empty() {
                    let id = format!("wait.{}", self.clock);
                    self.record(vec![Fact::ReportsGiven {
                        id,
                        debts,
                        offer: None,
                    }]);
                }
            }
            Op::Printed { confirmed } => {
                let open = self.state.receipts.open_intents();
                let wait = open.map(str::to_owned).find(|it| it.starts_with("wait."));
                let Some(id) = wait else {
                    return;
                };
                self.record(vec![match confirmed {
                    true => Fact::ReportsConfirmed { id },
                    false => Fact::ReportsLost {
                        id,
                        never_arrived: false,
                    },
                }]);
            }
            Op::Hold => {
                let id = self.state.held.next_id();
                let from = "t0".to_owned();
                let (introduction, text) = ("from t0".to_owned(), format!("text of {id}"));
                let held = HeldMessage::new(id, from, introduction, text, true);
                self.record(vec![Fact::MessageHeld(held)]);
            }
            Op::Offer { reports } => {
                let is_ready = |receipts: &Receipts, debt: &Debt| {
                    receipts.keeps_open(debt) && receipts.is_free(debt)
                };
                let debts = reports.map(|both| self.owed(both, is_ready));
                let debts = debts.unwrap_or_default();
                let (held, _) = self.state.held.for_chat();
                let id = format!("{THREAD}.offer{}", self.offers.len());
                let offer = ChatOffer {
                    thread: "t9".to_owned(),
                    proc_num: 1,
                    native_id: "native".to_owned(),
                    held: held.clone(),
                };
                self.record(vec![Fact::ReportsGiven {
                    id: id.clone(),
                    debts: debts.clone(),
                    offer: Some(offer),
                }]);
                let said = Vec::new();
                self.offers.push(Offered {
                    id,
                    debts,
                    held,
                    said,
                });
            }
            Op::Say { back, fate } => {
                let Some(offered) = self.offers.iter_mut().rev().nth(back) else {
                    return;
                };
                let id = offered.id.clone();
                // Whatever else is said of one that is settled isn't journaled.
                if self.state.offers.get(&id).is_none() {
                    return;
                }
                offered.said.push(fate);
                self.record(vec![match fate {
                    Fate::Arrived => Fact::ReportsConfirmed { id },
                    fate => Fact::ReportsLost {
                        id,
                        never_arrived: fate == Fate::NotArrived,
                    },
                }]);
            }
            Op::Cancel => {
                if self.runs() && self.state.cancel.is_none() {
                    let covers = vec![(THREAD.to_owned(), self.state.process.proc_num)];
                    self.record(vec![Fact::CancelRequested { covers }]);
                    mark_cancelled(&mut self.state);
                }
            }
            Op::Send => self.send(),
            Op::Cli(moves) => {
                if self.shim_lives && self.core.process != ProcessState::Starting {
                    let events = self.cli.act(&moves);
                    self.shim_steps(Input::Events(events));
                    self.shim_lives = !self.cli.exited;
                }
            }
            Op::ShimDies => self.shim_lives = false,
            Op::Read(lines) => {
                for _ in 0..lines {
                    self.read_line();
                }
            }
            Op::EndProcess => {
                if self.runs() && !self.shim_lives && self.has_read_all() {
                    let end = ProcessEnd {
                        cancelled: self.state.process.cancelling,
                        ..ProcessEnd::default()
                    };
                    self.record(vec![Fact::ProcessEnded(end)]);
                }
            }
            Op::FollowUp { holding } => {
                let holds = Vec::from_iter(holding.then(debt));
                let holds: Vec<_> = holds
                    .into_iter()
                    .filter(|it| self.state.receipts.keeps_open(it))
                    .collect();
                if let Some((outcome, reason)) = self.state.ending(&holds) {
                    let running = Debt::spawns(&holds);
                    self.record(vec![Fact::AssignmentEnded {
                        outcome,
                        reason,
                        running,
                    }]);
                }
                if self.state.cancel.is_some() && self.state.process.ended.is_some() {
                    self.record(vec![Fact::CancelCompleted]);
                }
            }
            Op::Restart => {
                self.state = self.recovered();
                self.sent = 0;
            }
        }
    }

    fn send(&mut self) {
        if !self.shim_lives || !self.state.process.authorized {
            return;
        }
        let Some(command) = self.state.next_command(&self.state.process, self.sent) else {
            return;
        };
        self.sent = command.seq;
        // A new connection may bring one again that the log didn't show as taken yet.
        if !self.taken.insert(command.seq) {
            return;
        }
        self.log.push(Logged::Taken(command.seq));
        let id = command.id;
        let input = match command.kind {
            CommandKind::Start => Input::Opened,
            CommandKind::Message { text, may_join } => Input::Message { id, text, may_join },
            CommandKind::Answer {
                request_id: id,
                allow,
                message,
                ..
            } => Input::Answer { id, allow, message },
            CommandKind::Interrupt { target_message_id } => Input::Interrupt {
                interrupt_id: id,
                target_message_id,
            },
            CommandKind::Close if self.core.process == ProcessState::Starting => {
                self.shim_lives = false;
                Input::Events(self.cli.act(&[Move::Exit]))
            }
            CommandKind::Close => Input::Close,
        };
        self.shim_steps(input);
    }

    fn shim_steps(&mut self, input: Input) {
        let mut next = Some(input);
        while let Some(input) = next.take() {
            let step = self.core.step(input, &Readiness::Ready);
            self.log
                .extend(step.events.into_iter().map(Logged::Harness));
            let replies = step.actions.iter().filter_map(|it| self.cli.receive(it));
            let replies: Vec<_> = replies.collect();
            next = (!replies.is_empty()).then_some(Input::Events(replies));
        }
    }

    /// As `Thread::take_in` does it.
    fn read_line(&mut self) {
        let read = self.state.process.read;
        let Some(line) = self.log.get(read.line as usize).filter(|_| self.runs()) else {
            return;
        };
        let position = after(read, line);
        match line {
            Logged::Harness(event) if is_kept(event) => {
                let event = event.clone();
                self.append(Some(position), vec![Fact::Log { event, at_ms: None }]);
            }
            line => skim(&mut self.state, position, line),
        }
        assert_eq!(self.state.process.read, position);
    }

    /// What a new daemon makes of the journal, and of the lines after the last one it names.
    fn recovered(&self) -> State {
        let mut state = State::default();
        for line in &self.journal {
            state.apply(serde_json::from_str(line).unwrap());
        }
        mark_cancelled(&mut state);
        let known = state.process.read.line as usize..self.state.process.read.line as usize;
        for line in &self.log[known] {
            let position = after(state.process.read, line);
            skim(&mut state, position, line);
        }
        state
    }

    fn check(&self) -> Result<(), TestCaseError> {
        prop_assert_eq!(
            view(&self.recovered(), self.sent),
            view(&self.state, self.sent)
        );
        self.check_commands()?;
        self.check_ending()?;
        self.check_reports()?;
        self.check_offers()?;
        if self.runs() && self.has_read_all() {
            self.check_lockstep()?;
        }
        Ok(())
    }

    fn check_commands(&self) -> Result<(), TestCaseError> {
        let state = &self.state;
        let taken = state.process.read.taken;
        let last = last_seq(state);
        for sent in 0..=last + 2 {
            let from = sent.max(taken);
            let next = state.next_command(&state.process, sent);
            let expected = match state.is_closing(&state.process) {
                true => (from <= last).then_some(last + 1),
                // One after another, so that none is passed over.
                false => (from < last).then_some(from + 1),
            };
            prop_assert_eq!(next.as_ref().map(|it| it.seq), expected);
            let Some(next) = next else { continue };
            prop_assert_eq!(
                next.id,
                format!("{}.{}", state.process.attempt_id, next.seq)
            );
            let closes = matches!(next.kind, CommandKind::Close);
            prop_assert_eq!(closes, state.is_closing(&state.process));
            prop_assert_eq!(
                matches!(next.kind, CommandKind::Start),
                !closes && next.seq == 1
            );
        }
        let urgent = state.urgent(&state.process);
        prop_assert!(urgent.is_none_or(|seq| seq > taken && seq <= last + 1));
        if state.is_closing(&state.process) {
            prop_assert_eq!(urgent, (taken <= last).then_some(last + 1));
        }
        Ok(())
    }

    /// A report that may have reached it, or still may, is sent once more and no third time.
    fn check_reports(&self) -> Result<(), TestCaseError> {
        let assignments = self.state.assignments.iter();
        let messages: Vec<_> = assignments.flat_map(|it| &it.messages).collect();
        for debt in [debt(), other_debt()] {
            let with_it = messages.iter().filter(|it| it.reports.contains(&debt));
            let may_have_it = with_it.filter(|it| {
                let is_unsettled = !it.state.is_settled();
                it.is_saved || is_unsettled || it.state == MessageState::Unknown
            });
            let offered = self.offers.iter().filter(|it| it.debts.contains(&debt));
            // The last word counts: that it didn't arrive may be proved after nobody could tell.
            let offered = offered.filter(|it| it.said.last() != Some(&Fate::NotArrived));
            let may_have_it = may_have_it.count() + offered.count();
            prop_assert!(may_have_it <= 2);
            let receipts = &self.state.receipts;
            let is_coming = receipts.is_on_its_way(&debt) || receipts.is_free(&debt);
            prop_assert!(!receipts.keeps_open(&debt) || is_coming);
        }
        let open = self.state.receipts.open_intents();
        let is_settled = |id: &str| {
            let message = messages.iter().find(|it| it.id == id);
            message.is_some_and(|it| it.is_saved || it.state.is_settled())
        };
        prop_assert_eq!(open.filter(|it| is_settled(it)).count(), 0);
        Ok(())
    }

    /// What was in an offer is over only once it arrived, waits again once it didn't, and until then goes nowhere else.
    fn check_offers(&self) -> Result<(), TestCaseError> {
        let state = &self.state;
        for Offered {
            id,
            debts,
            held,
            said,
        } in &self.offers
        {
            let is_open = state.offers.open().any(|it| it.0 == id);
            prop_assert_eq!(is_open, said.is_empty());
            prop_assert_eq!(is_open, state.receipts.open_intents().any(|it| it == id));
            prop_assert!(!is_open || state.is_open());
            let is_known = state.offers.get(id).is_some();
            prop_assert_eq!(is_known, matches!(said[..], [] | [Fate::Unknown]));
            let has_arrived = said.last() == Some(&Fate::Arrived);
            for debt in debts {
                prop_assert!(!is_open || !state.receipts.is_free(debt));
                prop_assert!(!has_arrived || state.receipts.is_over(debt));
                let is_unsure = said.last() == Some(&Fate::Unknown);
                let is_over = state.receipts.is_over(debt);
                prop_assert!(!is_unsure || is_over || state.receipts.may_have_arrived(debt));
            }
            let listed: Vec<_> = state.held.listed().map(|it| &it.id).collect();
            let sendable = held.iter().filter(|it| state.held.named(it).is_some());
            match said.last() {
                None => prop_assert!(held.iter().all(|it| !listed.contains(&it))),
                Some(Fate::Arrived) => prop_assert!(held.iter().all(|it| !listed.contains(&it))),
                Some(Fate::Unknown) => prop_assert_eq!(sendable.count(), 0),
                Some(Fate::NotArrived) => {}
            }
        }
        Ok(())
    }

    fn check_ending(&self) -> Result<(), TestCaseError> {
        let state = &self.state;
        let process = &state.process;
        prop_assert_eq!(
            state.is_closing(&state.process),
            process.cancelling || state.open_assignment().is_none()
        );
        for assignment in &state.assignments {
            if assignment.proc_num < process.proc_num {
                // Whoever asked for it is told how it went, whatever the thread does since.
                prop_assert!(state.status(assignment).is_over());
            } else if state.cancel.is_some() {
                prop_assert_eq!(state.status(assignment), Status::Cancelling);
            }
        }
        if process.ended.is_some() {
            prop_assert!(process.execution.is_none() && process.permissions.is_empty());
            prop_assert!(!process.cancelling);
        }
        let Some(assignment) = state.open_assignment() else {
            return Ok(());
        };
        let unsettled = assignment.messages.iter().any(|it| {
            matches!(
                it.state,
                MessageState::Waiting | MessageState::Sending | MessageState::InExecution
            )
        });
        prop_assert!(!assignment.waived || !state.receipts.keeps_open(&debt()));
        for holding in [vec![], vec![debt()]] {
            let ending = state.ending(&holding);
            if process.ended.is_some() {
                prop_assert!(!unsettled && ending.is_some());
                continue;
            }
            if process.cancelling || process.exit.is_some() {
                prop_assert!(ending.is_none());
            }
            if let Some((outcome, _)) = ending {
                prop_assert!(process.execution.is_none() && !unsettled);
                let background = process.background && !assignment.waived;
                let held = background || !holding.is_empty() || assignment.rearm.is_some();
                // An interrupt ends one that still waits, even when all it interrupted was a note.
                let interrupted = assignment.messages.iter();
                let interrupted = interrupted.filter(|it| it.state == MessageState::Interrupted);
                prop_assert!(!held || outcome != Outcome::Ok || interrupted.count() > 0);
            }
        }
        Ok(())
    }

    /// Once it has read all of the log, the daemon knows what the shim does.
    fn check_lockstep(&self) -> Result<(), TestCaseError> {
        let (state, core) = (&self.state, &self.core);
        let known = state
            .assignments
            .iter()
            .flat_map(|assignment| &assignment.messages);
        let mut told = 0;
        for message in known {
            let Some(entry) = core.message(&message.id) else {
                let of_this_process = message.id.starts_with(&state.process.attempt_id);
                prop_assert!(!of_this_process || message.state == MessageState::Waiting);
                continue;
            };
            told += 1;
            let same = match entry.state {
                Told::Waiting => message.state == MessageState::Waiting,
                Told::Sending => message.state == MessageState::Sending,
                Told::Started => message.state == MessageState::InExecution,
                Told::Unknown => message.state == MessageState::Unknown,
                Told::Failed => matches!(message.state, MessageState::Failed(_)),
                Told::Withdrawn => {
                    matches!(
                        message.state,
                        MessageState::Interrupted | MessageState::NotSent
                    )
                }
                Told::Ended => matches!(
                    message.state,
                    MessageState::Answered | MessageState::Interrupted | MessageState::Failed(_)
                ),
            };
            prop_assert!(same, "{:?} is {:?}", entry, message.state);
            prop_assert_eq!(entry.is_saved, message.is_saved);
        }
        prop_assert_eq!(told, core.messages.len());
        // In the order they were sent there, and joined it here.
        let execution = core.execution.as_ref();
        let carried = BTreeSet::from_iter(state.carried());
        let members = execution.map_or(&[][..], |execution| &execution.message_ids);
        prop_assert_eq!(carried, BTreeSet::from_iter(members.iter().cloned()));
        prop_assert_eq!(state.process.execution.is_some(), execution.is_some());
        let asks: BTreeSet<_> = permissions(state).collect();
        let open = core.permissions.difference(&self.answered);
        prop_assert_eq!(asks, open.cloned().collect::<BTreeSet<_>>());
        let exited = core.process == ProcessState::None;
        prop_assert_eq!(state.process.exit.is_some(), exited);
        // The core's is over with its CLI. The daemon keeps it: the assignment was waiting for that work.
        if !exited {
            prop_assert_eq!(state.process.background, core.background_running);
        }
        Ok(())
    }
}

/// The report of another thread that this one may wait for.
fn debt() -> Debt {
    Debt {
        spawn: "t2".to_owned(),
        assignment: "t2-1.2".to_owned(),
    }
}

fn other_debt() -> Debt {
    Debt {
        spawn: "t3".to_owned(),
        assignment: "t3-1.2".to_owned(),
    }
}

fn recipe() -> Recipe {
    let mode = LaunchMode::Contained;
    Recipe::new(
        HarnessKind::Fake,
        mode,
        Places {
            task_dir: "/work".into(),
            cwd: "/work".into(),
            task_dir_gone: false,
        },
        Limits {
            may_spawn: true,
            remaining_depth: 1,
            approval: Approval::Open,
        },
    )
}

/// As `Daemon::mark_cancelled`. It isn't in the journal by itself.
fn mark_cancelled(state: &mut State) {
    let process = (THREAD.to_owned(), state.process.proc_num);
    let covered = state
        .cancel
        .as_ref()
        .is_some_and(|it| it.contains(&process));
    if covered && state.process.ended.is_none() {
        state.process.cancelling = true;
    }
}

fn after(read: Position, line: &Logged) -> Position {
    Position {
        line: read.line + 1,
        offset: read.offset + 100,
        taken: match line {
            Logged::Taken(seq) => read.taken.max(*seq),
            Logged::Harness(_) => read.taken,
        },
    }
}

/// Take in a line that the journal doesn't get.
fn skim(state: &mut State, position: Position, line: &Logged) {
    state.advance(position);
    if let Logged::Harness(event) = line {
        assert!(!is_kept(event), "the journal should name {event:?}");
        state.see(event.clone(), 0, 0);
    }
}

fn is_kept(event: &Event) -> bool {
    !matches!(
        event,
        Event::Stream { .. } | Event::ToolStart { .. } | Event::UnknownMessage { .. }
    )
}

fn last_seq(state: &State) -> u64 {
    let next = state.next_id();
    next.rsplit_once('.').unwrap().1.parse::<u64>().unwrap() - 1
}

fn permissions(state: &State) -> impl Iterator<Item = String> {
    state
        .process
        .permissions
        .iter()
        .map(|it| it.harness_id.clone())
}

/// All that the daemon would say and do.
fn view(state: &State, sent: u64) -> String {
    let assignments = state.assignments.iter().map(|assignment| {
        let messages = assignment
            .messages
            .iter()
            .map(|it| (&it.id, &it.state, it.is_saved));
        (
            state.status(assignment),
            messages.collect::<Vec<_>>(),
            State::undelivered(assignment),
            (
                &assignment.refusals,
                &assignment.outcome,
                assignment.waived,
                &assignment.rearm,
            ),
        )
    });
    let held = state.held.listed();
    let held = held.map(|it| {
        (
            &it.id,
            it.state().may_have_arrived,
            state.held.named(&it.id).is_some(),
        )
    });
    format!(
        "{:#?}",
        (
            assignments.collect::<Vec<_>>(),
            (
                [state.ending(&[]), state.ending(&[debt()])],
                [debt(), other_debt()].map(|it| {
                    let receipts = &state.receipts;
                    let is_free = receipts.is_free(&it);
                    (
                        receipts.keeps_open(&it),
                        is_free,
                        receipts.may_have_arrived(&it),
                    )
                }),
            ),
            [
                state.next_command(&state.process, 0),
                state.next_command(&state.process, sent)
            ],
            (
                state.urgent(&state.process),
                state.interrupt_target(),
                state.carried()
            ),
            (
                state.is_closing(&state.process),
                state.is_open(),
                last_seq(state)
            ),
            (state.process.read, state.process.background),
            permissions(state).collect::<Vec<_>>(),
            (&state.offers, held.collect::<Vec<_>>()),
        )
    )
}

/// The thread was refused something last, which any fact that means something here would settle.
#[test]
fn what_a_later_build_wrote_changes_nothing_and_what_is_damaged_is_no_such_thing() {
    let read = |line: serde_json::Value| serde_json::from_value::<Entry>(line);
    let refusal = json!({"type": "request.refused", "op": "spawn.create", "target": null, "reason": "no", "count": 1});
    let mut world = World::new();
    world.run(Op::Start { owed: true }, true);
    world.record(vec![serde_json::from_value(refusal).unwrap()]);
    let event = json!({"type": "from.the.future", "ids": ["t1-1.2"]});
    for facts in [
        json!([{"type": "from.the.future", "handle": "p9", "proc_num": 7}]),
        json!([{"type": "log", "event": event, "at_ms": 5}]),
    ] {
        let before = format!("{:?}", world.state);
        let line = json!({"ts_ms": 9_999, "facts": facts, "mood": "good"});
        world.state.apply(read(line).unwrap());
        // Every line is counted: an import doesn't replace a journal that has one of somebody else's.
        world.state.lines -= 1;
        assert_eq!(format!("{:?}", world.state), before);
    }
    // It counts with what it doesn't know left out.
    let known = json!({"type": "work.changed", "work_dir_name": "w", "since": "today"});
    let line = json!({"ts_ms": 9_999, "facts": [{"type": "from.the.future"}, known]});
    world.state.apply(read(line).unwrap());
    assert_eq!(world.state.work_dir_name.as_deref(), Some("w"));
    assert!(world.state.last_refusal.is_none() && world.state.updated_ms == 9_999);

    for damaged in [
        json!({"ts_ms": 1, "facts": [{"type": "cli.authorized"}]}),
        json!({"ts_ms": 1, "facts": [{"no": "type"}]}),
        json!({"facts": []}),
    ] {
        assert!(read(damaged.clone()).is_err(), "{damaged}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn the_state_follows_the_shim_and_survives_any_restart(
        can_join in any::<bool>(),
        ops in life(),
    ) {
        let mut world = World::new();
        for op in ops {
            world.run(op, can_join);
            world.check()?;
        }
    }
}
