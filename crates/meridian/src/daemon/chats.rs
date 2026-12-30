//! The clients of people's chats, which say when something could be given there and what became of it: Meridian's plugin inside
//! the CLI, or the shim of the server that its TUI talks to.
//!
//! **A client is as live as its connection**, and what it says is only of its own process. What must outlast it is in the
//! journal of the conversation ([`super::offers`]). So a client that comes back is asked what this daemon can't know.
//!
//! **Which conversation a chat shows, no word of the client says**: the CLI's hook reports it (`chat.report_conversation`), or
//! the server's log has it (`HarnessEvent::ConversationShown`). A word for another one gets nothing, and what the person is to
//! see names the one that it is for.
//!
//! **While a client is asked what became of an offer, no report that was in it is offered again**
//! ([`Daemon::in_question`]). The proof may be about to come. Its answer, its end, or another conversation on its screen
//! takes the question away. A person's prompt doesn't wait for that, and a `spawn wait` gets the report all the same.

use super::courier::until;
use super::openings::{Opening, OpeningKind, Taker};
use super::permissions::Asking;
use super::state::{Conversation, Debt, Fact, Idle, ProcessState};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::refused;
use crate::platform::ServerStream;
use crate::transport::Connection;
use crate::wire::{
    Awaited, ChatAnswer, ChatReports, ChatWord, ClientResponse, Fate, HeldUp, ShimOf, ThreadList,
    ThreadSummary, now_ms,
};
use meridian_engine::adapter::ChatClient;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

/// A thread and the number of its process: the one whose TUI the client is in.
pub type Process = (String, u32);

/// What a chat is given, once it is in the journal.
pub struct Given {
    pub offer: String,
    pub text: String,
    /// The line about it for the person.
    pub shown: String,
}

struct Ready {
    id: String,
    native_id: String,
    since_ms: u64,
}

/// What may start a turn there now, by the client's word.
enum Turn {
    /// One is under way, or the client hasn't said yet or can't tell.
    Works,
    /// None is under way, and the person is at the box.
    Rests,
    /// Only the person's prompt, in this conversation.
    Waits {
        native_id: String,
        why: HeldUp,
    },
    Ready(Ready),
}

struct Client {
    number: u64,
    answers: UnboundedSender<ChatAnswer>,
    turn: Turn,
    /// The conversation to which its CLI takes nothing, whatever goes on there, until the client says otherwise.
    refuses: Option<String>,
    /// The conversation on its screen, whose thread this keeps in memory.
    shows: Option<(Conversation, Shared)>,
    /// The offers it was sent or asked about since it shows that one. It says by itself what it learns of them. Those of its
    /// own process may be to another.
    knows: BTreeSet<String>,
    /// Those of them that it was asked about and hasn't answered.
    asked: BTreeSet<String>,
    /// What it was told that its person is asked for, and in which conversation.
    asks_person: (Option<String>, Vec<Asking>),
}

#[derive(Default)]
pub struct Chats {
    clients: RefCell<BTreeMap<Process, Client>>,
    last: Cell<u64>,
}

impl Chats {
    /// Where one that is ready can be given something for this conversation.
    pub fn opening(&self, handle: &str) -> Option<Opening> {
        let clients = self.clients.borrow();
        clients.iter().find_map(|(process, client)| {
            let Turn::Ready(ready) = &client.turn else {
                return None;
            };
            let (shown, _) = client.shows.as_ref()?;
            let is_it = shown.thread == handle
                && shown.native_id == ready.native_id
                && client.refuses.as_ref() != Some(&ready.native_id);
            is_it.then(|| Opening {
                kind: OpeningKind::Idle {
                    since_ms: ready.since_ms,
                },
                process: process.clone(),
                taker: Taker::Chat {
                    word: ready.id.clone(),
                },
            })
        })
    }

    /// When the first of the requests is over that this one's person is asked.
    fn next_over(&self, process: &Process) -> Option<Instant> {
        let clients = self.clients.borrow();
        let over = clients.get(process)?.asks_person.1.first()?.until_ms();
        Some(Instant::now() + Duration::from_millis(over.saturating_sub(now_ms())))
    }

    pub fn has_client(&self, process: &Process) -> bool {
        self.clients.borrow().contains_key(process)
    }

    /// The offers to this conversation of which one that shows it is still to say what became of them.
    fn asked_of(&self, handle: &str) -> BTreeSet<String> {
        let clients = self.clients.borrow();
        let showing = clients.values().filter(|it| it.shows(handle).is_some());
        showing.flat_map(|it| it.asked.iter().cloned()).collect()
    }

    /// Whether the client of this chat says that a turn is under way, or hasn't said otherwise.
    pub fn is_at_work(&self, process: &Process) -> bool {
        let clients = self.clients.borrow();
        let client = clients.get(process);
        client.is_some_and(|it| matches!(it.turn, Turn::Works))
    }

    /// Why this chat's client can't be given anything there now.
    fn why_not(&self, process: &Process, handle: &str) -> Option<HeldUp> {
        let clients = self.clients.borrow();
        let client = clients.get(process)?;
        let is_shown = |it: &String| {
            client
                .shows(handle)
                .is_some_and(|shown| shown.native_id == *it)
        };
        match (&client.refuses, &client.turn) {
            (Some(native_id), _) if is_shown(native_id) => Some(HeldUp::NotWithThisCli),
            (_, Turn::Waits { native_id, why }) if is_shown(native_id) => Some(*why),
            _ => None,
        }
    }

    /// It is given this offer for one of its words, so it isn't ready any more.
    pub fn send_offer(&self, process: &Process, to: &str, given: Given) {
        if let Some(client) = self.clients.borrow_mut().get_mut(process) {
            client.turn = Turn::Works;
            client.knows.insert(given.offer.clone());
            let Given { offer, text, shown } = given;
            client.answer(ChatAnswer::Offer {
                to: to.to_owned(),
                offer,
                text,
                shown: Some(shown),
            });
        }
    }
}

impl Client {
    /// This thread's conversation, if it is the one on the screen.
    fn shows(&self, handle: &str) -> Option<&Conversation> {
        let shown = self.shows.as_ref().map(|it| &it.0);
        shown.filter(|it| it.thread == handle)
    }

    /// Once its connection is gone, nobody reads it.
    fn answer(&self, answer: ChatAnswer) {
        let _ = self.answers.send(answer);
    }
}

/// However its connection ends, the client is gone.
struct Present {
    daemon: Rc<Daemon>,
    process: Process,
    number: u64,
}

impl Drop for Present {
    fn drop(&mut self) {
        let mut clients = self.daemon.chats.clients.borrow_mut();
        // A newer one may have taken its place.
        if clients.get(&self.process).map(|it| it.number) == Some(self.number) {
            clients.remove(&self.process);
        }
    }
}

impl Daemon {
    /// The chat whose server this shim runs, or which this program was allowed to start ([`ChatClient`]). The token would be no
    /// proof: what the agent runs has it. One that is followed from inside its TUI is spoken for by nobody else, whatever they know
    /// ([`Daemon::own_tui`]).
    pub fn chat_of_shim(&self, shim: &ShimOf) -> io::Result<(Shared, u32)> {
        let ShimOf {
            thread_handle,
            proc_num,
            shim_key,
        } = shim;
        let refused = || refused("not the shim of a chat of ours");
        if !self.key.is_shim_key(shim_key, thread_handle, *proc_num) {
            return Err(refused());
        }
        let thread = self.thread(thread_handle)?;
        let is_its_own = {
            let state = &thread.borrow().state;
            state
                .running_process(*proc_num)
                .and_then(ProcessState::chat_client)
                .is_some_and(|it| it != ChatClient::InTheTui)
        };
        if !is_its_own {
            return Err(refused());
        }
        Ok((thread, *proc_num))
    }

    /// For as long as the client stays.
    pub async fn follow_chat(
        self: &Rc<Self>,
        chat: io::Result<(Shared, u32)>,
        mut connection: Connection<ServerStream>,
    ) -> io::Result<()> {
        let process = match chat {
            Ok((thread, proc_num)) => (thread.borrow().handle.clone(), proc_num),
            Err(error) => return connection.send(&super::refusal(&error)).await,
        };
        connection.send(&ClientResponse::Done).await?;
        let (present, mut answers) = self.welcome(process);
        self.follow_up();
        loop {
            tokio::select! {
                // What it says may be about what it was just sent.
                biased;
                Some(answer) = answers.recv() => {
                    connection.send(&answer).await?;
                    if matches!(answer, ChatAnswer::Refused { .. }) {
                        return Ok(());
                    }
                }
                word = connection.receive::<ChatWord>() => match word {
                    Ok(Some(word)) => self.take_word(&present.process, word),
                    Ok(None) => return Ok(()),
                    Err(error) => {
                        let message = format!("this daemon can't read that: {error}");
                        return connection.send(&ChatAnswer::Refused { message }).await;
                    }
                },
                () = until(self.chats.next_over(&present.process)) => self.follow_up(),
            }
        }
    }

    /// What the agent of a chat's conversation is still owed. Absent for any other thread.
    pub fn chat_reports(&self, thread: &Thread) -> io::Result<Option<ChatReports>> {
        let held_up = self.held_up(thread);
        if held_up == Some(HeldUp::NotOpen) && !thread.state.is_chat() {
            return Ok(None);
        }
        let receipts = &thread.state.receipts;
        let owed = self.all_owed_to(&thread.state)?;
        let in_question = self.in_question(thread);
        let those = |is_it: &dyn Fn(&Debt) -> bool| {
            let ready = owed.iter().filter(|it| it.ready_ms.is_some());
            let those = ready.map(|it| &it.debt).filter(|it| is_it(it));
            those.map(Awaited::from).collect()
        };
        Ok(Some(ChatReports {
            come_by_themselves: held_up.is_none_or(HeldUp::is_idle),
            held_up,
            ready: those(&|it| {
                receipts.is_free(it) && receipts.keeps_open(it) && !in_question.contains(it)
            }),
            on_their_way: those(&|it| receipts.is_on_its_way(it)),
        }))
    }

    /// Why nothing can start a turn now in a conversation that belongs into a chat, if so. One that works isn't held up.
    pub fn held_up(&self, thread: &Thread) -> Option<HeldUp> {
        let handle = &thread.handle;
        match self.shown_in(handle) {
            None => Some(HeldUp::NotOpen),
            Some(_) if self.is_shared(handle) => Some(HeldUp::OpenTwice),
            Some(chat) if !self.chats.has_client(&chat) => Some(HeldUp::NoClient),
            Some(chat) => self.chats.why_not(&chat, handle),
        }
    }

    /// The reports of which the client that has this conversation is still to say whether they arrived in an earlier offer.
    pub fn in_question(&self, thread: &Thread) -> BTreeSet<Debt> {
        let asked = self.chats.asked_of(&thread.handle).into_iter();
        asked
            .flat_map(|it| thread.state.receipts.debts_of(&it).to_vec())
            .collect()
    }

    /// To a list, for the chats of this machine.
    pub fn add_chat_reports(&self, list: &mut ThreadList) -> io::Result<()> {
        let is_own_chat = |it: &&mut ThreadSummary| it.kind == "chat" && it.machine.is_none();
        for row in list.threads.iter_mut().filter(is_own_chat) {
            row.chat_reports = self.chat_reports(&self.thread(&row.handle)?.borrow())?;
            // The journal has only the ends of turns.
            let shown_in = self.shown_in(&row.handle);
            if shown_in.is_some_and(|it| self.chats.is_at_work(&it)) {
                row.idle = None;
            }
        }
        Ok(())
    }

    fn welcome(self: &Rc<Self>, process: Process) -> (Present, UnboundedReceiver<ChatAnswer>) {
        let (sender, answers) = unbounded_channel();
        self.chats.last.update(|it| it + 1);
        let number = self.chats.last.get();
        let client = Client {
            number,
            answers: sender,
            turn: Turn::Works,
            refuses: None,
            shows: None,
            knows: BTreeSet::new(),
            asked: BTreeSet::new(),
            asks_person: (None, Vec::new()),
        };
        let mut clients = self.chats.clients.borrow_mut();
        if let Some(older) = clients.insert(process.clone(), client) {
            let message = "another client of this chat has taken its place".to_owned();
            older.answer(ChatAnswer::Refused { message });
        }
        let present = Present {
            daemon: self.clone(),
            process,
            number,
        };
        (present, answers)
    }

    /// Brings up to date which conversation each chat has on its screen, and asks its client about the offers to that one
    /// that nobody could tell of, and about every open one of its own process. An offer that was lost on its way would
    /// otherwise stay open for as long as that chat shows something else.
    pub fn look_at_chats(&self, note: &dyn Fn(&str, &io::Error)) {
        if self.chats.clients.borrow().is_empty() {
            return;
        }
        let mut open = Vec::new();
        for thread in self.in_memory() {
            let offers = &thread.borrow().state.offers;
            open.extend(offers.open().map(|(id, it)| (id.to_owned(), it.clone())));
        }
        for (process, client) in self.chats.clients.borrow_mut().iter_mut() {
            let shown = self.threads.borrow().get(&process.0).and_then(|it| {
                let state = &it.borrow().state;
                state.running_process(process.1)?.shown.clone()
            });
            let now = shown.as_ref().map(|it| it.native_id.as_str());
            if client.shows.as_ref().map(|it| it.0.native_id.as_str()) != now {
                client.knows.clear();
                client.asked.clear();
            }
            client.shows = shown.and_then(|shown| match self.thread(&shown.thread) {
                Ok(thread) => Some((shown, thread)),
                Err(error) => {
                    note(&shown.thread, &error);
                    None
                }
            });
            let mut asks = BTreeMap::<(String, bool), Vec<String>>::new();
            if let Some((shown, thread)) = &client.shows {
                let thread = thread.borrow();
                let uncertain = thread.state.offers.uncertain().map(str::to_owned);
                asks.insert((shown.native_id.clone(), false), uncertain.collect());
            }
            for (id, offer) in open.iter().filter(|(_, it)| it.is_with(process)) {
                let offers = asks.entry((offer.native_id.clone(), true)).or_default();
                offers.push(id.clone());
            }
            for ((native_id, yours), mut offers) in asks {
                offers.retain(|it| client.knows.insert(it.clone()));
                if !offers.is_empty() {
                    client.asked.extend(offers.iter().cloned());
                    client.answer(ChatAnswer::Ask {
                        native_id,
                        offers,
                        yours,
                    });
                }
            }
        }
    }

    /// Shows each chat's person what waits for them now, where that has changed.
    pub fn show_asks(&self, note: &dyn Fn(&str, &io::Error)) {
        let shown = |it: &Client| it.shows.as_ref().map(|it| it.0.thread.clone());
        let mut clients = self.chats.clients.borrow_mut();
        if clients.is_empty() {
            return;
        }
        let asked = self.ask_persons(&clients.values().filter_map(shown).collect(), note);
        for client in clients.values_mut() {
            let now = shown(client).and_then(|it| asked.get(&it).cloned());
            let native_id = client.shows.as_ref().map(|it| it.0.native_id.clone());
            let now = (native_id, now.unwrap_or_default());
            let (before, is_empty) = (&client.asks_person, now.1.is_empty());
            if *before != now && !(is_empty && before.1.is_empty()) {
                client.answer(self.text_for_person(now.0.clone(), &now.1));
            }
            client.asks_person = now;
        }
    }

    fn take_word(&self, process: &Process, word: ChatWord) {
        let answer = match word {
            ChatWord::Ready {
                id,
                native_id,
                since_ms,
                context_tokens,
            } => {
                let Some(thread) = self.on_screen(process, &native_id) else {
                    return self.answer_chat(process, ChatAnswer::Nothing { to: id });
                };
                if let Some(client) = self.chats.clients.borrow_mut().get_mut(process) {
                    client.refuses = None;
                }
                let since_ms = since_ms.min(now_ms());
                self.mark_idle(process, &thread, since_ms, context_tokens);
                self.set_turn(
                    process,
                    Turn::Ready(Ready {
                        id,
                        native_id,
                        since_ms,
                    }),
                );
                None
            }
            ChatWord::Rests {
                native_id,
                since_ms,
                context_tokens,
            } => {
                if let Some(thread) = self.on_screen(process, &native_id) {
                    self.mark_idle(process, &thread, since_ms.min(now_ms()), context_tokens);
                    self.set_turn(process, Turn::Rests);
                }
                None
            }
            ChatWord::Waits {
                id,
                native_id,
                since_ms,
                context_tokens,
                why,
                only_why,
            } => {
                let why = why.unwrap_or(HeldUp::WaitsForPerson);
                if let Some(client) = self.chats.clients.borrow_mut().get_mut(process) {
                    client.refuses = (why == HeldUp::NotWithThisCli).then(|| native_id.clone());
                }
                if only_why {
                    return self.follow_up();
                }
                let Some(thread) = self.on_screen(process, &native_id) else {
                    return self.answer_chat(process, ChatAnswer::Nothing { to: id });
                };
                if let Some(since_ms) = since_ms {
                    self.mark_idle(process, &thread, since_ms.min(now_ms()), context_tokens);
                }
                let turn = match (since_ms, why) {
                    (None, HeldUp::NotWithThisCli) => Turn::Works,
                    _ => Turn::Waits { native_id, why },
                };
                self.set_turn(process, turn);
                None
            }
            ChatWord::Prompt { id, native_id } => {
                self.set_turn(process, Turn::Works);
                let thread = self.on_screen(process, &native_id);
                let takes_some =
                    |it: &Shared| self.held_up(&it.borrow()) != Some(HeldUp::NotWithThisCli);
                let is_given = thread.filter(takes_some).is_some_and(|thread| {
                    let given = self.offer_along(&thread, process, &id);
                    given.unwrap_or_else(|error| {
                        let handle = &thread.borrow().handle;
                        super::daemon_log!("nothing goes along with a prompt to {handle}: {error}");
                        false
                    })
                });
                (!is_given).then_some(ChatAnswer::Nothing { to: id })
            }
            ChatWord::Arrived { offer } => self.settle_offer(process, offer, Fate::Arrived),
            ChatWord::NotArrived { offer } => self.settle_offer(process, offer, Fate::NotArrived),
            ChatWord::Unknown { offer } => self.settle_offer(process, offer, Fate::Unknown),
        };
        if let Some(answer) = answer {
            self.answer_chat(process, answer);
        }
        self.follow_up();
    }

    fn set_turn(&self, process: &Process, turn: Turn) {
        if let Some(client) = self.chats.clients.borrow_mut().get_mut(process) {
            client.turn = turn;
        }
    }

    fn answer_chat(&self, process: &Process, answer: ChatAnswer) {
        if let Some(client) = self.chats.clients.borrow().get(process) {
            client.answer(answer);
        }
    }

    /// The thread of this conversation, if the chat shows it.
    fn on_screen(&self, process: &Process, native_id: &str) -> Option<Shared> {
        let clients = self.chats.clients.borrow();
        let (shown, thread) = clients.get(process)?.shows.as_ref()?;
        (shown.native_id == native_id).then(|| thread.clone())
    }

    /// Once for each turn that ended. How long the cache is kept, the process says that has the conversation.
    fn mark_idle(
        &self,
        process: &Process,
        thread: &Shared,
        since_ms: u64,
        context_tokens: Option<u64>,
    ) {
        let threads = self.threads.borrow();
        let ttl = threads.get(&process.0).and_then(|it| {
            let state = &it.borrow().state;
            state
                .running_process(process.1)?
                .recipe()?
                .cache_ttl_seconds
        });
        let mut thread = thread.borrow_mut();
        if thread.state.is_idle_since(since_ms) {
            return;
        }
        let idle = Idle::new(since_ms, ttl, context_tokens);
        if let Err(error) = thread.record(vec![Fact::IdleMarked(idle)]) {
            super::daemon_log!("can't write since when {} is idle: {error}", thread.handle);
        }
    }

    /// Without an answer the client says it again on its next connection.
    fn settle_offer(&self, process: &Process, offer: String, fate: Fate) -> Option<ChatAnswer> {
        if let Some(client) = self.chats.clients.borrow_mut().get_mut(process) {
            client.asked.remove(&offer);
        }
        let handle = offer.rsplit_once('.').map_or("", |it| it.0);
        let settled = self.thread(handle).and_then(|thread| {
            let is_its = match thread.borrow().state.offers.get(&offer) {
                None => return Ok(true),
                Some(made) => made.is_with(process),
            };
            if !is_its && !self.has_had(process, handle) {
                return Ok(false);
            }
            let id = offer.clone();
            thread.borrow_mut().record(vec![match fate {
                Fate::Arrived => Fact::ReportsConfirmed { id },
                fate => Fact::ReportsLost {
                    id,
                    never_arrived: fate == Fate::NotArrived,
                },
            }])?;
            Ok(true)
        });
        match settled {
            Ok(true) => Some(ChatAnswer::Settled { offer }),
            Ok(false) => {
                let message = format!("{offer} is of a conversation that this chat never had");
                Some(ChatAnswer::Refused { message })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Some(ChatAnswer::Settled { offer })
            }
            Err(error) => {
                super::daemon_log!("can't write what became of {offer}: {error}");
                None
            }
        }
    }

    /// Whether this process has ever had the conversation of this thread.
    fn has_had(&self, process: &Process, handle: &str) -> bool {
        let threads = self.threads.borrow();
        threads.get(&process.0).is_some_and(|it| {
            let state = &it.borrow().state;
            let process = state.running_process(process.1);
            process.is_some_and(|it| it.held.iter().any(|it| it.thread == handle))
        })
    }
}
