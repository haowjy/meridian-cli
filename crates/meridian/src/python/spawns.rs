//! `spawns/<ID>/`: a spawn's row in `state.json`, and what each of its launches left. A row of version 3 has one launch, in the spawn's own
//! directory; later ones say in `launch` which is the last, and the earlier ones have a row of their own in `launches/<n>/launch.json`.

use super::{Policy, PolicyRef, or_default, runs, time};
use crate::transport::names_in;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Spawn {
    pub id: String,
    pub history_id: Option<String>,
    /// The CLI of a person's chat, which Python counts among the spawns too.
    pub is_primary: bool,
    /// Absent where it never had a session of its own.
    pub chat_id: Option<String>,
    /// The one that its program has gone on with.
    pub current_chat_id: Option<String>,
    pub owner_chat_id: Option<String>,
    pub cli: Option<String>,
    pub native_id: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub skills: Vec<String>,
    pub label: Option<String>,
    pub work: Option<String>,
    pub control_root: Option<String>,
    pub task_cwd: Option<String>,
    pub execution_cwd: Option<String>,
    pub account: Option<String>,
    pub policy: Option<PolicyRef>,
    /// In order. The last one is never missing.
    pub launches: Vec<Launch>,
    pub runs: bool,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub number: u32,
    pub parent_id: Option<String>,
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    pub state: State,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
    /// Its file. All of them together are longer than anybody should hold at once.
    report: Option<PathBuf>,
}

impl Launch {
    /// Absent where it says nothing.
    pub fn read_report(&self, problems: &mut Vec<String>) -> Option<String> {
        let path = self.report.as_ref()?;
        match fs::read(path) {
            Ok(text) => {
                let text = String::from_utf8_lossy(&text).into_owned();
                (!text.trim().is_empty()).then_some(text)
            }
            Err(why) => {
                problems.push(format!("{}: {why}", path.display()));
                None
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Succeeded,
    Failed,
    Cancelled,
    /// Python never recorded an end.
    Open,
}

impl Spawn {
    pub fn last(&self) -> &Launch {
        self.launches.last().expect("it is never missing")
    }

    pub fn created_ms(&self) -> Option<u64> {
        self.launches.iter().find_map(|it| it.started_ms)
    }

    pub fn last_ms(&self) -> u64 {
        let times = self.launches.iter();
        let times = times.flat_map(|it| [it.started_ms, it.ended_ms]);
        times.flatten().max().unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct Row {
    v: u32,
    id: String,
    #[serde(default)]
    history_id: Option<String>,
    #[serde(default)]
    session_instance_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    current_chat_id: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    run_boundary: Option<Boundary>,
    #[serde(default)]
    owner_chat_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    goal: Option<String>,
    #[serde(default)]
    desc: Option<String>,
    #[serde(default)]
    display_label: Option<String>,
    #[serde(default)]
    work_id: Option<String>,
    #[serde(default)]
    harness_session_id: Option<String>,
    #[serde(default)]
    control_root: Option<String>,
    #[serde(default)]
    task_cwd: Option<String>,
    #[serde(default)]
    execution_cwd: Option<String>,
    #[serde(default)]
    claude_config_dir: Option<String>,
    #[serde(default)]
    runner_pid: Option<u32>,
    #[serde(default)]
    runner_created_at_epoch: Option<f64>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    last_attempt_exited_at: Option<String>,
    #[serde(default)]
    terminal: Option<Terminal>,
    #[serde(default)]
    launch_policy_hash: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    launch_policy_snapshot: Option<Box<Policy>>,
    #[serde(default)]
    launch: Option<LaunchRef>,
}

#[derive(Deserialize)]
struct Terminal {
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    finished_at: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// What its program told of itself as it ended.
#[derive(Deserialize)]
struct Boundary {
    #[serde(default)]
    exit_chat_id: Option<String>,
}

#[derive(Deserialize)]
struct LaunchRef {
    n: u32,
}

fn some(text: Option<String>) -> Option<String> {
    let text = text?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn read(directory: &Path, problems: &mut Vec<String>) -> io::Result<BTreeMap<String, Spawn>> {
    let mut spawns = BTreeMap::new();
    for id in names_in(directory)? {
        let own = directory.join(&id);
        match read_one(&own, problems) {
            Ok(Some(spawn)) if spawn.id == id => {
                spawns.insert(id, spawn);
            }
            Ok(Some(other)) => problems.push(format!(
                "{}: it is the record of {}",
                own.display(),
                other.id
            )),
            // One that Python reserved and never wrote.
            Ok(None) => {}
            Err(why) => problems.push(format!("{}: {why}", own.join("state.json").display())),
        }
    }
    Ok(spawns)
}

fn row(path: &Path) -> io::Result<Option<Row>> {
    /// Version 2 had other fields. A later one than 5 may too, and what this build knows of it is still there.
    const OLDEST: u32 = 3;
    let bytes = match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        bytes => bytes?,
    };
    let row: Row = serde_json::from_slice(&bytes)?;
    if row.v < OLDEST {
        let problem = format!("it has version {}, which nothing reads any more", row.v);
        return Err(io::Error::new(io::ErrorKind::InvalidData, problem));
    }
    Ok(Some(row))
}

fn read_one(own: &Path, problems: &mut Vec<String>) -> io::Result<Option<Spawn>> {
    let Some(mut row) = row(&own.join("state.json"))? else {
        return Ok(None);
    };
    let mut launches = Vec::new();
    let last = row.launch.as_ref().map(|it| it.n);
    for number in 1..last.unwrap_or(1) {
        let directory = own.join("launches").join(number.to_string());
        match self::row(&directory.join("launch.json")) {
            Ok(Some(earlier)) => launches.push(launch(number, &earlier, &directory)),
            Ok(None) => {}
            Err(why) => problems.push(format!(
                "{}: {why}",
                directory.join("launch.json").display()
            )),
        }
    }
    let directory = match last {
        Some(number) => own.join("launches").join(number.to_string()),
        None => own.to_owned(),
    };
    launches.push(launch(last.unwrap_or(1), &row, &directory));
    let is_primary = row.kind.as_deref() == Some("primary");
    let has_ended = launches
        .last()
        .is_some_and(|it: &Launch| it.state != State::Open);
    let label = [row.goal.take(), row.desc.take(), row.display_label.take()];
    let owner = some(row.owner_chat_id);
    let shown_last = row.run_boundary.and_then(|it| some(it.exit_chat_id));
    // `has_no_session_of_its_own`: until its session began, an older build named its owner's chat here.
    let has_own = is_primary
        || row.session_instance_id.is_some_and(|it| !it.is_empty())
        || row.chat_id.is_some() && owner.is_some() && some(row.chat_id.clone()) != owner;
    Ok(Some(Spawn {
        id: row.id,
        history_id: row.history_id,
        is_primary,
        chat_id: some(row.chat_id).filter(|_| has_own),
        current_chat_id: some(row.current_chat_id).or(shown_last),
        owner_chat_id: owner,
        cli: some(row.harness),
        native_id: some(row.harness_session_id),
        model: some(row.model),
        agent: some(row.agent),
        skills: row.skills,
        label: label.into_iter().find_map(some),
        work: some(row.work_id),
        control_root: some(row.control_root),
        task_cwd: some(row.task_cwd),
        execution_cwd: some(row.execution_cwd),
        account: some(row.claude_config_dir),
        policy: PolicyRef::of(row.launch_policy_hash, row.launch_policy_snapshot),
        launches,
        runs: !has_ended && runs(row.runner_pid, row.runner_created_at_epoch),
    }))
}

fn launch(number: u32, row: &Row, directory: &Path) -> Launch {
    let path = directory.join("report.md");
    let time = |text: &Option<String>| text.as_deref().and_then(time::read);
    let terminal = row.terminal.as_ref();
    let ended = terminal.and_then(|it| time(&it.finished_at));
    Launch {
        number,
        parent_id: some(row.parent_id.clone()),
        started_ms: time(&row.started_at),
        ended_ms: ended.or_else(|| time(&row.last_attempt_exited_at)),
        state: match (row.status.as_str(), terminal) {
            ("succeeded", _) => State::Succeeded,
            ("cancelled", _) => State::Cancelled,
            ("failed" | "timed_out", _) => State::Failed,
            _ => State::Open,
        },
        error: terminal.and_then(|it| some(it.error.clone())).or_else(|| {
            // Python shows the word itself.
            (row.status == "timed_out").then(|| "it ran out of time".to_owned())
        }),
        exit_code: terminal.and_then(|it| it.exit_code),
        report: path.exists().then_some(path),
    }
}
