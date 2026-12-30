//! `agy`'s side of the chat's client, in the program that started it, as nothing inside `agy` could be: it looks which conversation is on
//! the screen and what `agy` has saved, answers the hook of Meridian's plugin, and runs [`Talk`] on that.
//!
//! **A turn of ours begins with a message that says nothing** ([`Client::wake`]), and the text goes in by the hook: only there is it known
//! whether the person has written meanwhile.
//!
//! **The person's prompt waits for the hook's program, which gives up by itself** (`hook.rs`) while whoever answers it may stand still. So a call
//! counts, and a text is given, only if the hook still waits after all that was read for it ([`waits`]). What it was too late for, the looks
//! find in what is saved.

use super::links::Links;
use super::saved;
use super::way::Way;
use crate::client::{Client as Daemon, unexpected};
use meridian::open_in;
use meridian::shim::chat::{Act, Chat, Given};
use meridian::shim::client;
use meridian::transport::{Connection, Home, Listener, ServerStream, blocking};
use meridian::wire::{ClientRequest, ClientResponse, Fate, HeldUp, ShimOf};
use meridian_engine::adapter::agy_tui::{
    Answer, Call, Gift, Look, News, Saved, Seen, Talk, WAKE, message, put_in, read_call,
};
use meridian_engine::adapter::{HookedInstructions, agy_tui};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{Notify, oneshot};
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// How often to look for the first conversation, whose agent may call Meridian a second after it began.
const FIRST_LOOK: Duration = Duration::from_millis(250);
/// The person takes longer than that to write the first prompt after they changed to another one.
const NEXT_LOOK: Duration = Duration::from_secs(1);
/// From an offer until the model is asked. An Esc in between leaves the message unread, and no turn comes.
const WAKE_LIMIT: Duration = Duration::from_secs(10);

type Hook = Connection<ServerStream>;

pub struct Client {
    chat: Rc<client::Client>,
    state: RefCell<State>,
    /// What is held may be so no longer.
    moved: Notify,
    looks: mpsc::Sender<oneshot::Sender<Option<String>>>,
    program: PathBuf,
    persons: PathBuf,
    agy: u32,
    way: Way,
    shim: ShimOf,
    /// Without it nothing can be given: the hook finds nobody.
    has_hook: bool,
}

struct State {
    talk: Talk,
    /// The hooks that wait for what goes along with a prompt, in the order in which the chat was told.
    prompts: VecDeque<oneshot::Sender<Given>>,
    /// The conversation that the daemon was told of last.
    reported: Option<String>,
    /// What need not be read again while [`Talk`] can read: what was asked, and of which files.
    read: Vec<(Look, saved::Stamp)>,
}

/// Who answers the hook, which is told this name.
pub fn hook_name(home: &Home, handle: &str, proc_num: u32) -> String {
    format!("{}-{handle}-{proc_num}", home.id)
}

impl Client {
    pub fn start(
        home: Home,
        daemon: PathBuf,
        shim: ShimOf,
        links: &mut Links,
        program: PathBuf,
        way: Way,
        agy: u32,
    ) -> Rc<Self> {
        let name = hook_name(&home, &shim.thread_handle, shim.proc_num);
        let listener = Listener::bind(&home.root, &name).ok();
        let talk = std::mem::take(&mut links.talk);
        let looks = look_for(agy, links.persons.join(agy_tui::PRESENCE));
        let client = Rc::new_cyclic(|this: &Weak<Self>| {
            let this = this.clone();
            let hand_over = move |chat: &mut Chat, act| {
                if let Some(this) = this.upgrade() {
                    this.act(chat, act);
                }
            };
            Self {
                chat: client::Client::start_alone(home, daemon, shim.clone(), hand_over),
                state: RefCell::new(State {
                    talk,
                    prompts: VecDeque::new(),
                    reported: None,
                    read: Vec::new(),
                }),
                moved: Notify::new(),
                looks,
                program,
                persons: links.persons.clone(),
                agy,
                way,
                shim,
                has_hook: listener.is_some(),
            }
        });
        if let Some(listener) = listener {
            spawn_local(client.clone().listen(listener));
        }
        spawn_local(client.clone().keep_looking());
        client
    }

    /// `agy` has ended. Looks a last time at what it has saved, and returns once the daemon knows.
    pub async fn leave(&self) {
        self.look_at_saved(true).await;
        self.with(Talk::end);
        self.chat.settled().await;
    }

    /// What `step` learns has its consequences once it returns.
    fn with<T>(&self, step: impl FnOnce(&mut Talk) -> T) -> T {
        let (done, news) = {
            let talk = &mut self.state.borrow_mut().talk;
            (step(talk), talk.news())
        };
        if !news.is_empty() {
            self.chat.run(|chat| self.tell(chat, news));
        }
        self.moved.notify_waiters();
        done
    }

    fn tell(&self, chat: &mut Chat, news: Vec<News>) {
        for it in news {
            match it {
                News::Shown { native_id } => {
                    chat.switched(native_id.clone());
                    chat.lacks(&native_id, self.lack(false));
                }
                News::Began { native_id } => chat.turn_began(&native_id),
                News::Wrote { native_id } => chat.wrote(&native_id),
                News::Ended {
                    native_id,
                    is_by_itself,
                } => chat.turn_ended(native_id, is_by_itself, None),
                News::Waits { native_id } => chat.waits(&native_id),
                News::IsUnreadable { native_id, is_so } => {
                    chat.lacks(&native_id, self.lack(is_so));
                }
                News::Settled { offer, fate } => chat.settle(offer, fate),
            }
        }
    }

    /// Why this chat doesn't take everything now.
    fn lack(&self, is_unreadable: bool) -> Option<HeldUp> {
        if !self.has_hook || is_unreadable {
            return Some(HeldUp::NotWithThisCli);
        }
        let way = self.way.find(self.agy, &self.persons);
        way.is_none().then_some(HeldUp::OnlyWithPrompts)
    }

    fn act(self: &Rc<Self>, chat: &mut Chat, act: Act) {
        match act {
            Act::Start(given) => {
                let (offer, native_id) = (given.offer.clone(), given.native_id.clone());
                let news = {
                    let talk = &mut self.state.borrow_mut().talk;
                    talk.hold(gift(given));
                    talk.news()
                };
                self.tell(chat, news);
                spawn_local(self.clone().wake(offer, native_id));
            }
            Act::LetGo(given) => {
                let hook = self.state.borrow_mut().prompts.pop_front();
                let hook = hook.expect("the chat was told of a prompt");
                if let Some(given) = given
                    && let Err(given) = hook.send(given)
                {
                    chat.settle(given.offer, Fate::NotArrived);
                }
            }
            Act::Find { native_id, offer } => {
                let client = self.clone();
                spawn_local(async move {
                    let path = client.database(&native_id);
                    let named = offer.clone();
                    let saved = blocking(move || saved::find(&path, &named)).await;
                    let fate = match saved {
                        Ok(Saved::Yes | Saved::Answered) => Fate::Arrived,
                        _ => Fate::Unknown,
                    };
                    client.chat.run(|chat| chat.settle(offer, fate));
                });
            }
            // There is no place on its screen for that outside of the conversation. `live` and `spawn show` have it.
            Act::Show { .. } | Act::Say(_) | Act::End => {}
        }
    }

    /// Has a turn begin, whose first call of the model takes what is held.
    async fn wake(self: Rc<Self>, offer: String, native_id: String) {
        let turn = async {
            // They may have gone elsewhere since the last look, and a turn there would run where nobody sees it. Or a turn there has failed.
            self.look().await;
            let look = self.state.borrow().talk.look(&native_id);
            let seen = self.see(look.clone()).await;
            if !self.holds(&offer) || !self.with(|talk| talk.may_begin(&look, &seen)) {
                return;
            }
            let Some(way) = self.way.find(self.agy, &self.persons) else {
                return;
            };
            let sent = Command::new(&self.program)
                .args(message(&native_id, WAKE))
                .envs(agy_tui::WAY_IN.into_iter().zip(way))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status();
            if sent.await.is_ok_and(|it| it.success()) {
                while self.holds(&offer) {
                    self.moved.notified().await;
                }
            }
        };
        let _ = timeout(WAKE_LIMIT, turn).await;
        self.with(|talk| talk.give_up(&offer));
    }

    fn holds(&self, offer: &str) -> bool {
        self.state.borrow().talk.holds(offer)
    }

    async fn listen(self: Rc<Self>, mut listener: Listener) {
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    let client = self.clone();
                    spawn_local(async move {
                        let mut hook = Connection::new(stream);
                        if let Ok(Some(payload)) = hook.receive().await {
                            let answer = match read_call(&payload) {
                                Some(call) => client.answer(call, &mut hook).await,
                                None => None,
                            };
                            let _ = hook.send(&answer).await;
                        }
                    });
                }
                Err(_) => sleep(FIRST_LOOK).await,
            }
        }
    }

    /// What the hook prints, before the model is asked. Whether that gets into the conversation, only what is saved can say.
    async fn answer(&self, call: Call, hook: &mut Hook) -> Option<Value> {
        self.look().await;
        if !self.state.borrow().talk.is_shown(&call.native_id) {
            return None;
        }
        let look = self.state.borrow().talk.look(&call.native_id);
        let seen = self.see(look.clone()).await;
        if !waits(hook).await {
            self.with(|talk| talk.saw(&look, &seen, false));
            return None;
        }
        let answer = match self.with(|talk| talk.called(&call, &look, &seen)) {
            Answer::Ask(since) => {
                let (sender, given) = oneshot::channel();
                self.state.borrow_mut().prompts.push_back(sender);
                self.chat.run(|chat| chat.prompt(call.native_id.clone()));
                let given = given.await.ok()?;
                if !waits(hook).await {
                    self.chat
                        .run(|chat| chat.settle(given.offer, Fate::NotArrived));
                    return None;
                }
                self.with(|talk| talk.along(gift(given), since))
            }
            answer => answer,
        };
        match answer {
            Answer::Give(texts) => Some(put_in(&texts)),
            Answer::Ask(_) | Answer::Nothing => None,
        }
    }

    async fn keep_looking(self: Rc<Self>) {
        loop {
            self.look().await;
            self.look_at_saved(false).await;
            let is_followed = self.state.borrow().reported.is_some();
            sleep(if is_followed { NEXT_LOOK } else { FIRST_LOOK }).await;
        }
    }

    async fn look_at_saved(&self, is_over: bool) {
        let looks = self.state.borrow().talk.looks();
        let before = std::mem::take(&mut self.state.borrow_mut().read);
        for look in looks {
            // Before it is read, so that what comes meanwhile is read later.
            let stamp = saved::stamp(&self.database(&look.native_id));
            let now = (look, stamp);
            let (look, stamp) = &now;
            // Whoever read last may have failed where this one hadn't, and files don't change by it that they can be read again.
            let is_unreadable = self.state.borrow().talk.is_unreadable();
            let mut is_read = !stamp.is_there() || before.contains(&now) && !is_unreadable;
            if is_over || !is_read {
                let seen = self.see(look.clone()).await;
                self.with(|talk| talk.saw(look, &seen, is_over));
                is_read = seen.is_whole() && stamp.is_settled();
            }
            if is_read {
                self.state.borrow_mut().read.push(now);
            }
        }
    }

    async fn see(&self, look: Look) -> Seen {
        let path = self.database(&look.native_id);
        let seen = blocking(move || Ok(saved::look(&path, &look))).await;
        seen.unwrap_or_default()
    }

    fn database(&self, native_id: &str) -> PathBuf {
        saved::of(&self.persons, native_id)
    }

    /// Which conversation is on the screen now. Returns once the daemon knows too, as its agent may call Meridian next.
    async fn look(&self) {
        let (sender, shown) = oneshot::channel();
        let _ = self.looks.send(sender);
        let Ok(Some(native_id)) = shown.await else {
            return;
        };
        let is_saved = self.database(&native_id).exists();
        self.with(|talk| talk.show(&native_id, is_saved));
        // One that the daemon didn't take is told it once more with the next look.
        let is_known = self.state.borrow().reported.as_ref() == Some(&native_id);
        if !is_known && self.report(&native_id).await.is_ok() {
            self.state.borrow_mut().reported = Some(native_id);
        }
    }

    async fn report(&self, native_id: &str) -> io::Result<()> {
        let path = self.database(native_id);
        let begins = blocking(move || saved::has_just_begun(&path)).await;
        let report = ClientRequest::ReportConversation {
            native_id: native_id.to_owned(),
            shown: true,
            begins: begins.unwrap_or(false),
            tool_use_id: None,
            // Its rules are those of the launch, in each of them.
            instructions: Some(HookedInstructions::OfTheTui),
            chat: Some(self.shim.clone()),
        };
        match Daemon::from_environment()?.ask(report).await? {
            ClientResponse::ConversationReported { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }
}

/// Whether nobody has given it up until now, so that `agy` hasn't asked the model yet. Only a turn of the runtime brings the news that it is gone.
async fn waits(hook: &mut Hook) -> bool {
    let more = hook.receive::<Value>();
    timeout(Duration::from_millis(1), more).await.is_err()
}

fn gift(given: Given) -> Gift {
    Gift {
        offer: given.offer,
        native_id: given.native_id,
        text: given.text,
    }
}

/// What is on the screen, for each who asks. On a thread of its own: a look may take long, or never end (`platform::open_in`), and the
/// end of the chat may not wait for that.
fn look_for(agy: u32, presence: PathBuf) -> mpsc::Sender<oneshot::Sender<Option<String>>> {
    let (asks, asked) = mpsc::channel::<oneshot::Sender<Option<String>>>();
    std::thread::spawn(move || {
        while let Ok(ask) = asked.recv() {
            let _ = ask.send(on_screen(agy, &presence));
        }
    });
    asks
}

/// Nobody knows while it holds two, as when it goes from one to the other.
fn on_screen(agy: u32, presence: &Path) -> Option<String> {
    let held = open_in(agy, presence).ok()?;
    let mut held = held
        .iter()
        .filter(|it| it.extension() == Some(OsStr::new("lock")));
    let native_id = held.next()?.file_stem()?.to_str()?;
    held.next().is_none().then(|| native_id.to_owned())
}
