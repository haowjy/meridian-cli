//! Which of a CLI's stores a conversation is in. **A CLI's ID names a conversation only within one**: a person may have a CLI's
//! directory twice, for two accounts, and a copy of one has the same IDs.
//!
//! What starts the CLI says where that is, by its environment, before the CLI says anything ([`of_launch`]), and only for a
//! program that doesn't set another one itself. It is written so that it stays true where the home directory has another
//! path: not at all for the CLI's usual place, and else below `~` if it is in there.

use meridian_engine::adapter::{HarnessKind, Surroundings, native_store, store_variables};
use meridian_engine::{HOME_VARIABLE, plain_path};
use std::path::{Path, PathBuf};

/// The store of a CLI that is started in this directory with this environment. Absent for the usual one, and for a CLI of
/// which nothing tells.
pub fn of_launch(cli: HarnessKind, env: &[(String, String)], directory: &Path) -> Option<String> {
    let store = |env| native_store(cli, Surroundings { env, directory }).map(|it| real(&it));
    let (store, usual) = (store(env)?, store(&[])?);
    if store == usual {
        return None;
    }
    let home = std::env::home_dir().map(|it| real(&it));
    let below = home.and_then(|it| Some(store.strip_prefix(it).ok()?.to_owned()));
    Some(match below {
        None => store.to_string_lossy().into_owned(),
        Some(below) => {
            let names = below
                .components()
                .map(|it| it.as_os_str().to_string_lossy());
            let path = std::iter::once("~".into()).chain(names);
            path.collect::<Vec<_>>().join("/")
        }
    })
}

/// The path without links, also of what isn't there yet: a CLI makes its directory when it is first started.
fn real(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return plain_path(&real);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => real(parent).join(name),
        _ => path.to_owned(),
    }
}

/// Why this start can't go on with the conversation of this thread.
pub fn not_there(
    handle: &str,
    cli: HarnessKind,
    store: Option<&str>,
    here: Option<&str>,
) -> String {
    let name = cli.name();
    let place = |it: Option<&str>| it.map_or("its usual place".to_owned(), str::to_owned);
    let variable = store_variables(cli).first().unwrap_or(&HOME_VARIABLE);
    format!(
        "{handle}'s conversation is where {name} kept it then, in {}, and started from here {name} would look in {}. Start it with \
         {variable} as it was then",
        place(store),
        place(here)
    )
}
