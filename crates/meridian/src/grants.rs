//! How far an agent may go: directories that it may work in, each to read or to write. The most specific one that a path
//! is in decides. A path in none of them can still be read, unless the policy closes it (`sandbox.rs`), but nothing below
//! the agent may be started to work there.

use meridian_engine::adapter::RootMode;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Each has one form: an entry that says what the one above it says already isn't kept. So two that allow the same are
/// equal, and are the same bytes in a record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Written", into = "Vec<Grant>")]
pub struct Grants(BTreeMap<PathBuf, RootMode>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// Where it is after every link in it was followed.
    pub path: PathBuf,
    pub mode: RootMode,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Grants(Vec<Grant>),
    /// `Limits::workspace` of earlier builds, which could be written.
    Workspace(PathBuf),
}

impl TryFrom<Written> for Grants {
    type Error = String;

    fn try_from(written: Written) -> Result<Self, String> {
        Self::new(match written {
            Written::Grants(grants) => grants,
            Written::Workspace(path) => return Self::to_write_in(path),
        })
    }
}

impl From<Grants> for Vec<Grant> {
    fn from(grants: Grants) -> Self {
        let all = grants.0.into_iter();
        all.map(|(path, mode)| Grant { path, mode }).collect()
    }
}

impl Grants {
    /// Of two for one path the narrower counts.
    pub fn new(all: impl IntoIterator<Item = Grant>) -> Result<Self, String> {
        let mut grants = BTreeMap::new();
        for Grant { path, mode } in all {
            if !path.has_root() || leads_up(&path) {
                return Err(format!("{} isn't a whole and plain path", path.display()));
            }
            // Two spellings are one path, and are to be the same bytes.
            let path: PathBuf = path.components().collect();
            let entry = grants.entry(path).or_insert(mode);
            *entry = mode.min(*entry);
        }
        Ok(Self::in_one_form(grants))
    }

    /// The whole of one directory.
    pub fn to_write_in(path: PathBuf) -> Result<Self, String> {
        let mode = RootMode::Rw;
        Self::new([Grant { path, mode }])
    }

    fn in_one_form(all: BTreeMap<PathBuf, RootMode>) -> Self {
        let mut grants = Self::default();
        // A directory comes before what is in it.
        for (path, mode) in all {
            if grants.mode_at(&path) != Some(mode) {
                grants.0.insert(path, mode);
            }
        }
        grants
    }

    /// `None` where an agent has no business. The path is a real one.
    pub fn mode_at(&self, path: &Path) -> Option<RootMode> {
        if leads_up(path) {
            return None;
        }
        path.ancestors().find_map(|it| self.0.get(it)).copied()
    }

    /// Whether something else holds from this very directory on.
    pub fn names(&self, path: &Path) -> bool {
        self.0.contains_key(path)
    }

    /// The narrower of both: what each of them allows, and no more.
    pub fn and(&self, other: &Self) -> Self {
        let paths = self.0.keys().chain(other.0.keys());
        let both = paths.filter_map(|path| {
            let mode = self.mode_at(path)?.min(other.mode_at(path)?);
            Some((path.clone(), mode))
        });
        Self::in_one_form(both.collect())
    }

    /// Whether these allow all that those do.
    pub fn covers(&self, other: &Self) -> bool {
        self.and(other) == *other
    }

    pub fn read_only(&self) -> Self {
        let paths = self.0.keys().cloned();
        Self::in_one_form(paths.map(|path| (path, RootMode::Ro)).collect())
    }

    /// A directory comes before what is in it.
    pub fn iter(&self) -> impl Iterator<Item = (&Path, RootMode)> {
        self.0.iter().map(|(path, mode)| (path.as_path(), *mode))
    }
}

impl fmt::Display for Grants {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("nowhere");
        }
        for (at, (path, mode)) in self.iter().enumerate() {
            let separator = if at == 0 { "" } else { ", " };
            let only = if mode == RootMode::Ro {
                " (only to read)"
            } else {
                ""
            };
            write!(f, "{separator}{}{only}", plain_path(path).display())?;
        }
        Ok(())
    }
}

/// Then where it is said to be isn't where it leads.
fn leads_up(path: &Path) -> bool {
    path.components().any(|it| it == Component::ParentDir)
}
