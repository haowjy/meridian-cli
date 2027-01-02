//! This machine's identity: `machine.json` in the home, in the form Python Meridian writes it. The ID
//! never changes, and the name is worked out once, since a host's name can change by itself.
//!
//! **This program only ever makes `machine.json`, and never writes one that is there**, not even a damaged one. The
//! machine would get another ID, and what a newer Meridian wrote in it would be lost.

use crate::platform;
use crate::transport::{Home, error, write_beside};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    v: u32,
    pub id: String,
    pub name: String,
    /// The names it had before, the latest first.
    #[serde(default)]
    pub was: Vec<String>,
}

/// What a machine is to a hub and to the others in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "HubKind")]
pub enum Kind {
    Machine,
    /// Lives as long as its container and never speaks for the owner.
    Sandbox,
}

pub fn is_machine_id(text: &str) -> bool {
    let is_digit = |it| matches!(it, b'0'..=b'9' | b'a'..=b'f');
    text.len() == 12 && text.bytes().all(is_digit)
}

/// A letter and then letters, digits and hyphens, all lower-case and 63 at most, that can't be read as an inbox,
/// a spawn or a chat.
pub fn is_machine_name(text: &str) -> bool {
    let Some(rest) = text.strip_prefix(|it: char| it.is_ascii_lowercase()) else {
        return false;
    };
    let is_allowed = |it| matches!(it, b'a'..=b'z' | b'0'..=b'9' | b'-');
    let is_handle = text.starts_with(['p', 'c'])
        && !rest.is_empty()
        && rest.bytes().all(|it| it.is_ascii_digit());
    text.len() <= 63 && rest.bytes().all(is_allowed) && text != "inbox" && !is_handle
}

/// `<login>-<host>`, made to fit. A host's domain is left out.
fn default_name(login: &str, host: &str) -> String {
    let host = host.split('.').next().unwrap_or_default();
    let mut name = String::new();
    for letter in format!("{login}-{host}").to_lowercase().chars() {
        match letter {
            'a'..='z' | '0'..='9' => name.push(letter),
            _ if name.ends_with('-') => {}
            _ => name.push('-'),
        }
    }
    if !name.starts_with(|it: char| it.is_ascii_lowercase()) {
        name.insert(0, 'm');
    }
    name.truncate(63);
    name.trim_end_matches('-').to_owned()
}

impl Machine {
    /// A damaged file is refused and never made again: this machine would get another ID, and its peers would no
    /// longer know it.
    pub fn read_or_create(home: &Home) -> io::Result<Self> {
        let path = home.root.join("machine.json");
        if let Some(machine) = Self::read(home)? {
            return Ok(machine);
        }
        create(&path)?;
        parse(&path, &fs::read(&path)?)
    }

    /// `None` until something has needed an identity.
    pub fn read(home: &Home) -> io::Result<Option<Self>> {
        let path = home.root.join("machine.json");
        match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            found => parse(&path, &found?).map(Some),
        }
    }
}

fn parse(path: &Path, json: &[u8]) -> io::Result<Machine> {
    #[derive(Deserialize)]
    struct Version {
        v: u32,
    }
    let problem = |what: String| {
        error(
            io::ErrorKind::InvalidData,
            format!("{} {what}", path.display()),
        )
    };
    let damaged = |why: String| {
        problem(format!(
            "{why}. Fix it by hand: without it this machine gets a new identity, which its peers don't know"
        ))
    };
    let Version { v } = serde_json::from_slice(json).map_err(|error| damaged(error.to_string()))?;
    if v > VERSION {
        let what = format!("was written by a newer Meridian (format {v}); upgrade this one");
        return Err(problem(what));
    }
    let machine: Machine =
        serde_json::from_slice(json).map_err(|error| damaged(error.to_string()))?;
    let are_names =
        is_machine_name(&machine.name) && machine.was.iter().all(|it| is_machine_name(it));
    if v == 0 || !is_machine_id(&machine.id) || !are_names {
        return Err(damaged("has an ID or a name that can't be one".to_owned()));
    }
    Ok(machine)
}

/// What this machine goes by here, also before it has an identity.
pub fn name(home: &Home) -> String {
    let known = Machine::read(home).ok().flatten();
    known.map_or_else(first_name, |it| it.name)
}

fn first_name() -> String {
    default_name(&platform::login_name(), &platform::host_name())
}

fn new_id() -> io::Result<String> {
    let mut id = [0; 6];
    getrandom::fill(&mut id)?;
    Ok(id.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Whole, and only if it still isn't there: of two programs that do this at once, both read the first one's.
fn create(path: &Path) -> io::Result<()> {
    let machine = Machine {
        v: VERSION,
        id: new_id()?,
        name: first_name(),
        was: Vec::new(),
    };
    let mut json = serde_json::to_vec(&machine)?;
    json.push(b'\n');
    write_beside(path, &json, None, |it| match fs::hard_link(it, path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    })
}
