use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::{
    io::BufReader,
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};
use uuid::Uuid;

use crate::{
    crash,
    holder::{self, Lock},
    launch, platform,
    run::{Run, outcome},
    state::{self, Birth, Effect, Entry, Status, Thread},
    wire::{self, Cancel, Create, Error, Hello, PythonCaller, Reply, Request, Target, Wait},
};

type Key = (Option<String>, Uuid);
type Respond = oneshot::Sender<Vec<u8>>;

struct Call {
    token: Option<String>,
    python: Option<PythonCaller>,
    request: Request,
    reply: Respond,
}

struct PendingWait {
    caller: Option<String>,
    request: Wait,
    handles: Vec<String>,
    id: u64,
    reply: Respond,
    until: Instant,
    delivery: Option<JoinHandle<Result<WaitDelivery>>>,
}

struct WaitDelivery {
    reply: Vec<u8>,
    owed: BTreeSet<Uuid>,
    timed_out: bool,
}

struct Creating {
    token: Option<String>,
    caller: Option<String>,
    request: Create,
    request_hash: String,
    native: Uuid,
    id: u64,
    reply: Respond,
}

struct Resolved {
    request: Creating,
    prepared: Result<launch::Prepared>,
}

struct Daemon {
    home: PathBuf,
    key: Vec<u8>,
    shim: PathBuf,
    holder: PathBuf,
    next: u64,
    creates: BTreeMap<Key, String>,
    threads: BTreeMap<String, Thread>,
    unavailable: BTreeMap<String, String>,
    preparing: JoinSet<Resolved>,
    live: BTreeMap<String, Run>,
    waits: Vec<PendingWait>,
}

pub async fn serve(home: PathBuf, image: PathBuf) -> Result<()> {
    let run_dir = home.join("run");
    let lock = state::lock_file(&run_dir.join("daemon.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
    }
    // A timed-out blocking worker can still write. Release the daemon lock at
    // process exit, not while unwinding the runtime on the way there.
    match serve_locked(home, image).await {
        Ok(()) => std::process::exit(0),
        Err(err) => {
            eprintln!("{err:#}");
            std::process::exit(1);
        }
    }
}

async fn serve_locked(home: PathBuf, image: PathBuf) -> Result<()> {
    let run_dir = home.join("run");
    let version = home.join("state-version");
    match fs::read(&version) {
        Ok(bytes) => ensure!(bytes == b"1\n", "unsupported Meridian state version"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => state::atomic(&version, b"1\n")?,
        Err(e) => return Err(e.into()),
    }
    #[cfg(target_os = "linux")]
    let stamp = platform::image_stamp(std::path::Path::new("/proc/self/exe"))?;
    #[cfg(not(target_os = "linux"))]
    let stamp = platform::image_stamp(&std::env::current_exe()?)?;
    let state::Loaded {
        threads,
        unavailable,
        high_handle,
    } = state::load_threads(&home)?;
    let key_path = run_dir.join("key");
    let key = match fs::symlink_metadata(&key_path) {
        Ok(_) => {
            platform::check_owned_path(&key_path, 0o600, false)?;
            fs::read(&key_path)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ensure!(
                !threads
                    .values()
                    .any(|t| t.process.as_ref().is_some_and(|p| p.end.is_none())),
                "daemon key is missing while journals contain open processes"
            );
            let key = [
                *Uuid::new_v4().as_bytes(),
                *Uuid::new_v4().as_bytes(),
                *Uuid::new_v4().as_bytes(),
            ]
            .concat();
            state::atomic(&key_path, &key)?;
            key
        }
        Err(e) => return Err(e.into()),
    };
    ensure!(key.len() == 48, "invalid daemon key");
    let real_image = std::env::current_exe()?;
    let holder = real_image.with_file_name("meridian-hold-v1");
    let shim = launch::shim(&home, &image)?;
    let next = high_handle
        .checked_add(1)
        .context("handle space exhausted")?;
    let creates = threads
        .values()
        .map(|t| {
            (
                (t.birth.parent.clone(), t.birth.request_key),
                t.birth.handle.clone(),
            )
        })
        .collect();
    let mut daemon = Daemon {
        home,
        key,
        shim,
        holder,
        next,
        creates,
        threads,
        unavailable,
        preparing: JoinSet::new(),
        live: BTreeMap::new(),
        waits: Vec::new(),
    };
    let socket = platform::socket_path(&daemon.home.join("run/daemon"))?;
    platform::remove_socket(&socket)?;
    daemon.recover()?;
    let listener = UnixListener::bind(&socket)?;
    let (tx, mut rx) = mpsc::channel(32);
    let mut acceptor = tokio::spawn(connections(listener, tx.clone()));
    let mut ticks = tokio::time::interval(Duration::from_millis(25));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut image_check = Instant::now();
    loop {
        tokio::select! {
            stopped = &mut acceptor => return stopped?,
            Some(call) = rx.recv() => daemon.call(call)?,
            Some(resolved) = daemon.preparing.join_next() => {
                match resolved {
                    Ok(resolved) => daemon.commit_create(resolved)?,
                    Err(err) => eprintln!("launch worker failed: {err}"),
                }
            }
            _ = ticks.tick() => {
                if image_check.elapsed() >= Duration::from_secs(1) {
                    image_check = Instant::now();
                    if platform::image_stamp(&image).ok() != Some(stamp) {
                        acceptor.abort();
                        let _ = acceptor.await;
                        platform::remove_socket(&socket)?;
                        daemon.preparing.shutdown().await;
                        daemon.drain().await;
                        break;
                    } else if !socket.try_exists()? {
                        platform::prepare_socket_dir(&socket)?;
                        let listener = UnixListener::bind(&socket)?;
                        acceptor.abort();
                        acceptor = tokio::spawn(connections(listener, tx.clone()));
                    }
                }
                daemon.tick().await?;
                daemon.finish_waits().await?;
            }
        }
    }
    Ok(())
}

async fn connections(listener: UnixListener, tx: mpsc::Sender<Call>) -> Result<()> {
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(128));
    loop {
        let (stream, _) = listener.accept().await?;
        if let Ok(permit) = permits.clone().try_acquire_owned() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = connection(stream, tx).await;
            });
        }
    }
}

async fn connection(mut stream: UnixStream, tx: mpsc::Sender<Call>) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let (read, mut write) = stream.split();
    let mut read = BufReader::new(read);
    let hello: Hello = tokio::time::timeout(Duration::from_secs(3), wire::read(&mut read))
        .await??
        .context("missing hello")?;
    wire::write(&mut write, &Hello::new(None, None)).await?;
    ensure!(hello.versions.contains(&1), "unsupported protocol");
    let request = tokio::time::timeout(Duration::from_secs(3), wire::read(&mut read))
        .await??
        .context("missing request")?;
    let (reply, receive) = oneshot::channel();
    tx.send(Call {
        token: hello.token,
        python: hello.python,
        request,
        reply,
    })
    .await
    .map_err(|_| anyhow::anyhow!("daemon stopped"))?;
    tokio::select! {
        reply = receive => write.write_all(&reply?).await?,
        _ = wire::read_line(&mut read, 1) => (),
    }
    Ok(())
}

impl Daemon {
    fn recover(&mut self) -> Result<()> {
        self.reconcile_cancellations()?;
        let handles: Vec<_> = self.threads.keys().cloned().collect();
        for handle in handles {
            let thread = self.threads.get_mut(&handle).unwrap();
            match &thread.process {
                Some(p) if p.end.is_none() => match Run::new(thread, None) {
                    Ok(run) => {
                        self.live.insert(handle, run);
                    }
                    Err(err) => Self::fault(thread, err)?,
                },
                None if !thread.status.done() => {
                    let mut effects: Vec<_> =
                        thread.unsent_unjournaled_prompt().into_iter().collect();
                    effects.push(Effect::PromptEnded(outcome(
                        thread,
                        None,
                        None,
                        Some("daemon stopped before process start"),
                    )));
                    thread.append(Entry::Reconciled { effects })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn reconcile_cancellations(&mut self) -> Result<()> {
        let children: Vec<_> = self
            .threads
            .iter()
            .filter(|(handle, thread)| {
                thread.process.as_ref().is_some_and(|p| p.end.is_none())
                    && !thread.cancelled
                    && self.ancestor_cancelled(handle)
            })
            .map(|(handle, _)| handle.clone())
            .collect();
        for child in children {
            self.threads
                .get_mut(&child)
                .unwrap()
                .append(Entry::Cancel { key: None })?;
        }
        Ok(())
    }

    fn fault(thread: &mut Thread, err: anyhow::Error) -> Result<()> {
        if err.is::<state::JournalWrite>() {
            return Err(err);
        }
        let reason = format!("{err:#}");
        if thread.fault.is_none() {
            eprintln!("{} faulted: {reason}", thread.birth.handle);
            thread.append(Entry::Fault { reason })?;
        }
        Ok(())
    }

    async fn drain(&self) {
        // Poll workers only: a synchronous journal write could defeat the deadline.
        // The successor reconciles any uncommitted results from the run log.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && self.live.values().any(Run::writes_pending) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn ancestor_cancelled(&self, handle: &str) -> bool {
        let mut current = Some(handle);
        while let Some(handle) = current {
            let Some(thread) = self.threads.get(handle) else {
                return false;
            };
            if thread.cancelled {
                return true;
            }
            current = thread.birth.parent.as_deref();
        }
        false
    }

    async fn tick(&mut self) -> Result<()> {
        let mut done = Vec::new();
        let mut idle = Vec::new();
        for (handle, run) in &mut self.live {
            let thread = self.threads.get_mut(handle).unwrap();
            if let Err(err) = run.tick(thread).await {
                if thread.fault.is_some() && run.fault_log_due() {
                    eprintln!("{handle} fault cleanup: {err:#}");
                }
                Self::fault(thread, err)?;
                run.enter_fault();
            }
            if thread.process.as_ref().unwrap().end.is_some() {
                match run.reap() {
                    Ok(false) => (),
                    Ok(true) => done.push(handle.clone()),
                    Err(err) => {
                        Self::fault(thread, err)?;
                        done.push(handle.clone());
                    }
                }
            } else if let Some(o) = &thread.outcome
                && o.status == Status::Ok
                && o.cache_deadline_ms > state::now_ms()
                && thread.fault.is_none()
                && run.warm_idle()
            {
                idle.push((o.cache_deadline_ms, handle.clone()));
            }
        }
        for handle in done {
            self.live.remove(&handle);
        }
        idle.sort_unstable();
        let excess = idle.len().saturating_sub(4);
        for (_, handle) in idle.into_iter().take(excess) {
            self.live.get_mut(&handle).unwrap().stop(false, false);
        }
        Ok(())
    }

    fn mac(&self, handle: &str, number: u64) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("valid HMAC key");
        mac.update(b"meridian-next/thread/v1\0");
        mac.update(handle.as_bytes());
        mac.update(&[0]);
        mac.update(&number.to_be_bytes());
        mac
    }

    fn token(&self, handle: &str, number: u64) -> String {
        format!(
            "{handle}.{number}.{}",
            hex::encode(self.mac(handle, number).finalize().into_bytes())
        )
    }

    fn recovering(&self, handle: &str) -> bool {
        self.live.get(handle).is_some_and(Run::recovering) && self.threads[handle].fault.is_none()
    }

    // A Python caller is named `python:<hash>` and has no thread.
    fn unsettled(&self, handle: &str) -> bool {
        let Some(thread) = self.threads.get(handle) else {
            return false;
        };
        thread.fault.is_none()
            && thread.process.as_ref().is_some_and(|p| p.end.is_none())
            && self
                .live
                .get(handle)
                .is_some_and(|run| run.recovering() || run.settling())
    }

    fn authenticate(&self, token: Option<&str>) -> std::result::Result<Option<String>, Error> {
        let Some(token) = token else {
            return Ok(None);
        };
        let invalid = || Error {
            code: "invalid_token".into(),
            message: "invalid or ended thread token".into(),
        };
        let mut fields = token.split('.');
        let handle = fields.next().ok_or_else(invalid)?;
        let number: u64 = fields
            .next()
            .and_then(|n| n.parse().ok())
            .ok_or_else(invalid)?;
        let tag = fields
            .next()
            .and_then(|tag| hex::decode(tag).ok())
            .ok_or_else(invalid)?;
        if fields.next().is_some() || self.mac(handle, number).verify_slice(&tag).is_err() {
            return Err(invalid());
        }
        let thread = self.threads.get(handle).ok_or_else(invalid)?;
        let process = thread.process.as_ref().ok_or_else(invalid)?;
        if process.number != number || process.end.is_some() || thread.fault.is_some() {
            return Err(invalid());
        }
        if self.recovering(handle) {
            return Err(recovery_error());
        }
        if !self.live.contains_key(handle)
            || !matches!(holder::lock_status(&thread.log()), Ok(Lock::Held))
        {
            return Err(invalid());
        }
        Ok(Some(handle.into()))
    }

    fn accessible(&self, caller: Option<&str>, handle: &str) -> bool {
        let mut at = self.threads.get(handle);
        while let Some(thread) = at {
            if caller.is_none_or(|c| {
                thread.birth.handle == c || thread.birth.parent.as_deref() == Some(c)
            }) {
                return true;
            }
            at = thread
                .birth
                .parent
                .as_ref()
                .and_then(|h| self.threads.get(h));
        }
        false
    }

    fn call(&mut self, call: Call) -> Result<()> {
        let Call {
            token,
            python,
            request: Request { id, input, op },
            reply,
        } = call;
        let caller = match (token.as_deref(), &python) {
            (Some(_), Some(_)) => {
                send_error(
                    reply,
                    id,
                    "invalid_token",
                    "a caller cannot present both Rust and Python identities",
                );
                return Ok(());
            }
            (None, Some(python)) => Some(format!("python:{}", state::hash(python.id.as_bytes()))),
            (token, None) => match self.authenticate(token) {
                Ok(caller) => caller,
                Err(err) => {
                    send_reply(reply, Reply::Error { id, error: err });
                    return Ok(());
                }
            },
        };
        match op.as_str() {
            "spawn.create" => {
                let Some((request, reply)) = decode::<Create>(input, reply, id) else {
                    return Ok(());
                };
                self.create(
                    Creating {
                        token,
                        caller,
                        request,
                        request_hash: String::new(),
                        native: Uuid::new_v4(),
                        id,
                        reply,
                    },
                    python,
                )?;
            }
            "spawn.show" => {
                let Some((target, reply)) = decode::<Target>(input, reply, id) else {
                    return Ok(());
                };
                if self.accessible(caller.as_deref(), &target.handle) {
                    if self.recovering(&target.handle) {
                        send_reply(reply, recovering(id));
                        return Ok(());
                    }
                    let mut value = show(&self.threads[&target.handle]);
                    value["open_asks"] = json!(
                        self.live
                            .get(&target.handle)
                            .into_iter()
                            .flat_map(Run::open_asks)
                            .collect::<Vec<_>>()
                    );
                    send_ok(reply, id, value);
                } else if caller.is_none()
                    && let Some(reason) = self.unavailable.get(&target.handle)
                {
                    send_error(reply, id, "journal_unavailable", reason);
                } else {
                    send_error(reply, id, "not_found", "no accessible thread");
                }
            }
            "spawn.wait" => {
                let Some((request, reply)) = decode::<Wait>(input, reply, id) else {
                    return Ok(());
                };
                self.wait(caller, request, id, reply);
            }
            "spawn.answer" => {
                let Some((request, reply)) = decode::<wire::Answer>(input, reply, id) else {
                    return Ok(());
                };
                self.answer(caller, request, id, reply)?;
            }
            "spawn.cancel" => {
                let Some((request, reply)) = decode::<Cancel>(input, reply, id) else {
                    return Ok(());
                };
                self.cancel(caller, request, id, reply)?;
            }
            _ => send_error(reply, id, "unknown_operation", "unsupported operation"),
        }
        Ok(())
    }

    fn create(&mut self, mut creating: Creating, python: Option<PythonCaller>) -> Result<()> {
        let request = &creating.request;
        creating.request_hash = state::hash(&serde_json::to_vec(&(
            &request.cwd,
            &request.agent,
            &request.prompt,
            &request.model,
            &request.desc,
        ))?);
        if let Some(prior) = self.check_create_key(&creating) {
            send_reply(creating.reply, prior);
            return Ok(());
        }
        let Creating {
            ref caller,
            ref mut request,
            id,
            ..
        } = creating;
        if request.env.contains_key(wire::PYTHON_BOUNDARY) || request.prompt.len() > 1024 * 1024 {
            send_error(
                creating.reply,
                id,
                "invalid_input",
                "Python caller or oversized prompt",
            );
            return Ok(());
        }
        let env = launch::filtered(std::mem::take(&mut request.env));
        let home = self.home.clone();
        let parent = caller
            .as_ref()
            .and_then(|name| self.threads.get(name))
            .map(|thread| thread.process.as_ref().unwrap().recipe.limits.clone());
        self.preparing.spawn(async move {
            let prepared = launch::resolve(
                &home,
                &creating.request,
                python,
                parent,
                env,
                creating.native,
            )
            .await;
            Resolved {
                request: creating,
                prepared,
            }
        });
        Ok(())
    }

    fn check_create_key(&self, creating: &Creating) -> Option<Reply> {
        let Creating {
            caller,
            request,
            request_hash,
            id,
            ..
        } = creating;
        let id = *id;
        if self.key_elsewhere(caller, request.key, "create") {
            return Some(error(
                id,
                "request_key_conflict",
                "key already used with another operation",
            ));
        }
        let key = (caller.clone(), request.key);
        if let Some(handle) = self.creates.get(&key) {
            let thread = &self.threads[handle];
            if thread.birth.request_hash != *request_hash {
                return Some(error(
                    id,
                    "request_key_conflict",
                    "key already used with different input",
                ));
            }
            return Some(if self.recovering(handle) {
                recovering(id)
            } else {
                Reply::Ok {
                    id,
                    ok: show(thread),
                }
            });
        }
        None
    }

    fn commit_create(&mut self, resolved: Resolved) -> Result<()> {
        let Resolved {
            request: creating,
            prepared,
        } = resolved;
        if creating.reply.is_closed() {
            return Ok(());
        }
        if let Err(error) = self.authenticate(creating.token.as_deref()) {
            send_reply(
                creating.reply,
                Reply::Error {
                    id: creating.id,
                    error,
                },
            );
            return Ok(());
        }
        if let Some(prior) = self.check_create_key(&creating) {
            send_reply(creating.reply, prior);
            return Ok(());
        }
        let Creating {
            request,
            caller,
            native,
            request_hash,
            id,
            reply,
            ..
        } = creating;
        if let Some(parent) = caller.as_deref()
            && self.ancestor_cancelled(parent)
        {
            send_error(reply, id, "launch_refused", "caller has been cancelled");
            return Ok(());
        }
        let launch::Prepared {
            project_id,
            recipe,
            env,
            files,
        } = match prepared {
            Ok(value) => value,
            Err(err) => {
                send_error(reply, id, "launch_refused", format!("{err:#}"));
                return Ok(());
            }
        };
        let key = (caller.clone(), request.key);
        let handle = format!("p{}", self.next);
        let Some(next) = self.next.checked_add(1) else {
            send_error(
                reply,
                id,
                "handle_space_exhausted",
                "thread handle space exhausted",
            );
            return Ok(());
        };
        self.next = next;
        let dir = self
            .home
            .join("state/projects")
            .join(&project_id)
            .join("threads")
            .join(&handle);
        let birth = Birth {
            handle: handle.clone(),
            parent: caller,
            project: project_id,
            agent: request.agent,
            description: request.desc,
            native_id: native,
            prompt_id: Uuid::new_v4(),
            limits: recipe.limits.clone(),
            request_key: request.key,
            request_hash,
        };
        let mut thread = match state::create_thread(dir, birth) {
            Ok(thread) => thread,
            Err(err) if err.is::<state::JournalWrite>() => return Err(err),
            Err(err) => {
                send_error(reply, id, "launch_refused", format!("{err:#}"));
                return Ok(());
            }
        };
        let number = 1;
        thread.append(Entry::Start { number, recipe })?;
        crash("after_journal_start");
        let run = (|| {
            let mut run = Run::new(&thread, Some(request.prompt))?;
            let cwd = thread.process.as_ref().unwrap().recipe.cwd.clone();
            let argv = thread.process.as_ref().unwrap().recipe.argv.clone();
            let log = thread.log();
            let socket = platform::socket_path(&log)?;
            let holder = self.holder.clone();
            let token = self.token(&handle, number);
            let env = launch::child_env(env, &self.home, &self.shim, token)?;
            run.launch(tokio::task::spawn_blocking(move || {
                for file in files {
                    state::atomic(&file.path, file.contents.as_bytes())?;
                }
                fs::create_dir_all(log.parent().unwrap())?;
                holder::start(&holder, &log, &socket, &cwd, &argv, env)
            }));
            Ok(run)
        })();
        match run {
            Ok(run) => {
                self.live.insert(handle.clone(), run);
            }
            Err(err) => {
                Self::fault(&mut thread, err)?;
                thread.append(Entry::Reconciled {
                    effects: vec![Effect::ProcessEnded(state::End {
                        code: None,
                        signal: None,
                        incomplete_cleanup: false,
                        reason: None,
                    })],
                })?;
            }
        }
        let value = show(&thread);
        self.threads.insert(handle.clone(), thread);
        self.creates.insert(key, handle);
        send_ok(reply, id, value);
        Ok(())
    }

    fn cancel(
        &mut self,
        caller: Option<String>,
        request: Cancel,
        id: u64,
        reply: Respond,
    ) -> Result<()> {
        if !self.accessible(caller.as_deref(), &request.handle) {
            send_error(reply, id, "not_found", "no accessible thread");
            return Ok(());
        }
        if self.threads.values().any(|t| {
            t.cancel_keys.contains(&(caller.clone(), request.key))
                && t.birth.handle != request.handle
        }) || self.key_elsewhere(&caller, request.key, "cancel")
        {
            send_error(
                reply,
                id,
                "request_key_conflict",
                "key already used with different input",
            );
            return Ok(());
        }
        let thread = self.threads.get_mut(&request.handle).unwrap();
        let key = (caller, request.key);
        if !thread.cancel_keys.contains(&key) {
            thread.append(Entry::Cancel { key: Some(key) })?;
        }
        crash("after_cancel_root");
        self.reconcile_cancellations()?;
        send_ok(
            reply,
            id,
            json!({"handle": request.handle, "cancel_requested": true}),
        );
        Ok(())
    }

    fn answer_request(&self, key: &Key) -> Option<(&Thread, &state::Intent)> {
        self.threads.values().find_map(|t| {
            t.intents
                .values()
                .find(|i| i.request.as_ref() == Some(key))
                .map(|i| (t, i))
        })
    }

    fn answer(
        &mut self,
        caller: Option<String>,
        request: wire::Answer,
        id: u64,
        reply: Respond,
    ) -> Result<()> {
        let wire::Answer {
            key,
            handle,
            ask,
            decision: wire::AnswerDecision::Deny,
        } = request;
        if !self.accessible(caller.as_deref(), &handle) {
            send_error(reply, id, "not_found", "no accessible thread");
        } else if self.recovering(&handle) {
            send_reply(reply, recovering(id));
        } else if self.key_elsewhere(&caller, key, "answer") {
            send_error(
                reply,
                id,
                "request_key_conflict",
                "key already used with another operation",
            );
        } else if let Some((thread, intent)) = self.answer_request(&(caller.clone(), key)) {
            if thread.birth.handle == handle && intent.ask.as_deref() == Some(&ask) {
                send_ok(
                    reply,
                    id,
                    json!({"intent": intent.id, "state": intent.state}),
                );
            } else {
                send_error(
                    reply,
                    id,
                    "request_key_conflict",
                    "key already used with different input",
                );
            }
        } else {
            let thread = self.threads.get_mut(&handle).unwrap();
            let Some(run) = self
                .live
                .get_mut(&handle)
                .filter(|r| r.answerable(thread, &ask))
            else {
                send_error(reply, id, "not_answerable", "ask is not open for an answer");
                return Ok(());
            };
            let intent = match run.answer(thread, meridian_harness::AskId(ask), Some((caller, key)))
            {
                Ok(intent) => intent,
                Err(err) => {
                    let reason = format!("{err:#}");
                    Self::fault(thread, err)?;
                    run.enter_fault();
                    send_error(reply, id, "thread_faulted", reason);
                    return Ok(());
                }
            };
            send_ok(
                reply,
                id,
                json!({"intent": intent, "state": thread.intents[&intent].state}),
            );
        }
        Ok(())
    }

    fn key_elsewhere(&self, caller: &Option<String>, key: Uuid, op: &str) -> bool {
        (op != "answer" && self.answer_request(&(caller.clone(), key)).is_some())
            || (op != "create" && self.creates.contains_key(&(caller.clone(), key)))
            || (op != "wait"
                && caller
                    .as_ref()
                    .and_then(|c| self.threads.get(c))
                    .is_some_and(|t| t.waits.contains_key(&key)))
            || (op != "cancel"
                && self
                    .threads
                    .values()
                    .any(|t| t.cancel_keys.contains(&(caller.clone(), key))))
    }

    fn wait(&mut self, caller: Option<String>, request: Wait, id: u64, reply: Respond) {
        if self.key_elsewhere(&caller, request.key, "wait") {
            send_error(
                reply,
                id,
                "request_key_conflict",
                "key already used with another operation",
            );
            return;
        }
        let existing = caller
            .as_ref()
            .and_then(|c| self.threads.get(c))
            .and_then(|t| t.waits.get(&request.key))
            .map(|(input, timeout, handles)| (input, *timeout, handles))
            .or_else(|| {
                self.waits
                    .iter()
                    .find(|wait| wait.caller == caller && wait.request.key == request.key)
                    .map(|wait| {
                        (
                            &wait.request.handles,
                            wait.request.timeout_ms,
                            &wait.handles,
                        )
                    })
            });
        let handles = if let Some((original, timeout_ms, handles)) = existing {
            if *original != request.handles || timeout_ms != request.timeout_ms {
                send_error(
                    reply,
                    id,
                    "request_key_conflict",
                    "key already used with different input",
                );
                return;
            }
            handles.clone()
        } else if request.handles.is_empty() {
            self.threads
                .values()
                .filter(|t| {
                    !t.status.done()
                        && t.birth.parent.as_ref() == caller.as_ref()
                        && Some(&t.birth.handle) != caller.as_ref()
                })
                .map(|t| t.birth.handle.clone())
                .collect()
        } else {
            request.handles.clone()
        };
        if !handles
            .iter()
            .all(|h| self.accessible(caller.as_deref(), h) && Some(h) != caller.as_ref())
        {
            send_error(reply, id, "not_found", "no accessible child thread");
            return;
        }
        if handles.iter().any(|h| self.recovering(h)) {
            send_reply(reply, recovering(id));
            return;
        }
        let until =
            Instant::now() + Duration::from_millis(request.timeout_ms.min(24 * 60 * 60 * 1000));
        self.waits.push(PendingWait {
            caller,
            request,
            handles,
            id,
            reply,
            until,
            delivery: None,
        });
    }

    async fn finish_waits(&mut self) -> Result<()> {
        let mut open = Vec::new();
        for mut wait in std::mem::take(&mut self.waits) {
            if wait.reply.is_closed() {
                continue;
            }
            let unsettled = wait.caller.as_deref().is_some_and(|h| self.unsettled(h))
                || wait.handles.iter().any(|h| self.unsettled(h));
            if unsettled && Instant::now() < wait.until {
                open.push(wait);
                continue;
            }
            if let Some(job) = wait.delivery.take() {
                if !job.is_finished() {
                    wait.delivery = Some(job);
                    open.push(wait);
                    continue;
                }
                match job
                    .await
                    .context("preparing wait reply")
                    .and_then(|result| result)
                {
                    Ok(delivery) => self.deliver_wait(wait, delivery)?,
                    Err(err) => send_error(
                        wait.reply,
                        wait.id,
                        "wait_delivery_failed",
                        format!("{err:#}"),
                    ),
                }
                continue;
            }
            let timed_out =
                unsettled || wait.handles.iter().any(|h| !self.threads[h].status.done());
            if timed_out && Instant::now() < wait.until {
                open.push(wait);
                continue;
            }
            let mut rows = Vec::new();
            let mut owed = BTreeSet::new();
            let mut reports = Vec::new();
            for handle in &wait.handles {
                let thread = &self.threads[handle];
                if thread.status == Status::Ok {
                    reports.push(thread.report());
                }
                if thread.status.done()
                    && wait.caller.is_some()
                    && thread.birth.parent == wait.caller
                {
                    owed.insert(thread.birth.prompt_id);
                }
                rows.push(show(thread));
            }
            let id = wait.id;
            wait.delivery = Some(tokio::task::spawn_blocking(move || {
                for path in reports {
                    let file = fs::File::open(&path)
                        .with_context(|| format!("cannot open report {}", path.display()))?;
                    ensure!(
                        file.metadata()?.is_file(),
                        "not a report file: {}",
                        path.display()
                    );
                }
                let ok = json!({ "threads": rows, "timed_out": timed_out });
                let reply = wire::encode(&Reply::Ok { id, ok })?;
                Ok(WaitDelivery {
                    reply,
                    owed,
                    timed_out,
                })
            }));
            open.push(wait);
        }
        self.waits = open;
        Ok(())
    }

    fn deliver_wait(&mut self, wait: PendingWait, delivery: WaitDelivery) -> Result<()> {
        if self.key_elsewhere(&wait.caller, wait.request.key, "wait") {
            send_error(
                wait.reply,
                wait.id,
                "request_key_conflict",
                "key already used with another operation",
            );
            return Ok(());
        }
        let WaitDelivery {
            reply,
            mut owed,
            timed_out,
        } = delivery;
        if let Some(parent) = wait.caller.as_ref().and_then(|c| self.threads.get_mut(c)) {
            owed.retain(|id| !parent.consumed.contains(id));
            if let Some((original, timeout_ms, handles)) = parent.waits.get(&wait.request.key)
                && (*original != wait.request.handles
                    || *timeout_ms != wait.request.timeout_ms
                    || *handles != wait.handles)
            {
                send_error(
                    wait.reply,
                    wait.id,
                    "request_key_conflict",
                    "key already used with different input",
                );
                return Ok(());
            }
            // A timeout is a checkpoint, never a partial consumption.
            if !timed_out && !owed.is_empty() && !parent.waits.contains_key(&wait.request.key) {
                parent.append(Entry::Consumed {
                    key: wait.request.key,
                    input: wait.request.handles,
                    timeout_ms: wait.request.timeout_ms,
                    handles: wait.handles,
                    prompts: owed.into_iter().collect(),
                })?;
            }
        }
        let _ = wait.reply.send(reply);
        Ok(())
    }
}

fn show(t: &Thread) -> Value {
    let p = t.process.as_ref();
    let exit = p.and_then(|p| p.end.as_ref());
    json!({
        "handle": t.birth.handle, "status": t.status, "harness": meridian_harness::claude::NAME,
        "agent": t.birth.agent, "description": t.birth.description,
        "model": p.and_then(|p| p.recipe.model.as_ref()),
        "native_session_id": t.native_bound.then_some(t.birth.native_id), "intents": t.intents.values().collect::<Vec<_>>(),
        "process_numbers": p.map(|p| vec![p.number]).unwrap_or_default(),
        "process": if t.fault.is_some() { "faulted" } else if exit.is_some() { "dormant" } else if p.is_some() { "open" } else { "not_started" },
        "exit": exit,
        "cost_usd": t.outcome.as_ref().and_then(|o| o.cost_usd),
        "reason": t.fault.as_ref().or_else(|| t.outcome.as_ref().and_then(|o| o.reason.as_ref())),
        "report_path": (t.status == Status::Ok).then(|| t.report()),
    })
}

fn recovery_error() -> Error {
    Error {
        code: "recovering".into(),
        message: "thread is recovering; check run/daemon.stderr and the thread's holder.stderr if the holder has not answered".into(),
    }
}

fn recovering(id: u64) -> Reply {
    Reply::Error {
        id,
        error: recovery_error(),
    }
}

fn error(id: u64, code: &str, message: impl Into<String>) -> Reply {
    Reply::Error {
        id,
        error: Error {
            code: code.into(),
            message: message.into(),
        },
    }
}

fn send_error(reply: Respond, id: u64, code: &str, message: impl Into<String>) {
    send_reply(reply, error(id, code, message));
}

fn send_ok(reply: Respond, id: u64, ok: Value) {
    send_reply(reply, Reply::Ok { id, ok });
}

fn send_reply(reply: Respond, value: Reply) {
    let id = match &value {
        Reply::Ok { id, .. } | Reply::Error { id, .. } => *id,
    };
    let bytes = wire::encode(&value).unwrap_or_else(|_| {
        wire::encode(&error(
            id,
            "reply_too_large",
            "daemon reply exceeds the wire limit",
        ))
        .expect("fixed fallback fits the protocol")
    });
    let _ = reply.send(bytes);
}

fn decode<T: serde::de::DeserializeOwned>(
    input: Value,
    reply: Respond,
    id: u64,
) -> Option<(T, Respond)> {
    match serde_json::from_value(input) {
        Ok(input) => Some((input, reply)),
        Err(e) => {
            send_error(reply, id, "invalid_input", e.to_string());
            None
        }
    }
}
