//! Changes single keys of the user's `config.toml`, and leaves everything else in it as the person wrote it. Python
//! Meridian writes it too, and both take `locks/user-config.lock` for as long as they do.

use crate::ShimLock;
use crate::transport::{error, replace};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};
use toml_edit::{DocumentMut, Item, Table, Value};

/// The user's file itself, where a link leads if it is one. There may be none yet, but a link that leads nowhere
/// is refused: writing in its place would undo what the person set up.
pub fn user_file(home: &Path) -> io::Result<PathBuf> {
    let path = home.join("config.toml");
    let missing = match fs::canonicalize(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => error,
        found => {
            return found.map_err(|it| error(it.kind(), format!("{}: {it}", path.display())));
        }
    };
    match fs::read_link(&path) {
        Err(_) => Ok(path),
        Ok(to) => {
            let problem = format!(
                "{} is a link to {}, and there is nothing. Make that file, or remove the link",
                path.display(),
                to.display()
            );
            Err(error(missing.kind(), problem))
        }
    }
}

fn turn(home: &Path) -> io::Result<ShimLock> {
    const LIMIT: Duration = Duration::from_secs(10);
    let path = home.join("locks").join("user-config.lock");
    fs::create_dir_all(home.join("locks"))?;
    let begun = Instant::now();
    loop {
        if let Some(turn) = ShimLock::try_acquire(&path)? {
            return Ok(turn);
        }
        if begun.elapsed() > LIMIT {
            let problem = format!(
                "another program is changing config.toml: it holds {}",
                path.display()
            );
            return Err(error(io::ErrorKind::TimedOut, problem));
        }
        sleep(Duration::from_millis(20));
    }
}

/// Give the keys of one section these values, or take them out. `home` is Meridian's own. The file is written
/// whole and keeps its permissions. It blocks while another program changes it.
pub fn edit_section(
    home: &Path,
    section: &str,
    changes: &[(&str, Option<&str>)],
) -> io::Result<()> {
    let _turn = turn(home)?;
    let path = user_file(home)?;
    let problem = |what: String| {
        let what = format!("{}: {what}", path.display());
        error(io::ErrorKind::InvalidData, what)
    };
    let (text, permissions) = match fs::read_to_string(&path) {
        Ok(text) => (text, Some(fs::metadata(&path)?.permissions())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (String::new(), None),
        Err(error) => return Err(problem(error.to_string())),
    };
    let mut document: DocumentMut = text
        .parse()
        .map_err(|error: toml_edit::TomlError| problem(error.message().to_owned()))?;
    let item = document
        .entry(section)
        .or_insert_with(|| Item::Table(Table::new()));
    let table = item
        .as_table_like_mut()
        .ok_or_else(|| problem(format!("{section} isn't a section")))?;
    for (key, value) in changes {
        let old = table.get(key).and_then(Item::as_value);
        match value {
            None => drop(table.remove(key)),
            Some(text) => {
                let mut value = Value::from(*text);
                // The comment behind it.
                if let Some(old) = old {
                    *value.decor_mut() = old.decor().clone();
                }
                table.insert(key, Item::Value(value));
            }
        }
    }
    let is_bare = |table: &Table| {
        let before = table.decor().prefix().and_then(|it| it.as_str());
        table.is_empty() && before.is_none_or(|it| it.trim().is_empty())
    };
    if document[section].as_table().is_some_and(is_bare) {
        document.remove(section);
    }
    let mut edited = document.to_string();
    // It reads both kinds of line ends, and writes only one.
    if text.contains("\r\n") {
        edited = edited.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if edited == text {
        return Ok(());
    }
    replace(&path, edited.as_bytes(), permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_touches_no_other_file_of_the_persons() {
        let home = tempfile::tempdir().unwrap();
        let file = |name: &str| home.path().join(name);
        let edit = || edit_section(home.path(), "hub", &[("url", Some("ws://here"))]);
        fs::write(file("config.toml.tmp"), "a draft").unwrap();
        edit().unwrap();
        let draft = fs::read_to_string(file("config.toml.tmp")).unwrap();
        assert_eq!(draft, "a draft");
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 3);
        #[cfg(unix)]
        {
            fs::remove_file(file("config.toml")).unwrap();
            std::os::unix::fs::symlink("dotfiles.toml", file("config.toml")).unwrap();
            let refused = edit().unwrap_err().to_string();
            assert!(refused.contains("dotfiles.toml"), "{refused}");
            fs::write(file("dotfiles.toml"), "").unwrap();
            edit().unwrap();
            assert!(
                fs::read_to_string(file("dotfiles.toml"))
                    .unwrap()
                    .contains("ws://here")
            );
            assert!(fs::read_link(file("config.toml")).is_ok());
        }
    }
}
