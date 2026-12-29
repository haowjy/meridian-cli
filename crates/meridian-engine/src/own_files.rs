//! What a CLI reads from a directory that its conversation alone has.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;

/// All that is to be in that directory while the CLI runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnFiles {
    pub directory: PathBuf,
    /// Each by its path in there, with its text. One by a whole path lies elsewhere, where the host cleans up.
    pub files: Vec<(PathBuf, String)>,
}

impl OwnFiles {
    /// In place of whatever is there. A launch that is cut off here leaves it to the next.
    pub fn lay(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            removed => removed?,
        }
        for (path, text) in &self.files {
            let path = self.directory.join(path);
            fs::create_dir_all(path.parent().expect("it is in a directory"))?;
            // One that lies elsewhere may be there from another launch, or be a link that somebody put in its place.
            match fs::remove_file(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                removed => removed?,
            }
            File::create_new(path)?.write_all(text.as_bytes())?;
        }
        Ok(())
    }
}
