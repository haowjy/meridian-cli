//! Which of a CLI's stores a conversation is in. **A CLI's ID names a conversation only within one**: a person may have a CLI's
//! directory twice, for two accounts, and a copy of one has the same IDs.
//!
//! What starts the CLI says where that is, by its environment, before the CLI says anything ([`of_launch`]), and only for a
//! program that doesn't set another one itself. The whole path is recorded, without links: which place is the usual one, and
//! where a link leads, changes with the surroundings. Whether two are the same is asked of how things are now ([`is_same`]),
//! so a directory that was moved, with a link left where it was, is still the same store.
//!
//! What another machine recorded is a path there. It is shown, and never given to anything here.

use meridian_engine::adapter::{HarnessKind, Surroundings, native_store, store_variables};
use meridian_engine::{HOME_VARIABLE, plain_path};
use std::path::{Component, Path, PathBuf};

/// The store of a CLI that is started like this. Absent where nothing tells.
pub fn of_launch(cli: HarnessKind, surroundings: Surroundings) -> Option<String> {
    native_store(cli, surroundings).map(|it| recorded(&it))
}

/// How a store is written down.
pub fn recorded(store: &Path) -> String {
    real(store).to_string_lossy().into_owned()
}

/// Whether two that this machine recorded are one now. One that isn't known is the same only as another that isn't.
pub fn is_same(one: Option<&str>, other: Option<&str>) -> bool {
    one == other
        || one
            .zip(other)
            .is_some_and(|(one, other)| real(Path::new(one)) == real(Path::new(other)))
}

/// The path without links, also of what isn't there yet: a CLI makes its directory when it is first started.
fn real(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return plain_path(&real);
    }
    let Some(parent) = path.parent() else {
        return path.to_owned();
    };
    let mut real = real(parent);
    match path.components().next_back() {
        Some(Component::ParentDir) => {
            real.pop();
        }
        last => real.extend(last),
    }
    real
}

/// Why this start can't go on with the conversation of this thread, which is in another store.
pub fn not_there(
    handle: &str,
    cli: HarnessKind,
    store: Option<&str>,
    surroundings: Surroundings,
) -> String {
    let name = cli.name();
    let Some(store) = store else {
        return format!(
            "nothing here says where {name} keeps the conversation of {handle}, so Meridian can't tell whether it would find it"
        );
    };
    let looks_in = native_store(cli, surroundings).unwrap_or_default();
    let is_led = |path: &Path| path.ancestors().any(Path::is_symlink);
    let named = |path: &Path| match is_led(path) {
        true => format!(
            "{}, which leads to {} now",
            path.display(),
            real(path).display()
        ),
        false => path.display().to_string(),
    };
    let store = Path::new(store);
    let why = format!(
        "{handle}'s conversation is where {name} kept it then: {}. Started from here, {name} would look in {}",
        named(store),
        named(&looks_in)
    );
    // Where a link has changed, or the place is gone, a variable isn't what is different.
    if is_led(&looks_in) || is_led(store) || !store.exists() {
        return why;
    }
    match store_variables(cli).first() {
        Some(variable) => format!("{why}. Start it with {variable}={}", store.display()),
        None => format!("{why}. Start it with {HOME_VARIABLE} as it was then"),
    }
}
