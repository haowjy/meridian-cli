//! Finds the program behind a launcher, so that the recorded process is the CLI itself.

use crate::EngineError;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    pub program: PathBuf,
    /// What goes before the caller's own arguments.
    pub args: Vec<OsString>,
    /// What the launcher would have set for it.
    pub env: Vec<(OsString, OsString)>,
}

impl ResolvedCommand {
    fn new(program: PathBuf, args: Vec<OsString>) -> Self {
        let env = Vec::new();
        Self { program, args, env }
    }
}

/// Find the program that really runs when `program` is started. A bare name is looked up on `path`,
/// or on this process's `PATH` without one. A program that is none of npm's `codex`, a `.cmd` or
/// `.bat` shim, or Pi's launcher on Windows is itself.
pub fn resolve_executable(
    program: &Path,
    path: Option<&OsStr>,
) -> Result<ResolvedCommand, EngineError> {
    let own = std::env::var_os("PATH");
    let search = path.or(own.as_deref());
    find(program, search)
        .ok_or_else(|| "it isn't an executable file".to_owned())
        .and_then(|found| {
            let is_shim = extension(&found).is_some_and(|it| it == "cmd" || it == "bat");
            let command = if is_shim {
                read_shim(&found, search)?
            } else {
                ResolvedCommand::new(found, Vec::new())
            };
            unwrap_launcher(command)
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
        return Ok(ResolvedCommand::new(target, Vec::new()));
    }
    let beside = directory.join("node.exe");
    let node = if beside.is_file() {
        beside
    } else {
        find(Path::new("node"), search).ok_or("node isn't on PATH")?
    };
    let mut args: Vec<OsString> = flags.into_iter().map(OsString::from).collect();
    args.push(target.into());
    Ok(ResolvedCommand::new(node, args))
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

/// Two launchers are scripts that may start the real one as a child. Take the real one instead.
fn unwrap_launcher(command: ResolvedCommand) -> Result<ResolvedCommand, String> {
    // An npm shim's script is its last argument; anywhere else the script is the program.
    let script = command
        .args
        .last()
        .map_or(command.program.as_path(), Path::new);
    let script = fs::canonicalize(script).map_err(|error| error.to_string())?;
    let script = plain_path(&script);
    if script.ends_with("@openai/codex/bin/codex.js") {
        return find_codex(&script);
    }
    match script.ends_with("bin/pi-launcher.js") {
        true => find_pi(&script, command.program),
        false => Ok(command),
    }
}

/// What the launcher of Pi's own installer does on Windows: `install/releases/<version>` beside its directory.
fn find_pi(launcher: &Path, node: PathBuf) -> Result<ResolvedCommand, String> {
    let installed = launcher.ancestors().nth(2).ok_or("it has no directory")?;
    let installed = installed.join("install");
    let read = |path: &Path| {
        let text = fs::read_to_string(path);
        text.map_err(|error| format!("can't read {}: {error}", path.display()))
    };
    let version = read(&installed.join("current-version"))?;
    let package = installed.join("releases").join(version.trim());
    let package = package.join("node_modules/@earendil-works/pi-coding-agent");
    let about: serde_json::Value = serde_json::from_str(&read(&package.join("package.json"))?)
        .map_err(|error| error.to_string())?;
    let script = about["bin"]["pi"].as_str().or(about["bin"].as_str());
    let script = package.join(script.ok_or("Pi's package names no program")?);
    if !script.is_file() {
        return Err(format!("{} doesn't exist", script.display()));
    }
    let env = vec![("PI_MANAGED_INSTALL_ROOT".into(), installed.into())];
    Ok(ResolvedCommand {
        env,
        ..ResolvedCommand::new(node, vec![script.into()])
    })
}

fn find_codex(script: &Path) -> Result<ResolvedCommand, String> {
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
        .map(|program| ResolvedCommand::new(program, Vec::new()))
        .ok_or_else(|| format!("the native program of {package} isn't installed"))
}

/// Without the `\\?\` that Windows puts before a path it was asked to resolve. Not every program takes that:
/// Pi makes a folder's name of it, and `cmd.exe` works in `C:\Windows` instead. A path that means something else
/// without it, or nothing, keeps it.
pub fn plain_path(path: &Path) -> PathBuf {
    let plain = path.to_str().and_then(|text| {
        let rest = text.strip_prefix(r"\\?\")?;
        let (start, names) = match rest.strip_prefix(r"UNC\") {
            Some(share) => (r"\\", share),
            None => {
                let (drive, names) = rest.split_at_checked(3)?;
                let is_drive = drive.ends_with(r":\")
                    && drive.starts_with(|it: char| it.is_ascii_alphabetic());
                (is_drive.then_some(drive)?, names)
            }
        };
        let plain = format!("{start}{names}");
        let fits = plain.encode_utf16().count() < LONGEST_PLAIN_PATH;
        let mut names = names.split('\\');
        (fits && !names.any(is_name_changed)).then_some(plain)
    });
    plain.map_or_else(|| path.to_owned(), PathBuf::from)
}

/// Windows' `MAX_PATH`, which counts the zero at the end.
const LONGEST_PLAIN_PATH: usize = 260;

/// Whether Windows reads this name in a path as another one: it drops dots and spaces at the end, and takes the
/// names of devices for those, whatever follows a dot.
fn is_name_changed(name: &str) -> bool {
    let device = name.split(['.', ':']).next().unwrap_or(name).trim_end();
    let device = device.to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|kind| {
        let number = device
            .strip_prefix(kind)
            .map(|it| it.chars().collect::<Vec<_>>());
        matches!(number.as_deref(), Some(['0'..='9' | '¹' | '²' | '³']))
    });
    let devices = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    name.ends_with(['.', ' ']) || numbered || devices.contains(&device.as_str())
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

#[cfg(test)]
mod tests {
    use super::plain_path;
    use std::path::Path;

    #[test]
    fn a_path_loses_its_prefix_only_where_it_means_the_same_without() {
        let longest = "a".repeat(256);
        let fits = format!(r"\\?\C:\{longest}");
        let too_long = format!(r"\\?\C:\{longest}a");
        for (given, plain) in [
            (r"\\?\C:\work\.tmpAb 1", r"C:\work\.tmpAb 1"),
            (r"\\?\d:\", r"d:\"),
            (
                r"\\?\C:\console\com\com10\nul-1",
                r"C:\console\com\com10\nul-1",
            ),
            (r"\\?\UNC\server\share\work", r"\\server\share\work"),
            (&fits, &fits[4..]),
        ] {
            assert_eq!(plain_path(Path::new(given)), Path::new(plain), "{given}");
        }
        for kept in [
            r"C:\work",
            r"\\server\share",
            r"/tmp/work",
            r"work",
            r"\\.\C:\work",
            r"\\?\C:",
            r"\\?\é:\work",
            r"\\?\Volume{0b7e}\work",
            r"\\?\GLOBALROOT\Device\Harddisk0",
            r"\\?\C:\work\con",
            r"\\?\C:\Nul.txt\work",
            r"\\?\C:\work\LPT1",
            r"\\?\C:\work\com².log",
            r"\\?\C:\work.\src",
            r"\\?\C:\work \src",
            r"\\?\C:\work\..\src",
            r"\\?\UNC\server\share\aux",
            &too_long,
        ] {
            assert_eq!(plain_path(Path::new(kept)), Path::new(kept));
        }
    }
}
