use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug)]
pub struct JournalWrite(anyhow::Error);

impl std::fmt::Display for JournalWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "journal commit failed: {:#}", self.0)
    }
}

impl std::error::Error for JournalWrite {}

#[derive(Clone, Serialize, Deserialize)]
pub struct Limits {
    pub sandbox: Sandbox,
    pub workspace: PathBuf,
    pub may_spawn: bool,
    pub remaining_depth: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
    #[default]
    Default,
}

#[derive(Serialize, Deserialize)]
pub struct Birth {
    pub handle: String,
    pub parent: Option<String>,
    pub project: String,
    pub agent: String,
    pub description: Option<String>,
    pub native_id: Uuid,
    pub prompt_id: Uuid,
    pub limits: Limits,
    pub request_key: Uuid,
    pub request_hash: String,
}

#[derive(Serialize, Deserialize)]
pub struct Recipe {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub limits: Limits,
    pub policy: String,
    pub system_prompt: Option<String>,
    pub cache_secs: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentState {
    Journaled,
    Sent,
    Accepted,
    NotSent,
    Unknown,
}
impl IntentState {
    pub fn in_flight(self) -> bool {
        matches!(self, Self::Journaled | Self::Sent)
    }
}
impl From<meridian_harness::IntentState> for IntentState {
    fn from(state: meridian_harness::IntentState) -> Self {
        use meridian_harness::IntentState as S;
        match state {
            S::Sent => Self::Sent,
            S::Accepted => Self::Accepted,
            S::NotSent => Self::NotSent,
            S::Unknown => Self::Unknown,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Intent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<(Option<String>, Uuid)>,
    pub id: Uuid,
    pub ask: Option<String>,
    pub state: IntentState,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Running,
    Ok,
    Failed,
    Cancelled,
}
impl Status {
    pub fn done(self) -> bool {
        !matches!(self, Self::Starting | Self::Running)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Outcome {
    pub status: Status,
    pub cost_usd: Option<f64>,
    pub cache_deadline_ms: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct End {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub incomplete_cleanup: bool,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Effect {
    #[serde(rename = "native.bound")]
    NativeBound,
    #[serde(rename = "intent.state")]
    IntentState { id: Uuid, state: IntentState },
    #[serde(rename = "turn.started")]
    TurnStarted,
    #[serde(rename = "prompt.ended")]
    PromptEnded(Outcome),
    #[serde(rename = "process.ended")]
    ProcessEnded(End),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Entry {
    #[serde(rename = "thread.born")]
    Born(Birth),
    #[serde(rename = "process.started")]
    Start { number: u64, recipe: Recipe },
    #[serde(rename = "intent.journaled")]
    IntentJournaled(Intent),
    #[serde(rename = "log.applied")]
    Log {
        seq: u64,
        end: u64,
        effects: Vec<Effect>,
    },
    #[serde(rename = "process.reconciled")]
    Reconciled { effects: Vec<Effect> },
    #[serde(rename = "prompt.cancel_requested")]
    Cancel { key: Option<(Option<String>, Uuid)> },
    #[serde(rename = "thread.faulted")]
    Fault { reason: String },
    #[serde(rename = "wait.consumed")]
    Consumed {
        key: Uuid,
        input: Vec<String>,
        timeout_ms: u64,
        handles: Vec<String>,
        prompts: Vec<Uuid>,
    },
}

pub struct Process {
    pub number: u64,
    pub recipe: Recipe,
    pub end: Option<End>,
    pub cursor: (u64, u64),
}

pub struct Thread {
    pub dir: PathBuf,
    pub birth: Birth,
    pub process: Option<Process>,
    pub intents: BTreeMap<Uuid, Intent>,
    pub status: Status,
    pub native_bound: bool,
    pub outcome: Option<Outcome>,
    pub cancelled: bool,
    pub fault: Option<String>,
    pub waits: BTreeMap<Uuid, (Vec<String>, u64, Vec<String>)>,
    pub cancel_keys: BTreeSet<(Option<String>, Uuid)>,
    pub consumed: BTreeSet<Uuid>,
}

impl Thread {
    fn new(dir: PathBuf, birth: Birth) -> Self {
        Self {
            dir,
            birth,
            process: None,
            intents: BTreeMap::new(),
            status: Status::Starting,
            native_bound: false,
            outcome: None,
            cancelled: false,
            fault: None,
            waits: BTreeMap::new(),
            cancel_keys: BTreeSet::new(),
            consumed: BTreeSet::new(),
        }
    }

    fn apply(&mut self, entry: Entry) -> Result<()> {
        match entry {
            Entry::Born(_) => bail!("second thread birth"),
            Entry::Start { number, recipe } => {
                ensure!(self.process.is_none(), "second process in step 1");
                self.process = Some(Process {
                    number,
                    recipe,
                    end: None,
                    cursor: (0, 0),
                });
            }
            Entry::IntentJournaled(intent) => {
                ensure!(!self.intents.contains_key(&intent.id), "repeated intent");
                self.intents.insert(intent.id, intent);
            }
            Entry::Log { seq, end, effects } => {
                let p = self.process.as_mut().context("log without a process")?;
                ensure!(
                    seq > p.cursor.0 && end > p.cursor.1,
                    "log cursor went backwards"
                );
                p.cursor = (seq, end);
                self.apply_effects(effects)?;
            }
            Entry::Reconciled { effects } => self.apply_effects(effects)?,
            Entry::Cancel { key } => {
                self.cancelled = true;
                self.cancel_keys.extend(key);
            }
            Entry::Fault { reason } => {
                self.fault = Some(reason);
                if !self.status.done() {
                    self.status = if self.cancelled {
                        Status::Cancelled
                    } else {
                        Status::Failed
                    };
                }
            }
            Entry::Consumed {
                key,
                input,
                timeout_ms,
                handles,
                prompts,
            } => {
                self.waits.insert(key, (input, timeout_ms, handles));
                self.consumed.extend(prompts);
            }
        }
        Ok(())
    }

    fn apply_effects(&mut self, effects: Vec<Effect>) -> Result<()> {
        for effect in effects {
            match effect {
                Effect::IntentState { id, state } => {
                    if let Some(intent) = self.intents.get_mut(&id) {
                        intent.state = state;
                    } else {
                        ensure!(
                            id == self.birth.prompt_id && state == IntentState::NotSent,
                            "state without an intent"
                        );
                        self.intents.insert(
                            id,
                            Intent {
                                request: None,
                                id,
                                ask: None,
                                state,
                            },
                        );
                    }
                }
                Effect::TurnStarted => self.status = Status::Running,
                Effect::NativeBound => self.native_bound = true,
                Effect::PromptEnded(outcome) => {
                    self.status = outcome.status;
                    self.outcome = Some(outcome);
                }
                Effect::ProcessEnded(end) => {
                    self.process.as_mut().context("end without a process")?.end = Some(end);
                }
            }
        }
        Ok(())
    }

    pub fn append(&mut self, entry: Entry) -> Result<()> {
        append(&self.dir.join("journal.jsonl"), &entry)
            .and_then(|()| self.apply(entry))
            .map_err(|e| JournalWrite(e.context(self.dir.display().to_string())).into())
    }

    pub fn unsent_unjournaled_prompt(&self) -> Option<Effect> {
        let id = self.birth.prompt_id;
        (!self.intents.contains_key(&id)).then_some(Effect::IntentState {
            id,
            state: IntentState::NotSent,
        })
    }

    pub fn report(&self) -> PathBuf {
        self.dir
            .join("reports")
            .join(format!("{}.md", self.birth.prompt_id))
    }

    pub fn log(&self) -> PathBuf {
        let number = self.process.as_ref().expect("process started").number;
        self.dir.join("runs").join(format!("{number}.log"))
    }
}

pub fn create_thread(dir: PathBuf, birth: Birth) -> Result<Thread> {
    fs::create_dir_all(&dir)?;
    let entry = Entry::Born(birth);
    let mut bytes = serde_json::to_vec(&entry)?;
    bytes.push(b'\n');
    atomic(&dir.join("journal.jsonl"), &bytes).map_err(JournalWrite)?;
    let Entry::Born(birth) = entry else {
        unreachable!()
    };
    Ok(Thread::new(dir, birth))
}

pub struct Loaded {
    pub threads: BTreeMap<String, Thread>,
    pub unavailable: BTreeMap<String, String>,
    pub high_handle: u64,
}

pub fn load_threads(home: &Path) -> Result<Loaded> {
    let projects = home.join("state/projects");
    fs::create_dir_all(&projects)?;
    let mut loaded = Loaded {
        threads: BTreeMap::new(),
        unavailable: BTreeMap::new(),
        high_handle: 0,
    };
    for project in fs::read_dir(projects)? {
        let project = project?;
        let dirs = match fs::read_dir(project.path().join("threads")) {
            Ok(dirs) => dirs,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("skipping journals in {}: {e}", project.path().display());
                continue;
            }
        };
        for dir in dirs {
            let dir = dir?;
            let file_name = dir.file_name();
            let Some(handle) = file_name.to_str() else {
                continue;
            };
            let Some(number) = handle
                .strip_prefix('p')
                .and_then(|id| id.parse::<u64>().ok())
            else {
                continue;
            };
            if number == 0 || number == u64::MAX || handle != format!("p{number}") {
                eprintln!("invalid thread handle in {}", dir.path().display());
                continue;
            }
            loaded.high_handle = loaded.high_handle.max(number);
            let read = load_thread(dir.path()).and_then(|thread| {
                if let Some(thread) = &thread {
                    ensure!(
                        handle == thread.birth.handle
                            && project.file_name() == thread.birth.project.as_str(),
                        "journal identity disagrees with its path"
                    );
                    ensure!(
                        !loaded.threads.contains_key(handle)
                            && !loaded.unavailable.contains_key(handle),
                        "duplicate handle"
                    );
                }
                Ok(thread)
            });
            match read {
                Ok(Some(thread)) => {
                    loaded.threads.insert(handle.to_owned(), thread);
                }
                Ok(None) => {}
                Err(err) => {
                    let reason = format!("{}: {err:#}", dir.path().display());
                    eprintln!("unavailable journal {reason}");
                    loaded.threads.remove(handle);
                    loaded.unavailable.insert(handle.to_owned(), reason);
                }
            }
        }
    }
    // A malformed ancestry must not introduce a cycle into access or cancellation.
    let bad: Vec<_> = loaded
        .threads
        .iter()
        .filter_map(|(handle, thread)| {
            let parent = thread
                .birth
                .parent
                .as_deref()?
                .strip_prefix('p')?
                .parse::<u64>()
                .ok()?;
            let number: u64 = handle[1..].parse().expect("validated handle");
            (parent >= number).then(|| handle.clone())
        })
        .collect();
    for handle in bad {
        let thread = loaded.threads.remove(&handle).unwrap();
        let reason = format!("{}: invalid journal ancestry", thread.dir.display());
        eprintln!("unavailable journal {reason}");
        loaded.unavailable.insert(handle, reason);
    }
    Ok(loaded)
}

// Keep offsets at the replay boundary so an index can commit a row and its cursor together.
fn replay(path: &Path, mut consume: impl FnMut(u64, Entry) -> Result<()>) -> Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut offset = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        offset += count as u64;
        consume(
            offset,
            serde_json::from_slice(&line)
                .with_context(|| format!("{} at {offset}", path.display()))?,
        )?;
    }
    if !line.is_empty() {
        OpenOptions::new().write(true).open(path)?.set_len(offset)?;
    }
    Ok(())
}

fn load_thread(dir: PathBuf) -> Result<Option<Thread>> {
    let journal = dir.join("journal.jsonl");
    if !journal.try_exists()? {
        return Ok(None);
    }
    let mut thread = None;
    replay(&journal, |_, entry| match (&mut thread, entry) {
        (slot @ None, Entry::Born(birth)) => {
            *slot = Some(Thread::new(dir.clone(), birth));
            Ok(())
        }
        (Some(thread), entry) => thread.apply(entry),
        (None, _) => bail!("missing birth in {}", journal.display()),
    })?;
    Ok(thread)
}

fn append(path: &Path, entry: &Entry) -> Result<()> {
    let mut bytes = serde_json::to_vec(entry)?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(&bytes)?;
    Ok(())
}

pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("missing parent directory")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

pub fn lock_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)?)
}

pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
