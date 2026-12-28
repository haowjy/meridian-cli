//! What stands in the place of a directory of Meridian's, on every system.

use std::fs;
use std::path::Path;

/// What is wrong with something in the place of one of Meridian's directories, and what to do about it.
pub fn no_directory(path: &Path, kind: fs::FileType) -> (String, String) {
    if !kind.is_symlink() {
        let repair = "Move it away: Meridian makes a directory there.";
        return ("it is no directory".to_owned(), repair.to_owned());
    }
    let target = fs::read_link(path).map_or(String::new(), |it| format!(" to {}", it.display()));
    let repair = "Delete only the link, and move the directory it leads to here in its place: what Meridian had here is in \
                  that one.";
    (format!("it is a link{target}"), repair.to_owned())
}
