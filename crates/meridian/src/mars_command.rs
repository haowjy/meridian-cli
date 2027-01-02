//! `meridian-next mars …`: `mars` in the place of this program, with the caller's arguments, terminal and environment. A hook of
//! `agy`'s waits for it before every call of a tool, so it asks no daemon and reads no settings.
//!
//! **An agent has it in its shell alone, never through its `meridian` tool**: Mars writes files and runs programs, and a CLI's own
//! permissions and sandbox apply to the shell and not to that tool. `spawn subagents` runs it for that tool too, as `agents list` only reads.

use crate::client::program;
use meridian::image::Image;
use meridian::limits::PROJECT_VARIABLE;
use meridian::plain::{aside, plain};
use meridian::run_instead;
use meridian::transport::Home;
use meridian_engine::plain_path;
use serde_json::Value;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// As a shell says that a command isn't there, or can't be run. A hook of Claude's that exits with 2 would block what it is
/// about.
const NOT_FOUND: u8 = 127;
const NOT_RUN: u8 = 126;

pub fn run(args: Vec<OsString>) -> ExitCode {
    let mut mars = mars();
    if let Some(Elsewhere { here, project }) = elsewhere(&args) {
        let (here, shown) = (plain_path(&here), project.display());
        aside(&plain(&format!(
            "note: using the session's project, {shown} ({PROJECT_VARIABLE}): no project's mars.toml is in or above {}. To use \
             another: {} mars --root DIR ...",
            here.display(),
            program()
        )));
        mars.arg("--root").arg(project);
    }
    mars.args(args);
    let error = run_instead(mars);
    let (problem, code) = match error.kind() {
        io::ErrorKind::NotFound => (
            "mars isn't installed: it is neither beside this program nor on the PATH. It manages a project's agents and skills. Install it with \
             `uv tool install mars-agents` or `cargo install mars-agents`, or add its directory to the PATH"
                .to_owned(),
            NOT_FOUND,
        ),
        _ => (format!("mars can't be run: {error}"), NOT_RUN),
    };
    aside(&format!("{}: {problem}", program()));
    code.into()
}

/// Mars for this caller, still without arguments.
pub fn mars() -> Command {
    // It makes nothing on disk: this may be all that is ever run of Meridian's.
    let home = Home::environment_root().and_then(|root| Home::find(&root));
    let own = home.and_then(|home| Ok(Image::own(&home)?.path));
    let own = own.or_else(|_| std::env::current_exe());
    let mut mars =
        Command::new(own.map_or_else(|_| "mars".into(), |it| meridian::mars::beside(&it)));
    // Else Mars writes files for a project without Meridian, and hooks that go around it.
    if std::env::var_os("MERIDIAN_MANAGED").is_none() {
        mars.env("MERIDIAN_MANAGED", "1");
    }
    mars
}

struct Elsewhere {
    here: PathBuf,
    /// The session's.
    project: PathBuf,
}

/// Where the caller is, if there is no project there but the session has one. Mars alone says what is a project, and is
/// asked only outside of the session's.
fn elsewhere(args: &[OsString]) -> Option<Elsewhere> {
    let project = std::env::var_os(PROJECT_VARIABLE).filter(|it| !it.is_empty())?;
    let project = PathBuf::from(project);
    // `hook` is given its file and looks for no project.
    if args.first().is_none_or(|it| it == "hook") || args.iter().any(needs_no_project) {
        return None;
    }
    let here = std::env::current_dir().ok()?;
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    if real(&here).starts_with(real(&project)) {
        return None;
    }
    let mut mars = mars();
    let asked = mars.args(["--json", "list"]).stdin(Stdio::null()).output();
    let said: Value = serde_json::from_slice(&asked.ok()?.stdout).unwrap_or_default();
    (said["root"]["kind"] != "project").then_some(Elsewhere { here, project })
}

/// It names one, or the user's level, or asks for nothing but a text.
fn needs_no_project(arg: &OsString) -> bool {
    let arg = arg.to_string_lossy();
    let is_option = matches!(
        &*arg,
        "--root" | "--user" | "-h" | "--help" | "-V" | "--version"
    );
    is_option || arg.starts_with("--root=")
}
