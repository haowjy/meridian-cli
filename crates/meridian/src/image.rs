//! The program file this process was started from, and whether an install has put another in its place.
//!
//! **The daemon leaves by itself once the path it was launched from holds another file** (`image.rs`), and finishes
//! handing out launches first: no other daemon has those environments. It watches that path with its links, never the
//! resolved one, and never takes one from a client.

use crate::platform::{self, Identity};
use crate::transport::Home;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub struct Image {
    /// As it was named, links and all: an install may change where one leads.
    pub path: PathBuf,
    /// Of the file that runs.
    identity: Identity,
}

impl Image {
    pub fn own(home: &Home) -> io::Result<Self> {
        let identity = platform::identity(&platform::running_image()?)?;
        let runs = |path: &PathBuf| platform::identity(path).is_ok_and(|it| it == identity);
        let name = PathBuf::from(std::env::args_os().next().unwrap_or_default());
        let named = if name.components().count() > 1 {
            // Another file there already has just replaced this one.
            Some(std::path::absolute(name)?).filter(|path| path.exists())
        } else {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut found = std::env::split_paths(&path).map(|it| it.join(&name));
            found.find(runs)
        };
        let mut path = named.map_or_else(std::env::current_exe, Ok)?;
        // An older build had them in `run`, and an agent that it started finds this one there.
        let launchers = [home.launchers(), home.root.join("run").join("bin")];
        let is_launcher = |path: &Path| {
            let directory = path.parent().map(Path::canonicalize);
            matches!(directory, Some(Ok(directory)) if launchers.contains(&directory))
        };
        // An agent's `meridian` is a link that the daemon makes to what is wanted here. Windows's is a hard
        // link, which leads nowhere, so a file beside it says it. A link may lead to the older one.
        for _ in &launchers {
            if !is_launcher(&path) {
                break;
            }
            let written = || {
                let target = fs::read_to_string(path.with_extension("target")).ok()?;
                let target = target.trim();
                (!target.is_empty()).then(|| PathBuf::from(target))
            };
            if let Some(target) = fs::read_link(&path).ok().or_else(written) {
                path = target;
            }
        }
        Ok(Self { path, identity })
    }

    /// Not while nothing is there: an install may be halfway.
    pub fn is_replaced(&self) -> bool {
        platform::identity(&self.path).is_ok_and(|found| found != self.identity)
    }
}
