//! The IDs of threads, `p12` and `c7`. Each is given out once in a home, whichever project it is for, and whether this
//! program or Python Meridian gives it: both run beside each other and do it the same way
//! (`src/meridian/lib/state/machine_ids.py`), so what is here changes only together with that.
//!
//! **An ID is taken by making its claim**, `machine/ids/<p|c>/<number / 1000>/<ID>`: a link to the project's directory in
//! `projects/`, which needn't be there. The system lets one program alone make it, so there is no lock, and a killed one
//! leaves a whole claim or none. A claim is never changed or deleted, also when nothing came of its ID.
//!
//! Windows lets only some users make such a link, so there a claim is a plain file with the same words in it. Python
//! Meridian doesn't run there.

use crate::platform;
use crate::transport::{error, names_in, replace, replace_private};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FORMAT: &str = "1";
const IN_ONE_DIRECTORY: u64 = 1000;
/// Above every ID from before there were claims, for the older builds of Python Meridian that still count by themselves.
const ROOM: u64 = 1000;

pub struct Ids {
    claims: PathBuf,
    /// Python Meridian's, by project.
    projects: PathBuf,
    /// Highest `p` and `c` numbers imported into this home, so new IDs stay above them without claiming old IDs in `machine/ids/`.
    floor: PathBuf,
}

/// Of the entries that are called so.
fn numbers(directory: &Path, kind: char) -> io::Result<impl Iterator<Item = u64>> {
    let names = names_in(directory)?.into_iter();
    Ok(names.filter_map(move |it| number(it.strip_prefix(kind)?)))
}

fn number(digits: &str) -> Option<u64> {
    let is_number = digits.bytes().all(|it| it.is_ascii_digit());
    is_number.then(|| digits.parse().ok())?
}

impl Ids {
    pub fn new(home: &Path) -> Self {
        Self {
            claims: home.join("machine").join("ids"),
            projects: home.join("projects"),
            floor: home.join("state").join("id-floor"),
        }
    }

    /// The next one of this kind, `p` or `c`. It is this project's from now on.
    pub fn next(&self, kind: char, project: &str) -> io::Result<String> {
        self.check_format()?;
        let mut last = match self.last(kind)? {
            Some(last) => last,
            None => {
                let first = self.first(kind)?;
                // Another program may have been faster meanwhile, and began elsewhere.
                self.last(kind)?.unwrap_or(first - 1)
            }
        };
        last = last
            .max(self.floor(kind))
            .max(self.counted(&self.projects.join(project), kind));
        loop {
            let number = last + 1;
            if self.claim(kind, number, project)? {
                return Ok(format!("{kind}{number}"));
            }
            last = self.last(kind)?.unwrap_or_default().max(number);
        }
    }

    /// Keep new IDs above these numbers, without claiming any old ID in `machine/ids/`.
    pub fn raise(&self, p: u64, c: u64) -> io::Result<()> {
        let (old_p, old_c) = self.read_floor();
        let (new_p, new_c) = (old_p.max(p), old_c.max(c));
        if (new_p, new_c) == (old_p, old_c) {
            return Ok(());
        }
        if let Some(parent) = self.floor.parent() {
            fs::create_dir_all(parent)?;
        }
        replace_private(&self.floor, format!("{new_p} {new_c}\n").as_bytes())
    }

    fn floor(&self, kind: char) -> u64 {
        let (p, c) = self.read_floor();
        if kind == 'p' { p } else { c }
    }

    fn read_floor(&self) -> (u64, u64) {
        let Ok(text) = fs::read_to_string(&self.floor) else {
            return (0, 0);
        };
        let mut parts = text.split_whitespace();
        let p = parts.next().and_then(|it| it.parse().ok()).unwrap_or(0);
        let c = parts.next().and_then(|it| it.parse().ok()).unwrap_or(0);
        (p, c)
    }

    fn place(&self, kind: char, number: u64) -> PathBuf {
        let of_kind = self.claims.join(kind.to_string());
        of_kind.join((number / IN_ONE_DIRECTORY).to_string())
    }

    /// Make this claim, to stay. False when somebody has it.
    fn claim(&self, kind: char, number: u64, project: &str) -> io::Result<bool> {
        let claimed = self.claim_unsynced(kind, number, project)?;
        if claimed {
            platform::sync_directory(&self.place(kind, number))?;
        }
        Ok(claimed)
    }

    fn claim_unsynced(&self, kind: char, number: u64, project: &str) -> io::Result<bool> {
        let directory = self.place(kind, number);
        if !directory.is_dir() {
            fs::create_dir_all(&directory)?;
            platform::sync_directory(&self.claims.join(kind.to_string()))?;
        }
        let target = format!("../../../../projects/{project}");
        match platform::claim(target.as_ref(), &directory.join(format!("{kind}{number}"))) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            made => made.map(|()| true),
        }
    }

    fn check_format(&self) -> io::Result<()> {
        let path = self.claims.join("format");
        let found = match fs::read_to_string(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.claims)?;
                return replace(&path, format!("{FORMAT}\n").as_bytes(), None);
            }
            found => found?,
        };
        if found.trim() == FORMAT {
            return Ok(());
        }
        let problem = format!(
            "{} says {:?}, and this build knows only {FORMAT}: a newer Meridian gives out the IDs in this home. Upgrade \
             this one",
            path.display(),
            found.trim()
        );
        Err(error(io::ErrorKind::Unsupported, problem))
    }

    /// The highest that has a claim.
    fn last(&self, kind: char) -> io::Result<Option<u64>> {
        let of_kind = self.claims.join(kind.to_string());
        let names = names_in(&of_kind)?;
        let mut directories: Vec<_> = names.iter().filter_map(|it| number(it)).collect();
        directories.sort_unstable();
        for directory in directories.into_iter().rev() {
            let found = numbers(&of_kind.join(directory.to_string()), kind)?.max();
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Where to begin while none of this kind has a claim: where Python Meridian would, or at 1 in a home that it hasn't
    /// used. That is one without an ID of either kind: a project's directory alone may be there for its work items. It never
    /// begins below [`ROOM`], so with a claim there for the other kind the home was new when this program began.
    fn first(&self, kind: char) -> io::Result<u64> {
        let other = if kind == 'p' { "c" } else { "p" };
        let was_new = self.claims.join(other).join("0").is_dir();
        let names = names_in(&self.projects)?;
        let projects = names.iter().map(|it| self.projects.join(it));
        let projects: Vec<_> = projects.filter(|it| it.is_dir()).collect();
        let highest = |kind: char| {
            let threads = if kind == 'p' { "spawns" } else { "sessions" };
            projects.iter().try_fold(0, |used: u64, project| {
                let named = numbers(&project.join(threads), kind)?.max();
                let named = named.unwrap_or_default();
                io::Result::Ok(used.max(named).max(self.counted(project, kind)))
            })
        };
        if was_new || highest('p')?.max(highest('c')?) == 0 {
            return Ok(1);
        }
        Ok(highest(kind)?.next_multiple_of(ROOM) + ROOM)
    }

    /// How far a project's own counter is, which older builds of Python Meridian go by.
    fn counted(&self, project: &Path, kind: char) -> u64 {
        let name = if kind == 'p' {
            "spawn-id-counter"
        } else {
            "session-id-counter"
        };
        let count = fs::read_to_string(project.join(name)).ok();
        count
            .and_then(|it| it.trim().parse().ok())
            .unwrap_or_default()
    }
}
