//! The server behind a person's TUI, and what goes between the two. What it
//! tells of the TUI's conversations is in the log before the TUI hears of it.
//!
//! **The process ends once both are gone**, the TUI and the server: the daemon closes the server after the TUI, never
//! before. The server runs what the agent calls, so it gets the person's environment, and the TUI's own record is
//! `<n>.tui.pid`.
//!
//! **A server's shim never leaves by itself** (no `ALONE_LIMIT`): the person's TUI would lose its conversation to a
//! daemon that is away. A TUI that disconnects means nothing either, as it may come back.
//!
//! **The proxy writes down a conversation before the TUI hears of it.** The one thing that it changes is what a
//! conversation is opened with: it adds Meridian's instructions, as every user of the machine could read them among the
//! server's arguments (`TuiLink::open`), and has one that may not go by them yet take them before the TUI hears that it is
//! open. For a conversation that goes on, the daemon says which and whose they are, as it
//! may have begun in another chat (`Daemon::chat_instructions`). Only that conversation waits for the answer, for
//! `ASK_LIMIT` at most, and as long for Codex to take new instructions. One that they don't reach isn't opened.
//!
//! The daemon reads that log before it refuses a call or opens a chat again (`learn_conversation`, `catch_up_chats`), so a
//! call can't be earlier than its conversation. The proxy passes on none of the TUI's headers: one of them turns on compression, and then
//! the proxy could read nothing.
//!
//! **Every user of the machine can reach the proxy and the server behind it**, so both take only who has the
//! process's proxy secret. Codex gets its hash as an argument, and the TUI the name of the variable that holds it.
//!
//! **The proxy secret is not the token, and only the TUI's own environment has it.** The token says who calls, and
//! what the agent runs has to have it; Codex also writes the server's environment into its shell snapshots. With the
//! secret, those could drive the person's TUI.

use super::{Complaint, Event, Log, connect, environment, read_complaints};
use crate::limits::{Claim, Origin, TOKEN_VARIABLE};
use crate::transport::{Home, error, hash};
use crate::wire::{
    ClientRequest, ClientResponse, CommandKind, LogEvent, Opening, SERVER_COMMANDS, ShimCommand,
    ShimLaunch, refusal,
};
use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use meridian_engine::adapter::{
    Conversations, Instead, Telling, TuiLink, TuiServerRequest, plan_tui_server, tui_server_port,
};
use meridian_engine::{
    ATTEMPT_VARIABLE, AttemptSpec, DEFAULT_GRACE, EngineError, ExitOutcome, LaunchMode, RunningCli,
    start_cli,
};
use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{Instant, interval, sleep, timeout, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, ORIGIN};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{accept_hdr_async_with_config, client_async_with_config};

/// How long the server has to say where it listens. With the time it then gets to end, that is less than the
/// daemon waits for it, which couldn't say what it printed instead.
const LISTEN_LIMIT: Duration = Duration::from_secs(20);

/// How long the daemon has to say what a conversation is opened with, its start included. The TUI waits for that.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// Until the daemon says that the TUI has ended, or the server ends by itself. Without a daemon it goes on.
pub async fn serve(launch: ShimLaunch, log: Log) -> io::Result<()> {
    let (sender, events, logged) = connect(&launch, SERVER_COMMANDS)?;
    let record = Record {
        log,
        logged,
        conversations: Conversations::default(),
    };
    let server = Server {
        launch,
        record: Rc::new(RefCell::new(record)),
        sender,
        complaint: Complaint::default(),
        running: None,
        secret: None,
        instructions: None,
        daemon: None,
        listen_by: None,
        ends_because: None,
    };
    LocalSet::new().run_until(server.work(events)).await;
    Ok(())
}

/// The log, and what it says so far, which all the TUI's connections share.
struct Record {
    log: Log,
    logged: Arc<Notify>,
    conversations: Conversations,
}

impl Record {
    /// On disk once this returns, and the daemon is told to look.
    fn write(&mut self, events: Vec<LogEvent>) {
        if !events.is_empty() {
            self.log.append(events);
            self.logged.notify_one();
        }
    }
}

struct Server {
    launch: ShimLaunch,
    record: Rc<RefCell<Record>>,
    sender: mpsc::Sender<Event>,
    complaint: Complaint,
    /// Absent before its start, and once it is being ended.
    running: Option<RunningCli>,
    /// What a TUI must know. Present until the server listens and TUIs are let in.
    secret: Option<String>,
    /// Meridian's for the chat's agent, until the server listens.
    instructions: Option<String>,
    /// Present from the start of the server until it listens.
    daemon: Option<Asker>,
    /// Until it listens.
    listen_by: Option<Instant>,
    /// Why this shim ends it, unless it was told to.
    ends_because: Option<String>,
}

impl Server {
    async fn work(mut self, mut events: mpsc::Receiver<Event>) {
        let mut tick = interval(Duration::from_secs(1));
        let (mut begun, mut told_to_close) = (false, false);
        let mut taken = Vec::new();
        let error = loop {
            let event = tokio::select! {
                Some(event) = events.recv() => event,
                _ = tick.tick() => {
                    if let Some(cli) = &mut self.running
                        && matches!(cli.try_wait(), Ok(Some(_)))
                    {
                        self.end();
                    }
                    if self.listen_by.is_some_and(|limit| Instant::now() >= limit) {
                        self.listen_by = None;
                        let seconds = LISTEN_LIMIT.as_secs();
                        let why = format!("it didn't say where it listens in {seconds} seconds");
                        self.ends_because = Some(why);
                        self.end();
                    }
                    continue;
                }
            };
            match event {
                Event::Command(ShimCommand { id, seq, kind }) if !taken.contains(&id) => {
                    taken.push(id.clone());
                    let command = LogEvent::CommandTaken { id, seq };
                    self.record.borrow_mut().write(vec![command]);
                    match kind {
                        CommandKind::Start => {
                            begun = true;
                            if let Err(error) = self.start() {
                                break Some(format!("it didn't start: {error}"));
                            }
                        }
                        CommandKind::Close if !begun => break None,
                        CommandKind::Close => {
                            told_to_close = true;
                            self.end();
                        }
                        // It has a person, who does these. The daemon sends none (`SERVER_COMMANDS`).
                        CommandKind::Message { .. }
                        | CommandKind::Answer { .. }
                        | CommandKind::Interrupt { .. } => {}
                    }
                }
                Event::Complaint(line) => {
                    let port =
                        tui_server_port(self.launch.harness, &String::from_utf8_lossy(&line));
                    self.complaint.add(line);
                    if let Some(port) = port
                        && let Err(error) = self.open(port).await
                    {
                        self.ends_because = Some(format!("no TUI can be let in: {error}"));
                        self.end();
                    }
                }
                // It ends with the server, or just before.
                Event::ComplaintsEnded => self.end(),
                Event::Ended(Ok(_)) if told_to_close => break None,
                Event::Ended(outcome) => {
                    break Some(self.why_it_ended(outcome, &mut events).await);
                }
                _ => {}
            }
        };
        let exited = LogEvent::ServerExited { error };
        self.record.borrow_mut().write(vec![exited]);
    }

    fn start(&mut self) -> io::Result<()> {
        let secret = self.launch.proxy_secret.take();
        let secret = secret.ok_or_else(|| io::Error::other("nothing tells who may be let in"))?;
        let meridian = self.launch.daemon_image.to_str();
        let meridian = meridian.ok_or_else(|| io::Error::other("a path isn't UTF-8"))?;
        let harness = self.launch.harness;
        let variables = self.launch.env.iter().map(|(name, _)| name.as_str());
        let variables: Vec<_> = variables.chain([ATTEMPT_VARIABLE]).collect();
        let file = self.launch.system_prompt_file.as_ref();
        self.instructions = file.map(fs::read_to_string).transpose()?;
        let token = self.launch.env.iter();
        let token = token.into_iter().find(|(name, _)| name == TOKEN_VARIABLE);
        let token = token.ok_or_else(|| io::Error::other("this session has no token"))?;
        self.daemon = Some(Asker {
            home: Home::open(&self.launch.home)?,
            image: self.launch.daemon_image.clone(),
            token: token.1.clone(),
        });
        let secret_hash = hash(&secret);
        let plan = plan_tui_server(&TuiServerRequest {
            kind: harness,
            secret_sha256: &secret_hash,
            meridian,
            variables: &variables,
        });
        let plan = plan.ok_or_else(|| io::Error::other("this harness's TUI has no server"))?;
        let env = environment(std::mem::take(&mut self.launch.env), |name| {
            plan.env_remove.iter().any(|it| *name == **it)
        });
        let program = self.launch.program.clone();
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: self.launch.attempt_id.clone(),
            record_path: self.launch.record_path.clone(),
            program: program.unwrap_or(plan.program),
            args: plan.args.into_iter().map(OsString::from).collect(),
            cwd: Some(self.launch.cwd.clone()),
            env,
            mode: LaunchMode::Contained,
            mount_points: Default::default(),
            own_files: None,
            stdin_piped: false,
            stdout_piped: false,
            stderr_piped: true,
        })
        .map_err(io::Error::other)?;
        self.running = Some(cli);
        self.secret = Some(secret);
        self.listen_by = Some(Instant::now() + LISTEN_LIMIT);
        let stderr = stdio.stderr.expect("it is piped");
        let sender = self.sender.clone();
        thread::spawn(move || read_complaints(stderr, &sender));
        Ok(())
    }

    /// The server listens on this port, so TUIs can come.
    async fn open(&mut self, port: u16) -> io::Result<()> {
        let (Some(secret), Some(daemon)) = (self.secret.take(), self.daemon.take()) else {
            return Ok(());
        };
        self.listen_by = None;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("ws://{}", listener.local_addr()?);
        let record = self.record.clone();
        let link = Link {
            port,
            secret,
            telling: Telling {
                instructions: self.instructions.take(),
                name: Some(self.launch.instructions_name.clone()),
                ..Telling::default()
            },
            daemon,
            record,
        };
        spawn_local(let_in(listener, Rc::new(link)));
        let ready = LogEvent::ProxyReady { url };
        self.record.borrow_mut().write(vec![ready]);
        Ok(())
    }

    /// On a thread of its own, since what it writes must be read meanwhile.
    fn end(&mut self) {
        let Some(mut cli) = self.running.take() else {
            return;
        };
        let sender = self.sender.clone();
        thread::spawn(move || {
            // It has no stdin whose end would tell it.
            let _ = cli.interrupt();
            let outcome = cli.end(None, DEFAULT_GRACE);
            let _ = sender.blocking_send(Event::Ended(outcome));
        });
    }

    async fn why_it_ended(
        &mut self,
        outcome: Result<ExitOutcome, EngineError>,
        events: &mut mpsc::Receiver<Event>,
    ) -> String {
        let limit = Instant::now() + Duration::from_millis(500);
        while let Ok(Some(event)) = timeout_at(limit, events.recv()).await {
            match event {
                Event::Complaint(line) => self.complaint.add(line),
                Event::ComplaintsEnded => break,
                _ => {}
            }
        }
        let what = match outcome {
            Ok(_) if let Some(why) = self.ends_because.take() => why,
            Ok(ExitOutcome {
                signal: Some(signal),
                ..
            }) => format!("signal {signal} ended it"),
            Ok(ExitOutcome { code, .. }) => format!("it exited with code {}", code.unwrap_or(1)),
            Err(error) => format!("it couldn't be ended: {error}"),
        };
        self.complaint.with(what.clone()).unwrap_or(what)
    }
}

/// What it takes to ask the daemon something as this session.
struct Asker {
    home: Home,
    image: PathBuf,
    token: String,
}

impl Asker {
    /// What the agent of a conversation that goes on here is told.
    async fn telling(&self, native_id: &str) -> io::Result<Telling> {
        let late = |_| {
            let seconds = ASK_LIMIT.as_secs();
            let problem = format!("the daemon didn't answer in {seconds} seconds. Try again");
            error(io::ErrorKind::TimedOut, problem)
        };
        timeout(ASK_LIMIT, self.ask(native_id))
            .await
            .map_err(late)?
    }

    async fn ask(&self, native_id: &str) -> io::Result<Telling> {
        let origin = Origin {
            claim: Claim::Token(self.token.clone()),
            ..Origin::owner()
        };
        let native_id = native_id.to_owned();
        let request = ClientRequest::ChatInstructions { native_id };
        let mut daemon = self.home.connect_or_start(&self.image).await?;
        daemon
            .send(&Opening::client_of(None, origin, None, request))
            .await?;
        match daemon.receive().await? {
            Some(ClientResponse::ChatInstructions {
                file,
                name,
                told_by,
                is_changed,
            }) => Ok(Telling {
                instructions: file.map(fs::read_to_string).transpose()?,
                name,
                told_by,
                is_changed,
            }),
            Some(ClientResponse::Error { message, code }) => Err(refusal(message, code)),
            _ => Err(io::Error::other("the daemon went away before it answered")),
        }
    }
}

/// Between the TUI and its server.
struct Link {
    port: u16,
    secret: String,
    /// For the agent of a conversation that begins here.
    telling: Telling,
    daemon: Asker,
    record: Rc<RefCell<Record>>,
}

/// For as long as the server runs: a TUI may connect again.
async fn let_in(listener: TcpListener, link: Rc<Link>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let link = link.clone();
                spawn_local(async move {
                    if let Err(error) = link.pass_on(stream).await {
                        eprintln!("a TUI's connection broke off: {error}");
                    }
                });
            }
            Err(error) => {
                eprintln!("can't let a TUI in: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

impl Link {
    /// Any user of this machine can reach the port, and so can any page in a browser.
    fn is_ours(&self, request: &Request) -> bool {
        let given = request.headers().get(AUTHORIZATION);
        let given = given.and_then(|it| it.as_bytes().strip_prefix(b"Bearer "));
        // How long it takes says nothing about the secret, as only hashes are compared.
        let is_right = given.is_some_and(|given| hash(given) == hash(&self.secret));
        is_right && !request.headers().contains_key(ORIGIN)
    }

    /// Returns once either side has closed. Each hop answers its own pings. None of the TUI's headers go
    /// on: one of them would have the server compress what it says.
    async fn pass_on(&self, stream: TcpStream) -> tungstenite::Result<()> {
        stream.set_nodelay(true)?;
        // A long conversation comes in one message.
        let config = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let check = |request: &Request, response: Response| match self.is_ours(request) {
            true => Ok(response),
            false => {
                let mut refused = ErrorResponse::new(None);
                *refused.status_mut() = StatusCode::UNAUTHORIZED;
                Err(refused)
            }
        };
        let tui = accept_hdr_async_with_config(stream, check, Some(config)).await?;
        let server = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
        server.set_nodelay(true)?;
        let mut request = format!("ws://127.0.0.1:{}", self.port).into_client_request()?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", self.secret));
        let bearer = bearer.map_err(|_| error(io::ErrorKind::InvalidData, "not a header"))?;
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let (server, _) = client_async_with_config(request, server, Some(config)).await?;

        let (mut to_tui, mut from_tui) = tui.split();
        let (mut to_server, mut from_server) = server.split();
        let link = RefCell::new(TuiLink::default());
        let (release, mut released) = mpsc::unbounded_channel();
        let (refuse, mut refused) = mpsc::unbounded_channel();
        let mut asked = FuturesUnordered::new();
        let mut late = FuturesUnordered::new();
        let is_own = |message: &Message| matches!(message, Message::Ping(_) | Message::Pong(_));
        let up = async {
            loop {
                let message = tokio::select! {
                    message = from_tui.next() => match message {
                        Some(message) => message?,
                        None => break,
                    },
                    Some(request) = released.recv() => {
                        to_server.send(Message::text::<String>(request)).await?;
                        continue;
                    }
                    // The TUI's other requests don't wait for it.
                    Some((opening, telling)) = asked.next() => {
                        match telling {
                            Ok(telling) => {
                                let request = link.borrow_mut().open(opening, telling);
                                to_server.send(Message::text(request)).await?;
                            }
                            // Without that its agent could be told one directory, and its children be given another.
                            Err(error) => {
                                let why = format!("Meridian doesn't open this conversation: {error}");
                                let _ = refuse.send(TuiLink::refuse(&opening, &why));
                            }
                        }
                        continue;
                    }
                };
                let opening = match &message {
                    Message::Text(text) => link.borrow().asks(text),
                    _ => None,
                };
                if let Some(opening) = opening {
                    asked.push(async {
                        let telling = match opening.goes_on_with() {
                            Some(native_id) => self.daemon.telling(native_id).await,
                            None => Ok(self.telling.clone()),
                        };
                        (opening, telling)
                    });
                    continue;
                }
                if !is_own(&message) {
                    to_server.send(message).await?;
                }
            }
            Ok(())
        };
        let down = async {
            loop {
                let mut message = tokio::select! {
                    message = from_server.next() => match message {
                        Some(message) => message?,
                        None => break,
                    },
                    Some(answer) = refused.recv() => {
                        to_tui.send(Message::text::<String>(answer)).await?;
                        continue;
                    }
                    Some(id) = late.next() => {
                        let seconds = ASK_LIMIT.as_secs();
                        let why = format!(
                            "Meridian doesn't open this conversation: Codex didn't take its new instructions in {seconds} \
                             seconds. Try again"
                        );
                        let answer = link.borrow_mut().give_up(&id, &why);
                        if let Some(answer) = answer {
                            to_tui.send(Message::text(answer)).await?;
                        }
                        continue;
                    }
                };
                if let Message::Text(text) = &message {
                    let instead = {
                        let record = &mut *self.record.borrow_mut();
                        let told = link.borrow_mut().is_told(text, &mut record.conversations);
                        record.write(told.events.into_iter().map(LogEvent::Harness).collect());
                        told.instead
                    };
                    match instead {
                        None => {}
                        Some(Instead::ToServer(request)) => {
                            // Its other end is in this very task.
                            let _ = release.send(request);
                            continue;
                        }
                        Some(Instead::Instruct { id, request }) => {
                            let _ = release.send(request);
                            late.push(async {
                                sleep(ASK_LIMIT).await;
                                id
                            });
                            continue;
                        }
                        Some(Instead::Nothing) => continue,
                        Some(Instead::ToTui(answer)) => message = Message::text(answer),
                    }
                }
                if !is_own(&message) {
                    to_tui.send(message).await?;
                }
            }
            Ok(())
        };
        tokio::select! {
            ended = up => ended,
            ended = down => ended,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meridian_engine::adapter::HarnessKind;

    /// A CLI's shim leaves after a minute of that (`ALONE_LIMIT`).
    #[test]
    fn without_a_daemon_it_stays_until_it_is_told_to_close() {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let launch = ShimLaunch {
            attempt_id: "a".to_owned(),
            thread_handle: "c1".to_owned(),
            proc_num: 1,
            record_path: path("1.pid"),
            log_path: path("1.log"),
            harness: HarnessKind::Codex,
            program: None,
            args: Vec::new(),
            model: None,
            cwd: directory.path().to_owned(),
            task_dir: None,
            resume: None,
            fork: None,
            system_prompt_file: None,
            instructions_name: String::new(),
            instructions_changed: false,
            env: Vec::new(),
            shim_key: String::new(),
            home: directory.path().to_owned(),
            daemon_image: path("meridian-next"),
            tui_server: true,
            proxy_secret: None,
        };
        let record = Record {
            log: Log::create(&launch.log_path).unwrap(),
            logged: Arc::default(),
            conversations: Conversations::default(),
        };
        let (sender, events) = mpsc::channel(4);
        let server = Server {
            launch,
            record: Rc::new(RefCell::new(record)),
            sender: sender.clone(),
            complaint: Complaint::default(),
            running: None,
            secret: None,
            instructions: None,
            daemon: None,
            listen_by: None,
            ends_because: None,
        };
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        // This clock jumps ahead whenever nothing else is to be done.
        let runtime = runtime.enable_time().start_paused(true).build().unwrap();
        runtime.block_on(async {
            sender.send(Event::Disconnected).await.unwrap();
            let mut work = std::pin::pin!(server.work(events));
            let an_hour = Duration::from_secs(3600);
            assert!(tokio::time::timeout(an_hour, &mut work).await.is_err());
            let close = ShimCommand {
                id: "a.2".to_owned(),
                seq: 2,
                kind: CommandKind::Close,
            };
            sender.send(Event::Command(close)).await.unwrap();
            work.await;
        });
    }
}
