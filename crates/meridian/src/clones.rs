//! The repositories that Meridian clones for a project's contexts and keeps in sync by itself.

use crate::git::{Linked, is_checkout};
use crate::transport::usual_home;
use meridian_engine::plain_path;
use std::path::{Path, PathBuf};

/// Where they are: in this home, and then in the usual one, which clones them for all until this program's home is that one.
fn clones(home: &Path) -> Vec<PathBuf> {
    let homes = std::iter::once(home.to_owned()).chain(usual_home());
    homes.map(|it| it.join("git")).collect()
}

/// The clone of ours that this real directory is in. Python Meridian commits, pulls and pushes there by itself, so nobody else works
/// in one. A worktree of it is no such place.
pub fn synced_clone(home: &Path, directory: &Path) -> Option<PathBuf> {
    let checkout = directory.ancestors().find(|it| is_checkout(it))?;
    let all = clones(home).into_iter();
    let mut all = all.filter_map(|it| it.canonicalize().ok());
    let is_ours = all.any(|it| checkout != it && checkout.starts_with(it));
    (is_ours && Linked::read(checkout).is_none()).then(|| plain_path(checkout))
}

/// What to do instead, of a start that is to work in one.
pub fn instead_of(clone: &Path) -> String {
    let clone = clone.display();
    format!(
        "{clone} is a clone that Meridian keeps in sync by itself: it commits, pulls and pushes there while an agent works. Work in a \
         worktree of it: `git -C {clone} worktree add {clone}.worktrees/<name> -b <branch>`, then --task-dir {clone}.worktrees/<name>"
    )
}

/// The clone of this remote. `Err` says why there is none.
pub fn clone_of(home: &Path, remote: &str) -> Result<PathBuf, String> {
    let name = clone_name(remote);
    // It would be the directory of all clones.
    if name.is_empty() {
        return Err(format!("{remote:?} is no repository"));
    }
    let mut places = clones(home).into_iter().map(|it| it.join(&name));
    let found = places.find(|it| it.is_dir());
    found.ok_or_else(|| format!("{name} isn't cloned on this machine"))
}

/// `git@host:owner/name.git` and `https://host/owner/name` are both kept in `owner-name`.
fn clone_name(remote: &str) -> String {
    const LONGEST: usize = 100;
    let remote = plain_remote(remote);
    let path = match remote.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map(|(_, path)| path),
        None => remote.split_once(':').map(|(_, path)| path),
    };
    let mut parts = path.unwrap_or(remote).rsplit('/');
    let name = match (parts.next(), parts.next(), path) {
        (Some(name), Some(owner), Some(_)) => format!("{owner}-{name}"),
        _ => remote.to_owned(),
    };
    let plain = |it: char| match it.is_ascii_alphanumeric() || matches!(it, '-' | '_' | '.') {
        true => it.to_ascii_lowercase(),
        false => '-',
    };
    let name: String = name.chars().map(plain).take(LONGEST).collect();
    name.trim_start_matches('.').to_owned()
}

pub fn plain_remote(remote: &str) -> &str {
    let remote = remote.trim().trim_end_matches('/');
    remote.strip_suffix(".git").unwrap_or(remote)
}
