//! What a CLI is started in.

use crate::{HOME_VARIABLE, same_variable};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// What a program finds its files by: a path in its environment may be relative to where it runs.
#[derive(Clone, Copy)]
pub struct Surroundings<'a> {
    pub env: &'a [(String, String)],
    pub directory: &'a Path,
}

impl Surroundings<'_> {
    pub(crate) fn set(self, name: &str) -> Option<PathBuf> {
        let mut env = self.env.iter();
        let (_, value) = env.find(|(it, _)| same_variable(OsStr::new(it), name))?;
        (!value.is_empty()).then(|| self.directory.join(value))
    }

    pub(crate) fn home(self) -> PathBuf {
        let home = self.set(HOME_VARIABLE).or_else(std::env::home_dir);
        home.unwrap_or_default()
    }
}
