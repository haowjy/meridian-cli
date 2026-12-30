//! What one machine says to another of a directory: which project it is in, and where below that project's root. The
//! root itself is somewhere else on each machine.

use super::Daemon;
use super::requests::invalid;
use super::settings::Project;
use crate::config::load::place_in_project;
use crate::grants::{Grant, Grants};
use crate::limits::refused;
use crate::wire::{PortableGrant, refused_as};
use meridian_engine::plain_path;
use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};

/// `root` as the project has it, with `/` between the parts whatever the system. Empty for the root itself.
fn to_text(below: &Path) -> io::Result<String> {
    let parts = below.components().map(|it| match it {
        Component::Normal(part) => part.to_str(),
        _ => None,
    });
    let parts: Option<Vec<_>> = parts.collect();
    let parts = parts.ok_or_else(|| {
        invalid(format!(
            "{} can't be named to another machine, as it isn't UTF-8",
            below.display()
        ))
    })?;
    Ok(parts.join("/"))
}

/// Never one that leads out of the root by its name alone.
fn from_text(text: &str) -> io::Result<PathBuf> {
    let parts = text.split('/').filter(|_| !text.is_empty());
    let mut below = PathBuf::new();
    for part in parts {
        let mut components = Path::new(part).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(it)), None) if it == part => below.push(it),
            _ => {
                return Err(refused(format!(
                    "{text:?} isn't a place below a project's root"
                )));
            }
        }
    }
    Ok(below)
}

/// Where a directory is in the project of this root.
pub fn place_of(directory: &Path, root: &Path) -> io::Result<String> {
    match place_in_project(directory) {
        Some((found, below)) if found == root => to_text(&below),
        _ => Err(invalid(format!(
            "{} isn't in the project {}",
            plain_path(directory).display(),
            plain_path(root).display()
        ))),
    }
}

/// The real directory at a place in a project here.
pub fn directory_at(root: &Path, place: &str) -> io::Result<PathBuf> {
    let directory = root.join(from_text(place)?);
    let real = directory.canonicalize().map_err(|_| {
        invalid(format!(
            "this project has no {place} there, or it can't be read: {}",
            plain_path(&directory).display()
        ))
    })?;
    match real.starts_with(root) {
        true => Ok(real),
        false => Err(refused(format!(
            "{} leads out of the project",
            plain_path(&directory).display()
        ))),
    }
}

/// What an agent was given in the project of this root. A linked worktree is the main checkout there, and what can be written in
/// one of the two can be in that, whatever the other says.
pub fn places_of(grants: &Grants, root: &Path) -> io::Result<Vec<PortableGrant>> {
    let mut all = BTreeMap::new();
    for (path, mode) in grants.iter() {
        let widest = all.entry(place_of(path, root)?).or_insert(mode);
        *widest = mode.max(*widest);
    }
    let all = all.into_iter();
    Ok(all
        .map(|(place, mode)| PortableGrant { place, mode })
        .collect())
}

/// The same in the project here.
pub fn grants_at(root: &Path, all: &[PortableGrant]) -> io::Result<Grants> {
    let all = all.iter().map(|it| {
        let path = directory_at(root, &it.place)?;
        Ok(Grant {
            path,
            mode: it.mode,
        })
    });
    Grants::new(all.collect::<io::Result<Vec<_>>>()?).map_err(invalid)
}

impl Daemon {
    /// The project that has this ID on every machine, with its root. Only the threads that this one has had say where that
    /// is.
    pub fn project_called(&self, project: &str) -> io::Result<(Project, PathBuf)> {
        let mut unconfirmed = None;
        let mut find = |root: PathBuf| {
            let found = self.project_at(&root).ok()?;
            let is_it = found.shared && found.id == project && found.root.as_ref() == Some(&root);
            if !is_it {
                return None;
            }
            // A sandboxed agent that works there may have given it this ID.
            if !self.may_be(&root, project).ok()? {
                unconfirmed = Some(root);
                return None;
            }
            Some((found, root))
        };
        let found: Vec<_> = self.index.roots_of(project)?;
        let mut found: Vec<_> = found.into_iter().filter_map(&mut find).collect();
        match (&found[..], unconfirmed) {
            ([_], _) => Ok(found.remove(0)),
            ([], Some(root)) => Err(refused_as(
                "project_unknown",
                format!(
                    "{} there says that it is this project, but it said something else when a sandboxed agent was first started in it, \
                     which may have written that. If it is right, its user runs `meridian-next config confirm` in it",
                    plain_path(&root).display()
                ),
            )),
            ([], None) => Err(refused_as(
                "project_unknown",
                "Meridian doesn't know where this project is on this machine, as nothing was started in it here yet. Only \
                 a person can say where, with --task-dir and the absolute path of its directory here: an agent asks its own. \
                 After that it is known, if the meridian.toml there has the same `project.id`",
            )),
            _ => {
                let roots: Vec<_> = found
                    .iter()
                    .map(|it| plain_path(&it.1).display().to_string())
                    .collect();
                let message = format!(
                    "this project is in several places on this machine: {}. Only a person can say which one is \
                     meant, with --task-dir: an agent asks its own",
                    roots.join(", ")
                );
                Err(refused_as("project_ambiguous", message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{from_text, to_text};
    use std::path::Path;

    #[test]
    fn a_place_is_below_the_root_and_reads_the_same_everywhere() {
        for text in ["", "crates", "crates/meridian/src"] {
            assert_eq!(to_text(&from_text(text).unwrap()).unwrap(), text);
        }
        for text in ["/", "/etc", "..", "a/../..", "./a", "a//b", "a/", "."] {
            assert!(from_text(text).is_err(), "{text}");
        }
        assert!(to_text(Path::new("../a")).is_err());
        #[cfg(windows)]
        for text in ["C:", "C:\\x", "a\\b", "\\\\host\\x"] {
            assert!(from_text(text).is_err(), "{text}");
        }
    }
}
