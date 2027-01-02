//! A temporary directory whose owner finds out if it could not be deleted.

use std::fmt;
use std::path::Path;
use tempfile::TempDir;

pub struct TestDir(Option<TempDir>);

impl TestDir {
    pub fn new(prefix: &str) -> Self {
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .unwrap()
            .into()
    }

    pub fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl From<TempDir> for TestDir {
    fn from(dir: TempDir) -> Self {
        Self(Some(dir))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let dir = self.0.take().unwrap();
        let path = dir.path().to_owned();
        if let Err(error) = dir.close() {
            cleanup_failed(format_args!("cannot delete {}: {error}", path.display()));
        }
    }
}

pub fn cleanup_failed(problem: fmt::Arguments<'_>) {
    // Don't abort the whole test binary with a second panic.
    if std::thread::panicking() {
        eprintln!("{problem}");
    } else {
        panic!("{problem}");
    }
}
