//! Finds the program behind a launcher, so that the recorded process is the CLI itself.

use crate::EngineError;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    pub program: PathBuf,
    /// What goes before the caller's own arguments.
    pub args: Vec<OsString>,
}

/// Find the program that really runs when `program` is started; a bare name is looked up on this
/// process's `PATH`. A program that is neither npm's `codex` nor a `.cmd` or `.bat` shim is itself.
pub fn resolve_executable(program: &Path) -> Result<ResolvedCommand, EngineError> {
    resolve(program, std::env::var_os("PATH").as_deref())
}

pub(crate) fn resolve(
    program: &Path,
    search: Option<&OsStr>,
) -> Result<ResolvedCommand, EngineError> {
    find(program, search)
        .ok_or_else(|| "it isn't an executable file".to_owned())
        .and_then(|found| {
            let is_shim = extension(&found).is_some_and(|it| it == "cmd" || it == "bat");
            let command = if is_shim {
                read_shim(&found, search)?
            } else {
                ResolvedCommand {
                    program: found,
                    args: Vec::new(),
                }
            };
            unwrap_codex(command)
        })
        .map_err(|reason| EngineError::UnresolvableLauncher {
            program: program.to_owned(),
            reason,
        })
}

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

fn find(program: &Path, search: Option<&OsStr>) -> Option<PathBuf> {
    let directories = if program.components().count() > 1 {
        vec![PathBuf::new()]
    } else {
        std::env::split_paths(search?).collect()
    };
    // npm puts a shell script without an extension beside `codex.cmd`; Windows can't run that one.
    let extensions: &[&str] = if cfg!(windows) && program.extension().is_none() {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    directories
        .iter()
        .flat_map(|directory| {
            extensions.iter().map(move |extension| {
                let mut path = directory.join(program).into_os_string();
                path.push(extension);
                PathBuf::from(path)
            })
        })
        .find(|path| is_executable(path))
        .and_then(|path| std::path::absolute(path).ok())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|it| it.is_file() && it.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Read what an npm shim runs. Anything not recognised is refused, since `cmd.exe` would have to
/// run it and would read the prompt as part of its command line.
fn read_shim(shim: &Path, search: Option<&OsStr>) -> Result<ResolvedCommand, String> {
    let text = fs::read_to_string(shim).map_err(|error| error.to_string())?;
    let directory = shim.parent().ok_or("it has no directory")?;
    let mut found: Option<(PathBuf, Vec<&str>)> = None;
    // Each line that passes the arguments on ends in `<node> <flags> "<script>" %*`, or, for a
    // native program, in `"<program>" %*`.
    for line in text.lines() {
        let Some(before) = line.trim_end().strip_suffix("%*") else {
            continue;
        };
        let unknown = || format!("unknown shim line {line:?}");
        let (start, target) = before
            .trim_end()
            .strip_suffix('"')
            .and_then(|rest| rest.rsplit_once('"'))
            .ok_or_else(unknown)?;
        let relative = target
            .strip_prefix("%~dp0")
            .or_else(|| target.strip_prefix("%dp0%"))
            .filter(|rest| !rest.contains('%'))
            .ok_or_else(unknown)?;
        let path = relative
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .fold(directory.to_owned(), |path, part| path.join(part));
        let mut start = start.trim_end();
        let mut flags = Vec::new();
        while let Some((rest, flag)) = start.rsplit_once(char::is_whitespace)
            && flag.starts_with('-')
            && !flag.contains(['"', '%'])
        {
            flags.insert(0, flag);
            start = rest.trim_end();
        }
        let runs_node = is_node_command(start);
        let runs_itself = start.trim_start_matches('@').is_empty() && flags.is_empty();
        let known = match extension(&path).as_deref() {
            Some("js" | "cjs" | "mjs") => runs_node,
            Some("exe") => runs_itself,
            _ => false,
        };
        if !known {
            return Err(unknown());
        }
        let command = (path, flags);
        if found.as_ref().is_some_and(|other| *other != command) {
            return Err("it runs more than one program".to_owned());
        }
        found = Some(command);
    }
    let (target, flags) = found.ok_or("it runs no program this can recognise")?;
    if !target.is_file() {
        return Err(format!("{} doesn't exist", target.display()));
    }
    if extension(&target).is_some_and(|it| it == "exe") {
        return Ok(ResolvedCommand {
            program: target,
            args: Vec::new(),
        });
    }
    let beside = directory.join("node.exe");
    let node = if beside.is_file() {
        beside
    } else {
        find(Path::new("node"), search).ok_or("node isn't on PATH")?
    };
    let mut args: Vec<OsString> = flags.into_iter().map(OsString::from).collect();
    args.push(target.into());
    Ok(ResolvedCommand {
        program: node,
        args,
    })
}

fn is_node_command(start: &str) -> bool {
    let preceded_by_boundary = |prefix: &str| {
        prefix.is_empty()
            || prefix.ends_with(|c: char| c.is_whitespace() || matches!(c, '@' | '&' | '|'))
    };
    if let Some(prefix) = start
        .strip_suffix("\"%_prog%\"")
        .or_else(|| start.strip_suffix("\"%node%\""))
        .or_else(|| start.strip_suffix("node"))
    {
        return preceded_by_boundary(prefix);
    }
    if let Some(prefix) = start.strip_suffix("node.exe\"") {
        return prefix.ends_with(['\\', '/', '"']);
    }
    false
}

/// npm's `codex` is a script that may start the real one as a child. Take the real one instead.
fn unwrap_codex(command: ResolvedCommand) -> Result<ResolvedCommand, String> {
    // A shim's script is its last argument; anywhere else the script is the program.
    let script = command
        .args
        .last()
        .map_or(command.program.as_path(), Path::new);
    let script = real_path(script).map_err(|error| error.to_string())?;
    if !script.ends_with("@openai/codex/bin/codex.js") {
        return Ok(command);
    }
    let (package, triple) = codex_platform()?;
    let binary = Path::new("vendor")
        .join(triple)
        .join("bin")
        .join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    let root = script.ancestors().nth(2).ok_or("it has no package")?;
    // Where node would look for the platform's package, then inside the launcher's own.
    root.ancestors()
        .map(|directory| {
            directory
                .join("node_modules")
                .join("@openai")
                .join(&package)
        })
        .chain([root.to_owned()])
        .map(|directory| directory.join(&binary))
        .find(|path| is_executable(path))
        .map(|program| ResolvedCommand {
            program,
            args: Vec::new(),
        })
        .ok_or_else(|| format!("the native program of {package} isn't installed"))
}

/// Without the `\\?\` that Windows puts first, which not every program takes.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let real = fs::canonicalize(path)?;
    let plain = real
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .filter(|text| !text.starts_with("UNC"));
    Ok(plain.map_or_else(|| real.clone(), PathBuf::from))
}

fn codex_platform() -> Result<(String, String), String> {
    use std::env::consts::{ARCH, OS};
    let arch = match ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => return Err(format!("codex has no program for {other}")),
    };
    let (os, vendor) = match OS {
        "linux" => ("linux", "unknown-linux-musl"),
        "macos" => ("darwin", "apple-darwin"),
        "windows" => ("win32", "pc-windows-msvc"),
        other => return Err(format!("codex has no program for {other}")),
    };
    Ok((format!("codex-{os}-{arch}"), format!("{ARCH}-{vendor}")))
}
