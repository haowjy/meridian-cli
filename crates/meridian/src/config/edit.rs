//! Changes single keys of the user's `config.toml`, and leaves everything else in it as the person wrote it.

use super::load::canonical;
use crate::transport::{error, replace};
use std::fs;
use std::io;
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table, Value};

/// Give the keys of one section these values, or take them out. `home` is Meridian's own. The file is written
/// whole, where a link leads if it is one, and keeps its permissions.
pub fn edit_section(
    home: &Path,
    section: &str,
    changes: &[(&str, Option<&str>)],
) -> io::Result<()> {
    let path = canonical(&home.join("config.toml"));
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
