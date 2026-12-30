//! What of a project's own files Mars goes by at a launch, whoever wrote them: which sandbox, network, CLI, model and instructions its
//! agents get. **Mars reads these files anew each time**, and only what it installs in `.mars` waits for `mars sync`.
//!
//! **What isn't known counts**: a key is left out only if nothing of a launch goes by it, as [`ONLY_AT_A_SYNC`] says. Else a new Mars would
//! read something that nobody was asked about.

use crate::config::schema::render_key;
use crate::files;
use crate::limits::refused;
use crate::platform::{Stamp, stamp};
use meridian_engine::plain_path;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// What of a project's files is otherwise than its owner knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingChange {
    /// With its file.
    pub name: String,
    /// In TOML. Absent where it wasn't set, or nobody knows.
    pub before: Option<String>,
    /// Absent where it isn't set any more.
    pub now: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingChanges {
    /// The file and what is the matter with it, where all that it says is in question. Then these are all the settings that count, also
    /// those that are as they were.
    pub file: Option<String>,
    pub settings: Vec<SettingChange>,
}

impl SettingChanges {
    pub fn is_empty(&self) -> bool {
        self.file.is_none() && self.settings.is_empty()
    }

    /// For whoever may not see the values, or has no room for them.
    pub fn names(&self) -> Vec<&str> {
        let settings = self.settings.iter().map(|it| it.name.as_str());
        match &self.file {
            Some(file) => vec![file],
            None => settings.collect(),
        }
    }
}

const MANIFEST: &str = "mars.toml";
const LOCAL: &str = "mars.local.toml";
const LOCK: &str = "mars.lock";
/// Its own record of what is installed. Once that says it is complete, Mars takes nothing for a launch from [`LOCK`].
const MACHINE_LOCK: &str = ".mars/machine.lock";

/// By the source of Mars 0.56.14: `build/mod.rs` and what it calls. Else each version that is raised would ask the owner. A live test
/// changes each with the real Mars, and says what a change looks like.
pub const ONLY_AT_A_SYNC: [&[&str]; 11] = [
    &["package"],
    &["plugin"],
    &["dependencies"],
    &["local-dependencies"],
    &["overrides"],
    &["skills"],
    &["settings", "managed_root"],
    &["settings", "meridian"],
    &["settings", "native_agents"],
    &["settings", "native-agents"],
    // Read at a launch too, but it gives nobody anything: an older Mars refuses, whoever asks.
    &["settings", "min_mars_version"],
];

/// Each setting by its name and its file, with its value in TOML.
type Settings = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarsSettings {
    /// Where Mars finds its project. With none it goes by what the user has installed for themselves.
    root: Option<PathBuf>,
    settings: Settings,
    /// Of [`LOCK`], where that counts.
    locked: Option<Settings>,
}

/// What was read, and whether it was still there afterwards ([`stamp`]).
#[derive(Debug, PartialEq)]
pub struct Reading {
    pub settings: MarsSettings,
    stamps: Vec<Option<Stamp>>,
}

/// Where Mars finds its project when it is asked there.
pub fn root_for(directory: &Path) -> Option<&Path> {
    let home = std::env::home_dir();
    let mut above = directory.ancestors();
    above.find(|it| home.as_deref() != Some(it) && it.join(MANIFEST).exists())
}

impl MarsSettings {
    /// As Mars finds them when it is asked there. What it can't make sense of is a setting too, and another one once it can.
    pub fn read(directory: &Path) -> io::Result<Self> {
        let Some(root) = root_for(directory) else {
            return Ok(Self::default());
        };
        let mut settings = Settings::new();
        for name in [MANIFEST, LOCAL] {
            let mut read = table(&root.join(name))?;
            if let Read::Table(all) = &mut read {
                ONLY_AT_A_SYNC.iter().for_each(|path| remove(all, path));
            }
            add(&mut settings, name, read);
        }
        let is_complete = match table(&root.join(MACHINE_LOCK))? {
            Read::Table(installed) => installed.get("complete") == Some(&Value::Boolean(true)),
            _ => false,
        };
        let mut locked = Settings::new();
        if !is_complete {
            let read = match table(&root.join(LOCK))? {
                Read::Table(lock) => Read::Table(of_a_launch(lock)),
                read => read,
            };
            add(&mut locked, LOCK, read);
        }
        Ok(Self {
            root: Some(root.to_owned()),
            settings,
            locked: (!is_complete).then_some(locked),
        })
    }

    /// The same, for whoever asks Mars in between and then reads again. An agent works from `agents_from` on, and may write the files at
    /// that moment: two equal readings say that nobody has.
    pub fn read_to_compare(directory: &Path, agents_from: &Path) -> io::Result<Reading> {
        let of_agents = |it: &&Path| it.starts_with(agents_from);
        let mut stamps = Vec::new();
        for place in directory.ancestors().take_while(of_agents) {
            // Its sandbox keeps the local file and the record of what is installed.
            let files = [MANIFEST, LOCK].map(|it| stamp(&place.join(it)).ok());
            if files.contains(&None) {
                stamps.push(stamp(place).ok());
            }
            stamps.extend(files);
        }
        let settings = Self::read(directory)?;
        Ok(Reading { settings, stamps })
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// What of these is otherwise in `known`, by the names that a person finds it by. Empty where all that counts is the same. `None`
    /// where nobody knows what its owner had there.
    pub fn changes_since(&self, known: Option<&Self>) -> SettingChanges {
        let place = |root: &Path| plain_path(&root.join(MANIFEST)).display().to_string();
        let file = match (known.map(Self::root), self.root()) {
            (None, Some(new)) => Some(format!(
                "{} (a sandboxed session of the released Meridian may have written any of it)",
                place(new)
            )),
            (Some(old), new) if old != new => Some(match (old, new) {
                (Some(old), None) => format!("{} (it is gone)", place(old)),
                (Some(old), Some(new)) => {
                    format!("{} (it is new, and was {})", place(new), place(old))
                }
                (None, Some(new)) => format!("{} (it is new)", place(new)),
                (None, None) => unreachable!("they differ"),
            }),
            _ => None,
        };
        let nothing = Self::default();
        let known = known.unwrap_or(&nothing);
        let nothing = Settings::new();
        let locked = self.locked.as_ref();
        let locked = locked.map(|it| (it, known.locked.as_ref().unwrap_or(&nothing)));
        let mut changed = BTreeMap::new();
        for (now, known) in [(&self.settings, &known.settings)]
            .into_iter()
            .chain(locked)
        {
            for name in now.keys().chain(known.keys()) {
                let (before, now) = (known.get(name), now.get(name));
                if before != now || file.is_some() {
                    let change = SettingChange {
                        name: name.clone(),
                        before: before.cloned(),
                        now: now.cloned(),
                    };
                    changed.insert(name, change);
                }
            }
        }
        SettingChanges {
            file,
            settings: changed.into_values().collect(),
        }
    }
}

enum Read {
    Nothing,
    /// Mars may still make something of it. With what is in it, where that is text.
    Unreadable(String),
    Table(Table),
}

/// **No link is followed**: an agent could have it lead elsewhere for a moment, and no file would have changed.
fn table(path: &Path) -> io::Result<Read> {
    if fs::symlink_metadata(path).is_ok_and(|it| it.is_symlink()) {
        return Err(refused(format!(
            "{} is a link, and an agent could have it lead somewhere else while Mars reads it. Put what it leads to in its place",
            plain_path(path).display()
        )));
    }
    Ok(match files::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Read::Nothing,
        Err(_) => Read::Unreadable(String::new()),
        Ok(text) => match text.parse() {
            Ok(table) => Read::Table(table),
            Err(_) => Read::Unreadable(text),
        },
    })
}

fn remove(table: &mut Table, path: &[&str]) {
    match path {
        [] => {}
        [name] => drop(table.remove(*name)),
        [name, rest @ ..] => {
            if let Some(Value::Table(below)) = table.get_mut(*name) {
                remove(below, rest);
            }
        }
    }
}

/// Of a [`LOCK`] the packages' aliases, and what they append to the instructions of their agents.
fn of_a_launch(mut lock: Table) -> Table {
    let mut counts = Table::new();
    if let Some(aliases) = lock.remove("dependency_model_aliases") {
        counts.insert("dependency_model_aliases".to_owned(), aliases);
    }
    if let Some(Value::Table(mut items)) = lock.remove("items") {
        for (_, item) in items.iter_mut() {
            if let Value::Table(item) = item {
                item.retain(|name, _| name == "append_instructions");
            }
        }
        items.retain(|_, item| item.as_table().is_some_and(|it| !it.is_empty()));
        counts.insert("items".to_owned(), Value::Table(items));
    }
    counts
}

fn add(settings: &mut Settings, file: &str, read: Read) {
    let table = match read {
        Read::Nothing => return,
        Read::Unreadable(text) => {
            let text = Value::String(text).to_string();
            settings.insert(format!("{file}, which can't be read"), text);
            return;
        }
        Read::Table(table) => table,
    };
    let mut left = vec![(Vec::new(), table)];
    while let Some((path, table)) = left.pop() {
        for (name, value) in table {
            match value {
                Value::Table(below) => left.push(([&path[..], &[name]].concat(), below)),
                value => {
                    let name = render_key(&[name]);
                    let shown = match path.is_empty() {
                        true => name,
                        false => format!("[{}] {name}", render_key(&path)),
                    };
                    settings.insert(format!("`{shown}` in {file}"), value.to_string());
                }
            }
        }
    }
}
