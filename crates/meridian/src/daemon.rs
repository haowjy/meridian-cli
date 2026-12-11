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
};
use uuid::Uuid;

use crate::{
    crash,
    holder::{self, Lock},
    launch, platform,
    run::{Run, outcome},
    state::{self, Birth, Effect, Entry, Limits, Sandbox, Status, Thread},
    wire::{self, Cancel, Create, Error, Hello, PythonCaller, Reply, Request, Target, Wait},
};

type Key = (Option<String>, Uuid);
type Respond = oneshot::Sender<Reply>;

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
}

struct Daemon {
    home: PathBuf,
    key: Vec<u8>,
    shim: PathBuf,
    holder: PathBuf,
    next: u64,
    creates: BTreeMap<Key, String>,
    threads: BTreeMap<String, Thread>,
    live: BTreeMap<String, Run>,
    waits: Vec<PendingWait>,
}

pub async fn serve(home: PathBuf, image: PathBuf) -> Result<()> {
    let run_dir = home.join("run");
    fs::create_dir_all(&run_dir)?;
    let lock = state::lock_file(&run_dir.join("daemon.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
    }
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
    let threads = state::load_threads(&home)?;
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
    let holder = if holder.is_file() {
        holder
    } else {
        real_image.with_file_name("meridian-hold")
    };
    let shim = launch::shim(&home, &image)?;
    let next = threads
        .keys()
        .map(|p| {
            p.strip_prefix('p')
                .context("invalid handle")?
                .parse::<u64>()
                .map_err(Into::into)
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .max()
        .unwrap_or(0)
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
        live: BTreeMap::new(),
        waits: Vec::new(),
    };
    let socket = platform::socket_path(&daemon.home.join("run/daemon"))?;
    platform::remove_socket(&socket)?;
    daemon.recover().await?;
    let mut listener = Some(UnixListener::bind(&socket)?);
    let (tx, mut rx) = mpsc::channel(32);
    let mut ticks = tokio::time::interval(Duration::from_millis(25));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut image_check = Instant::now();
    let mut upgrading = false;
    let connections = std::sync::Arc::new(tokio::sync::Semaphore::new(128));
    loop {
        tokio::select! {
            accepted = accept(listener.as_ref()) => {
                let stream = accepted?;
                if let Ok(permit) = connections.clone().try_acquire_owned() {
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = connection(stream, tx).await;
                    });
                }
            }
            Some(call) = rx.recv(), if !upgrading => daemon.call(call).await?,
            _ = ticks.tick() => {
                if image_check.elapsed() >= Duration::from_secs(1) {
                    image_check = Instant::now();
                    if !upgrading && platform::image_stamp(&image).ok() != Some(stamp) {
                        upgrading = true;
                        listener.take();
                        platform::remove_socket(&socket)?;
                        daemon.waits.clear();
                    } else if !upgrading && !socket.try_exists()? {
                        listener = Some(UnixListener::bind(&socket)?);
                    }
                }
                daemon.tick(!upgrading).await?;
                daemon.finish_waits()?;
                if upgrading && !daemon.live.iter().any(|(h, run)| {
                    let thread = &daemon.threads[h];
                    thread.intents.values().any(|i| i.state.in_flight())
                        || run.has_prompt_pending()
                }) {
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn accept(listener: Option<&UnixListener>) -> std::io::Result<UnixStream> {
    match listener {
        Some(listener) => listener.accept().await.map(|(socket, _)| socket),
        None => std::future::pending().await,
    }
}

async fn connection(mut stream: UnixStream, tx: mpsc::Sender<Call>) -> Result<()> {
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
        reply = receive => wire::write(&mut write, &reply?).await?,
        _ = wire::read_line(&mut read, 1) => (),
    }
    Ok(())
}

impl Daemon {
    async fn recover(&mut self) -> Result<()> {
        let handles: Vec<_> = self.threads.keys().cloned().collect();
        for handle in handles {
            let cancelled = self.ancestor_cancelled(&handle);
            let thread = self.threads.get_mut(&handle).unwrap();
            if cancelled && !thread.cancelled && !thread.status.done() {
                thread.append(Entry::Cancel { key: None })?;
            }
            match &thread.process {
                Some(p) if p.end.is_none() => {
                    self.live.insert(handle, Run::new(thread, None, None)?);
                }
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
        let start = Instant::now();
        loop {
            self.tick(true).await?;
            if self
                .live
                .iter()
                .all(|(handle, run)| run.settled(&self.threads[handle]))
            {
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "holder did not admit recovery writer"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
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

    async fn tick(&mut self, accept_new: bool) -> Result<()> {
        let mut done = Vec::new();
        let mut idle = Vec::new();
        for (handle, run) in &mut self.live {
            let thread = self.threads.get_mut(handle).unwrap();
            run.tick(thread, accept_new)
                .await
                .with_context(|| format!("following holder for {handle}"))?;
            if thread.process.as_ref().unwrap().end.is_some() {
                if run.reap()? {
                    done.push(handle.clone());
                }
            } else if let Some(o) = &thread.outcome
                && o.status == Status::Ok
                && o.cache_deadline_ms > state::now_ms()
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
            self.live.get_mut(&handle).unwrap().stop(false).await;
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

    fn authenticate(&self, token: Option<String>) -> Result<Option<String>> {
        let Some(token) = token else {
            return Ok(None);
        };
        let invalid = || anyhow::anyhow!("invalid or ended thread token");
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
        ensure!(
            fields.next().is_none() && self.mac(handle, number).verify_slice(&tag).is_ok(),
            "invalid or ended thread token"
        );
        let thread = self.threads.get(handle).ok_or_else(invalid)?;
        let process = thread.process.as_ref().ok_or_else(invalid)?;
        ensure!(
            process.number == number
                && process.end.is_none()
                && matches!(holder::lock_status(&thread.log())?, Lock::Held),
            "invalid or ended thread token"
        );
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

    async fn call(&mut self, call: Call) -> Result<()> {
        let Call {
            token,
            python,
            request: Request { id, input, op },
            reply,
        } = call;
        let caller = match (token, &python) {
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
                    send_error(reply, id, "invalid_token", err.to_string());
                    return Ok(());
                }
            },
        };
        match op.as_str() {
            "spawn.create" => {
                let Some((request, reply)) = decode::<Create>(input, reply, id) else {
                    return Ok(());
                };
                self.create(caller, python, request, id, reply).await?;
            }
            "spawn.show" => {
                let Some((target, reply)) = decode::<Target>(input, reply, id) else {
                    return Ok(());
                };
                if self.accessible(caller.as_deref(), &target.handle) {
                    let mut value = show(&self.threads[&target.handle]);
                    value["open_asks"] = json!(
                        self.live
                            .get(&target.handle)
                            .into_iter()
                            .flat_map(Run::open_asks)
                            .collect::<Vec<_>>()
                    );
                    send_ok(reply, id, value);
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
                self.answer(caller, request, id, reply).await?;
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

    async fn create(
        &mut self,
        caller: Option<String>,
        python: Option<PythonCaller>,
        mut request: Create,
        id: u64,
        reply: Respond,
    ) -> Result<()> {
        let request_hash = state::hash(&serde_json::to_vec(&(
            &request.cwd,
            &request.agent,
            &request.prompt,
            &request.model,
            &request.desc,
        ))?);
        if self.key_elsewhere(&caller, request.key, "create") {
            send_error(
                reply,
                id,
                "request_key_conflict",
                "key already used with another operation",
            );
            return Ok(());
        }
        let key = (caller.clone(), request.key);
        if let Some(handle) = self.creates.get(&key) {
            let thread = &self.threads[handle];
            if thread.birth.request_hash != request_hash {
                send_error(
                    reply,
                    id,
                    "request_key_conflict",
                    "key already used with different input",
                );
            } else {
                send_ok(reply, id, show(thread));
            }
            return Ok(());
        }
        if request.env.contains_key(wire::PYTHON_BOUNDARY) || request.prompt.len() > 1024 * 1024 {
            send_error(
                reply,
                id,
                "invalid_input",
                "Python caller or oversized prompt",
            );
            return Ok(());
        }
        let env = launch::filtered(std::mem::take(&mut request.env));
        let native = Uuid::new_v4();
        let prepared = async {
            let cwd = request
                .cwd
                .canonicalize()
                .context("cannot resolve workspace")?;
            ensure!(
                cwd.is_dir() && !request.agent.is_empty() && !request.prompt.is_empty(),
                "workspace, agent and prompt are required"
            );
            let parent = caller
                .as_ref()
                .and_then(|name| self.threads.get(name))
                .map(|thread| &thread.process.as_ref().unwrap().recipe.limits);
            let python_workspace = python
                .as_ref()
                .map(|p| p.workspace.canonicalize())
                .transpose()?;
            let workspace = parent
                .map(|p| p.workspace.as_path())
                .or(python_workspace.as_deref());
            let project = launch::project(&cwd, workspace)?;
            let mut sandbox = Sandbox::Default;
            let mut remaining_depth = project.max_depth;
            if let Some(python) = &python {
                let boundary = &python.boundary;
                ensure!(
                    boundary.spawn == Some(true),
                    "Python caller does not have spawn capability"
                );
                let available = python
                    .max_depth
                    .unwrap_or(project.max_depth)
                    .min(project.max_depth)
                    .saturating_sub(python.depth);
                ensure!(available > 0, "Python caller cannot spawn at this depth");
                remaining_depth = available - 1;
                sandbox = boundary.sandbox;
                if boundary.pid_namespace.is_some()
                    && boundary.pid_namespace != platform::namespace()
                {
                    sandbox = sandbox.min(Sandbox::ReadOnly);
                }
            }
            if let Some(parent) = parent {
                ensure!(
                    parent.may_spawn && parent.remaining_depth > 0,
                    "caller cannot spawn at this depth"
                );
                ensure!(
                    !self.ancestor_cancelled(caller.as_deref().unwrap()),
                    "caller has been cancelled"
                );
                remaining_depth = remaining_depth.min(parent.remaining_depth - 1);
                sandbox = sandbox.min(parent.sandbox);
            }
            let limits = Limits {
                sandbox,
                workspace: project.workspace.clone(),
                may_spawn: remaining_depth > 0,
                remaining_depth,
            };
            let recipe =
                launch::prepare(&self.home, &cwd, &request, &env, &project, limits, native).await?;
            Ok::<_, anyhow::Error>((project, recipe))
        }
        .await;
        let (project, recipe) = match prepared {
            Ok(value) => value,
            Err(err) => {
                send_error(reply, id, "launch_refused", format!("{err:#}"));
                return Ok(());
            }
        };
        if let Some(thread) = caller.as_ref().and_then(|p| self.threads.get(p))
            && !matches!(holder::lock_status(&thread.log())?, Lock::Held)
        {
            send_error(
                reply,
                id,
                "invalid_token",
                "thread ended during launch resolution",
            );
            return Ok(());
        }
        let handle = format!("p{}", self.next);
        self.next = self.next.checked_add(1).context("handle space exhausted")?;
        let dir = self
            .home
            .join("state/projects")
            .join(&project.id)
            .join("threads")
            .join(&handle);
        let birth = Birth {
            handle: handle.clone(),
            parent: caller,
            project: project.id,
            agent: request.agent,
            description: request.desc,
            native_id: native,
            prompt_id: Uuid::new_v4(),
            limits: recipe.limits.clone(),
            request_key: request.key,
            request_hash,
        };
        let mut thread = state::create_thread(dir, birth)?;
        let runs = thread.dir.join("runs");
        fs::create_dir_all(&runs)?;
        let mut number = 1;
        while runs.join(format!("{number}.log")).try_exists()? {
            number += 1;
        }
        let token = self.token(&handle, number);
        let env = launch::child_env(env, &self.home, &self.shim, token)?;
        thread.append(Entry::Start { number, recipe })?;
        crash("after_journal_start");
        let log = thread.log();
        let process = thread.process.as_ref().unwrap();
        let socket = platform::socket_path(&log)?;
        let launched = holder::start(
            &self.holder,
            &log,
            &socket,
            &process.recipe.cwd,
            &process.recipe.argv,
            env,
        );
        let run = match launched {
            Ok(launched) => Run::new(&thread, Some(launched), Some(request.prompt))?,
            Err(_) => Run::new(&thread, None, None)?,
        };
        self.live.insert(handle.clone(), run);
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
        let descendants: Vec<_> = self
            .live
            .keys()
            .filter(|h| self.accessible(Some(&request.handle), h))
            .cloned()
            .collect();
        for handle in descendants {
            let child = self.threads.get_mut(&handle).unwrap();
            if !child.cancelled {
                child.append(Entry::Cancel { key: None })?;
            }
        }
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

    async fn answer(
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
            let intent = run
                .answer(thread, meridian_harness::AskId(ask), Some((caller, key)))
                .await?;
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
            .and_then(|t| t.waits.get(&request.key));
        let handles = if let Some((original, timeout_ms, handles)) = existing {
            if *original != request.handles || *timeout_ms != request.timeout_ms {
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
                    t.birth.parent.as_ref() == caller.as_ref()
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
        let until =
            Instant::now() + Duration::from_millis(request.timeout_ms.min(24 * 60 * 60 * 1000));
        self.waits.push(PendingWait {
            caller,
            request,
            handles,
            id,
            reply,
            until,
        });
    }

    fn finish_waits(&mut self) -> Result<()> {
        let mut open = Vec::new();
        for wait in std::mem::take(&mut self.waits) {
            if wait.reply.is_closed() {
                continue;
            }
            let timed_out = wait.handles.iter().any(|h| !self.threads[h].status.done());
            if timed_out && Instant::now() < wait.until {
                open.push(wait);
                continue;
            }
            if self.key_elsewhere(&wait.caller, wait.request.key, "wait") {
                send_error(
                    wait.reply,
                    wait.id,
                    "request_key_conflict",
                    "key already used with another operation",
                );
                continue;
            }
            let mut rows = Vec::new();
            let mut owed = BTreeSet::new();
            for handle in &wait.handles {
                let thread = &self.threads[handle];
                let mut value = show(thread);
                if thread.status == Status::Ok {
                    value["report"] = Value::String(fs::read_to_string(thread.report())?);
                }
                if thread.status.done()
                    && wait.caller.is_some()
                    && thread.birth.parent == wait.caller
                {
                    owed.insert(thread.birth.prompt_id);
                }
                rows.push(value);
            }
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
                    continue;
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
            send_ok(
                wait.reply,
                wait.id,
                json!({ "threads": rows, "timed_out": timed_out }),
            );
        }
        self.waits = open;
        Ok(())
    }
}

fn show(t: &Thread) -> Value {
    let p = t.process.as_ref();
    let exit = p.and_then(|p| p.end.as_ref());
    json!({
        "handle": t.birth.handle, "status": t.status, "harness": "claude",
        "agent": t.birth.agent, "description": t.birth.description,
        "model": p.and_then(|p| p.recipe.model.as_ref()),
        "native_session_id": t.native_bound.then_some(t.birth.native_id), "intents": t.intents.values().collect::<Vec<_>>(),
        "process_numbers": p.map(|p| vec![p.number]).unwrap_or_default(),
        "process": if exit.is_some() { "dormant" } else if p.is_some() { "open" } else { "not_started" },
        "exit": exit,
        "cost_usd": t.outcome.as_ref().and_then(|o| o.cost_usd),
        "reason": t.outcome.as_ref().and_then(|o| o.reason.as_ref()),
        "report_path": (t.status == Status::Ok).then(|| t.report()),
    })
}

fn send_error(reply: Respond, id: u64, code: &str, message: impl Into<String>) {
    let _ = reply.send(Reply::Error {
        id,
        error: Error {
            code: code.into(),
            message: message.into(),
        },
    });
}
fn send_ok(reply: Respond, id: u64, ok: Value) {
    let _ = reply.send(Reply::Ok { id, ok });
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
