//! The server behind a person's TUI. What goes between the two is in [`super::codex`] and [`super::opencode`].
//!
//! **The process ends once both are gone**, the TUI and the server: the daemon closes the server after the TUI, never
//! before. The server runs what the agent calls, so it gets the person's environment, and the TUI's own record is
//! `<n>.tui.pid`.
//!
//! **A server's shim never leaves by itself** (no `ALONE_LIMIT`): the person's TUI would lose its conversation to a
//! daemon that is away. A TUI that disconnects means nothing either, as it may come back.
//!
//! **Every user of the machine can reach the proxy and the server behind it**, so both take only who has a secret. Of the
//! process's proxy secret, Codex gets the hash as an argument, and the TUI the name of the variable that holds it. OpenCode's
//! server has a password of its own, which nothing but this program and that server ever has.
//!
//! **The proxy secret is not the token, and only the TUI's own environment has it.** The token says who calls, and
//! what the agent runs has to have it; Codex also writes the server's environment into its shell snapshots. With the
//! secret, those could drive the person's TUI.

use super::proxy::{Asker, let_in};
use super::{Complaint, Event, Log, codex, connect, environment, opencode, policy};
use super::{read_complaints, read_lines};
use crate::limits::{TOKEN_VARIABLE, for_itself};
use crate::transport::{Home, hash, random_id};
use crate::wire::{CommandKind, LogEvent, SERVER_COMMANDS, ShimCommand, ShimLaunch, ShimOf};
use meridian_engine::adapter::{
    Telling, TuiConnection, TuiServerRequest, codex_tui, opencode_tui, plan_tui_server,
    tui_server_port,
};
use meridian_engine::{
    AttemptSpec, DEFAULT_GRACE, EngineError, ExitOutcome, LaunchMode, RunningCli, start_cli,
};
use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{Instant, interval, timeout_at};

/// How long the server has to say where it listens. With the time it then gets to end, that is less than the
/// daemon waits for it, which couldn't say what it printed instead.
const LISTEN_LIMIT: Duration = Duration::from_secs(20);

/// Until the daemon says that the TUI has ended, or the server ends by itself. Without a daemon it goes on.
pub async fn serve(launch: ShimLaunch, log: Log) -> io::Result<()> {
    let (sender, events, logged) = connect(&launch, SERVER_COMMANDS)?;
    let record = Record { log, logged };
    let server = Server {
        launch,
        record: Rc::new(RefCell::new(record)),
        sender,
        complaint: Complaint::default(),
        running: None,
        stdin: None,
        before: None,
        link: None,
        listen_by: None,
        ends_because: None,
    };
    LocalSet::new().run_until(server.work(events)).await;
    Ok(())
}

/// The log, and what it says so far, which all the TUI's connections share.
pub(super) struct Record {
    log: Log,
    logged: Arc<Notify>,
}

impl Record {
    /// On disk once this returns, and the daemon is told to look.
    pub fn write(&mut self, events: Vec<LogEvent>) {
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
    /// The server ends when this closes, if it has one.
    stdin: Option<File>,
    /// Present from the start of the server until it listens.
    before: Option<Before>,
    /// Once TUIs are let in.
    link: Option<Link>,
    /// Until it listens.
    listen_by: Option<Instant>,
    /// Why this shim ends it, unless it was told to.
    ends_because: Option<String>,
}

/// What it takes to let TUIs in.
struct Before {
    telling: Telling,
    held: codex_tui::Held,
    daemon: Asker,
    /// What a TUI must know.
    secret: String,
    /// The server's own, if it has one.
    password: Option<String>,
}

/// What outlasts the TUI's connections.
enum Link {
    Codex(Rc<codex::Client>),
    OpenCode(Rc<opencode::Link>),
}

impl Server {
    async fn work(mut self, mut events: mpsc::Receiver<Event>) {
        let mut tick = interval(Duration::from_secs(1));
        let (mut begun, mut told_to_close) = (false, false);
        let mut taken = Vec::new();
        // Known once the server has ended for certain. Whoever couldn't end it leaves that to the daemon.
        let mut exit = None;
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
                Event::Output(line) => self.look_for_port(&line).await,
                Event::Complaint(line) => {
                    self.look_for_port(&String::from_utf8_lossy(&line)).await;
                    self.complaint.add(line);
                }
                // It ends with the server, or just before.
                Event::ComplaintsEnded => self.end(),
                Event::Ended(outcome) => {
                    exit = outcome.as_ref().ok().cloned();
                    if told_to_close && exit.is_some() {
                        break None;
                    }
                    break Some(self.why_it_ended(outcome, &mut events).await);
                }
                _ => {}
            }
        };
        // First, as the daemon gives up what is open once the server has ended.
        match &self.link {
            Some(Link::Codex(client)) => client.leave(exit.as_ref()).await,
            Some(Link::OpenCode(link)) => link.settled().await,
            None => {}
        }
        let exited = LogEvent::ServerExited { error };
        self.record.borrow_mut().write(vec![exited]);
    }

    fn start(&mut self) -> io::Result<()> {
        let secret = self.launch.proxy_secret.take();
        let secret = secret.ok_or_else(|| io::Error::other("nothing tells who may be let in"))?;
        let meridian = self.launch.daemon_image.to_str();
        let meridian = meridian.ok_or_else(|| io::Error::other("a path isn't UTF-8"))?;
        let harness = self.launch.harness;
        let file = self.launch.system_prompt_file.as_ref();
        let telling = Telling {
            instructions: file.map(fs::read_to_string).transpose()?,
            agent: self.launch.agent.clone(),
            name: self.launch.instructions_name.clone(),
            ..Telling::default()
        };
        let token = self.launch.env.iter();
        let token = token.into_iter().find(|(name, _)| name == TOKEN_VARIABLE);
        let token = token.ok_or_else(|| io::Error::other("this session has no token"))?;
        let daemon = Asker {
            home: Home::open(&self.launch.home)?,
            image: self.launch.daemon_image.clone(),
            token: token.1.clone(),
        };
        let secret_hash = hash(&secret);
        let (policy, policy_hook) = policy(&self.launch, crate::files::read)?;
        let plan = plan_tui_server(&TuiServerRequest {
            kind: harness,
            secret_sha256: &secret_hash,
            meridian,
            env: &self.launch.env,
            model: self.launch.model.as_deref(),
            policy: &policy,
            policy_hook: policy_hook.as_ref(),
            cwd: &self.launch.cwd,
        });
        let plan = plan.map_err(io::Error::other)?;
        let env = for_itself(std::mem::take(&mut self.launch.env), plan.env)?;
        let mut env = environment(env, |name| plan.env_remove.iter().any(|it| *name == **it));
        let password = match plan.connection {
            TuiConnection::WebSocket => None,
            TuiConnection::Http { password_variable } => {
                let password = random_id()?;
                env.push((password_variable.into(), password.clone().into()));
                Some(password)
            }
        };
        let is_piped = password.is_some();
        let program = self.launch.program.clone();
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: self.launch.attempt_id.clone(),
            record_path: self.launch.record_path.clone(),
            program: program.unwrap_or(plan.program),
            args: plan.args.into_iter().map(OsString::from).collect(),
            cwd: Some(self.launch.cwd.clone()),
            env,
            mode: LaunchMode::Contained,
            own_files: None,
            stdin_piped: is_piped,
            stdout_piped: is_piped,
            stderr_piped: true,
        })
        .map_err(io::Error::other)?;
        self.running = Some(cli);
        self.stdin = stdio.stdin;
        self.before = Some(Before {
            telling,
            held: codex_tui::Held {
                policy,
                hook: policy_hook,
            },
            daemon,
            secret,
            password,
        });
        self.listen_by = Some(Instant::now() + LISTEN_LIMIT);
        let stderr = stdio.stderr.expect("it is piped");
        let sender = self.sender.clone();
        thread::spawn(move || read_complaints(stderr, &sender));
        if let Some(stdout) = stdio.stdout {
            let sender = self.sender.clone();
            thread::spawn(move || {
                read_lines(stdout, |line| {
                    let line = String::from_utf8_lossy(&line).into_owned();
                    sender.blocking_send(Event::Output(line)).is_ok()
                });
            });
        }
        Ok(())
    }

    async fn look_for_port(&mut self, line: &str) {
        if self.before.is_some()
            && let Some(port) = tui_server_port(self.launch.harness, line)
            && let Err(error) = self.open(port).await
        {
            self.ends_because = Some(format!("no TUI can be let in: {error}"));
            self.end();
        }
    }

    /// The server listens on this port, so TUIs can come.
    async fn open(&mut self, port: u16) -> io::Result<()> {
        let Some(before) = self.before.take() else {
            return Ok(());
        };
        self.listen_by = None;
        let home = Home::open(&self.launch.home)?;
        let shim = ShimOf {
            thread_handle: self.launch.thread_handle.clone(),
            proc_num: self.launch.proc_num,
            shim_key: self.launch.shim_key.clone(),
        };
        let record = self.record.clone();
        let Before {
            telling,
            held,
            daemon,
            secret,
            password,
        } = before;
        let url = match password {
            None => {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
                let address = listener.local_addr()?;
                let client = codex::Client::start(home, shim);
                self.link = Some(Link::Codex(client.clone()));
                let link = Rc::new(codex::Link {
                    port,
                    secret,
                    telling,
                    held,
                    daemon,
                    record,
                    client,
                });
                let connect = move |stream| {
                    let link = link.clone();
                    spawn_local(async move { link.pass_on(stream).await.map_err(broke_off) });
                };
                spawn_local(let_in(listener, connect));
                format!("ws://{address}")
            }
            Some(server) => {
                let name = opencode::Name::new(&home, &shim.thread_handle);
                let listener = name.listen().await?;
                let url = name.url(listener.local_addr()?);
                let server = Rc::new(opencode::Server::new(port, &server)?);
                server.is_ready().await;
                let client = opencode::Client::start(home, shim, server.clone());
                let rules = opencode_tui::rules(&held.policy);
                let link = opencode::Link::new(
                    name, server, &secret, telling, rules, daemon, record, client,
                )?;
                let link = Rc::new(link);
                link.listen().await?;
                if let Some(native_id) = &self.launch.resume {
                    link.resume(native_id, self.launch.model.as_deref()).await?;
                }
                self.link = Some(Link::OpenCode(link.clone()));
                let connect = move |stream| {
                    let link = link.clone();
                    spawn_local(async move { link.serve(stream).await.map_err(broke_off) });
                };
                spawn_local(let_in(listener, connect));
                url
            }
        };
        let ready = LogEvent::ProxyReady { url };
        self.record.borrow_mut().write(vec![ready]);
        Ok(())
    }

    /// On a thread of its own, since what it writes must be read meanwhile.
    fn end(&mut self) {
        let Some(mut cli) = self.running.take() else {
            return;
        };
        let (sender, stdin) = (self.sender.clone(), self.stdin.take());
        let link = match &self.link {
            Some(Link::OpenCode(link)) => Some(link.clone()),
            _ => None,
        };
        spawn_local(async move {
            if let Some(link) = link {
                link.bring_to_rest().await;
            }
            thread::spawn(move || {
                if stdin.is_none() {
                    let _ = cli.interrupt();
                }
                let outcome = cli.end(stdin, DEFAULT_GRACE);
                let _ = sender.blocking_send(Event::Ended(outcome));
            });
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

fn broke_off(error: impl std::fmt::Display) {
    eprintln!("a TUI's connection broke off: {error}");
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
            resume: None,
            fork: None,
            own_in_fork: Default::default(),
            system_prompt_file: None,
            policy_file: None,
            agent: None,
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
        };
        let (sender, events) = mpsc::channel(4);
        let server = Server {
            launch,
            record: Rc::new(RefCell::new(record)),
            sender: sender.clone(),
            complaint: Complaint::default(),
            running: None,
            stdin: None,
            before: None,
            link: None,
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
