//! Reading the words of a command. An option is taken out by whoever knows it, and what is left is a mistake.

use mars_schema::agent::EffortRequest;
use meridian::wire::ThreadRef;
use meridian_engine::adapter::{Approval, HarnessKind};
use std::ffi::OsString;
use std::path::PathBuf;

/// The only option whose value may look like one of ours: it goes to the CLI as it is.
const VERBATIM: &str = "--arg";

/// What else an option of ours may be called.
const ALSO: &[(&str, &str)] = &[
    ("-C", "--directory"),
    ("-a", "--agent"),
    ("-f", "--file"),
    ("-m", "--model"),
    ("-n", "--limit"),
    ("-p", "--prompt"),
    ("-s", "--skills"),
    ("--background", "--bg"),
    ("--description", "--desc"),
    ("--no-background", "--no-bg"),
];

/// Those of Python Meridian that no command here has, with what to do instead. An agent that learned them there can't ask.
const NOT_HERE: &[(&str, &str)] = &[
    (
        "--autocompact",
        "the harness's own settings say when it makes a conversation shorter",
    ),
    (
        "--autocompact-pct",
        "the harness's own settings say when it makes a conversation shorter",
    ),
    (
        "--config",
        "give the setting as its variable, which `config show` names, or write it into meridian.local.toml",
    ),
    (
        "--fork-fresh",
        "--from starts a new agent that is told where the work stands",
    ),
    (
        "--goal",
        "write into the prompt what has to be true at the end",
    ),
    ("--ignore-direnv", "no .envrc is read here"),
    ("--metadata", "--desc says what a spawn is for"),
    (
        "--network",
        "say what the agent may do with --approval, or in its profile",
    ),
    ("--project", "-C <a directory of the project> names it"),
    (
        "--prompt-var",
        "write the prompt as the agent is to read it",
    ),
    ("--quiet", "--bg prints the handle alone"),
    (
        "--sandbox",
        "say what the agent may do with --approval, or in its profile",
    ),
    ("--verbose", "`attach <handle>` shows what a spawn does"),
];

fn named(arg: String) -> String {
    let ours = ALSO.iter().find(|it| it.0 == arg);
    ours.map_or(arg, |it| it.1.to_owned())
}

/// A missing value must not swallow the next option, in particular --dry-run. Another literal one is given as --name=value.
fn is_value(next: &str) -> bool {
    !next.starts_with('-') || next == "-" || next.contains(char::is_whitespace)
}

/// Takes out `-C`, wherever it is: the program goes there before it does anything. What follows `mars` is Mars's.
pub fn take_directory(args: &mut Vec<OsString>) -> Result<Option<OsString>, String> {
    let mut directory = None;
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        let arg = named(arg.to_string_lossy().into_owned());
        if arg == "--" || (at == 0 && arg == "mars") {
            break;
        }
        if arg == "--directory" {
            args.remove(at);
            let next = args.get(at);
            if !next.is_some_and(|it| is_value(&it.to_string_lossy())) {
                return Err("-C needs a directory".to_owned());
            }
            directory = Some(args.remove(at));
        } else if let Some(given) = arg.strip_prefix("--directory=") {
            directory = Some(given.into());
            args.remove(at);
        } else {
            at += 1 + usize::from(arg == VERBATIM);
        }
    }
    Ok(directory)
}

/// `--json work show x` means `work show x --json`, as it does for Python Meridian. Without a command these are a chat's.
pub fn command_first(mut args: Vec<String>) -> Vec<String> {
    let mut lead = 0;
    while let Some(arg) = args.get(lead) {
        lead += match arg.as_str() {
            "--json" => 1,
            "--format" | "--machine" => 2,
            it if it.starts_with("--format=") || it.starts_with("--machine=") => 1,
            _ => break,
        };
    }
    if args.get(lead).is_none_or(|it| it.starts_with('-')) {
        return args;
    }
    let mut command = args.split_off(lead);
    let words = command.iter().position(|it| it.starts_with('-'));
    let words = words.unwrap_or(command.len());
    command.splice(words..words, args);
    command
}

pub fn asks_for_help(args: &[String]) -> bool {
    let mut args = Args::new(args.to_vec());
    args.flag("--help") || args.flag("-h")
}

/// Looked for before anything else is, so that a mistake in the rest is told as JSON too.
pub fn asks_for_json(args: &[String]) -> bool {
    Args::new(args.to_vec()).json() == Ok(true)
}

/// Arguments, from which options are taken out one by one. What is left at the end is a mistake. **Nothing here knows which options take a
/// value**: whoever asks for one as a [`value`](Self::value) takes what follows it too, so words are asked for last.
pub struct Args {
    /// What was taken out leaves a gap, so that an option without its value doesn't get the word after the gap.
    args: Vec<Option<String>>,
    /// After a lone `--`.
    rest: Vec<String>,
}

/// Of `--name` and `--name=value`.
fn name_of(arg: &str) -> &str {
    arg.split_once('=').map_or(arg, |it| it.0)
}

impl Args {
    pub fn new(args: Vec<String>) -> Self {
        let mut left = args.into_iter();
        let mut args = Vec::new();
        while let Some(arg) = left.next() {
            if arg == "--" {
                break;
            }
            let arg = named(arg);
            let value = (arg == VERBATIM).then(|| left.next()).flatten();
            args.push(Some(
                value.map_or(arg, |value| format!("{VERBATIM}={value}")),
            ));
        }
        Self {
            args,
            rest: left.collect(),
        }
    }

    /// The option, with its value if it has one that `takes` allows.
    fn take(&mut self, wanted: &str, takes: fn(&str) -> bool) -> Option<Option<String>> {
        let is_it = |arg: &Option<String>| arg.as_deref().map(name_of) == Some(wanted);
        let at = self.args.iter().position(is_it)?;
        let arg = self.args[at].take()?;
        if let Some((_, value)) = arg.split_once('=') {
            return Some(Some(value.to_owned()));
        }
        let next = self.args.get_mut(at + 1);
        Some(next.and_then(|it| it.take_if(|it| takes(it))))
    }

    /// Whether the answer is to be JSON, by `--json` or Python Meridian's `--format json`.
    pub fn json(&mut self) -> Result<bool, String> {
        let is_asked = self.flag("--json");
        match self.value("--format")?.as_deref() {
            None => Ok(is_asked),
            Some("json") => Ok(true),
            Some("text") if !is_asked => Ok(false),
            Some(_) => {
                Err("--format is json or text, and --json is the short way to say json".to_owned())
            }
        }
    }

    /// One with a value is left, as a mistake.
    pub fn flag(&mut self, wanted: &str) -> bool {
        let mut args = self.args.iter_mut();
        args.any(|it| it.take_if(|it| it == wanted).is_some())
    }

    pub fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        let taken = self.take(name, is_value);
        let value = taken.map(|value| {
            value.ok_or_else(|| {
                format!("{name} needs a value; use {name}=<value> for a value starting with -")
            })
        });
        value.transpose()
    }

    /// Of one that means something without a value too.
    pub fn optional_value(&mut self, name: &str) -> Option<Option<String>> {
        self.take(name, |next| !next.starts_with('-'))
    }

    /// Of `--env`: what goes above the environment of this command.
    pub fn env(&mut self) -> Result<Vec<(String, String)>, String> {
        let given = self.values("--env")?;
        let pairs = given.iter().map(|it| {
            let pair = it.split_once('=').filter(|(name, _)| !name.is_empty());
            let pair = pair.map(|(name, value)| (name.to_owned(), value.to_owned()));
            // Not what was given, which may be a secret alone.
            pair.ok_or_else(|| "--env takes NAME=VALUE".to_owned())
        });
        pairs.collect()
    }

    /// The sessions that a new one is to start from.
    pub fn sources(&mut self) -> Vec<ThreadRef> {
        let all = std::iter::from_fn(|| self.optional_value("--from"));
        let all = all.map(|it| it.map_or(ThreadRef::Caller, ThreadRef::Thread));
        all.collect()
    }

    pub fn skills(&mut self) -> Result<Vec<String>, String> {
        let named = self.values("--skills")?;
        let all = named.iter().flat_map(|it| it.split(','));
        let all: Vec<_> = all.map(|it| it.trim().to_owned()).collect();
        match all.iter().any(String::is_empty) {
            true => Err("--skills takes names with a comma between them: --skills a,b".to_owned()),
            false => Ok(all),
        }
    }

    /// Whichever of these is there.
    pub fn any_of(&self, names: &[&'static str]) -> Option<&'static str> {
        let is_there = |wanted: &&&str| {
            let mut args = self.args.iter().flatten();
            args.any(|it| name_of(it) == **wanted)
        };
        names.iter().find(is_there).copied()
    }

    /// Those that are no options, whatever else is there.
    pub fn words_alone(&self) -> Vec<String> {
        let words = self.args.iter().flatten().filter(|it| !it.starts_with('-'));
        words.chain(&self.rest).cloned().collect()
    }

    /// Of one that may be there more than once.
    pub fn values(&mut self, name: &str) -> Result<Vec<String>, String> {
        std::iter::from_fn(|| self.value(name).transpose()).collect()
    }

    pub fn positional<const N: usize>(self, what: &str) -> Result<[String; N], String> {
        let words = self.words()?;
        words.try_into().map_err(|_| format!("expected {what}"))
    }

    pub fn words(self) -> Result<Vec<String>, String> {
        let words = self
            .args
            .into_iter()
            .flatten()
            .map(|arg| match arg.starts_with("--") {
                true => Err(unknown(name_of(&arg))),
                false => Ok(arg),
            });
        words.chain(self.rest.into_iter().map(Ok)).collect()
    }
}

fn unknown(name: &str) -> String {
    if name == "--directory" {
        return "-C works in a shell alone".to_owned();
    }
    match NOT_HERE.iter().find(|it| it.0 == name) {
        Some((_, instead)) => format!("there is no {name} here: {instead}"),
        None => format!("unknown option {name}"),
    }
}

pub fn parse_harness(args: &mut Args) -> Result<Option<HarnessKind>, String> {
    let harness = args.value("--harness")?.map(|name| {
        let known = HarnessKind::named(&name);
        known.ok_or_else(|| {
            let names = HarnessKind::ALL.map(|it| it.name()).join(", ");
            format!("--harness is one of {names}, not {name}")
        })
    });
    harness.transpose()
}

/// `--yolo` is the short way to say that it may do everything.
pub fn parse_approval(args: &mut Args) -> Result<Option<Approval>, String> {
    let is_open = args.flag("--yolo");
    let named = args.value("--approval")?;
    if is_open && named.is_some() {
        return Err("give --yolo, which is --approval open, or --approval, not both".to_owned());
    }
    let named = named.or_else(|| is_open.then(|| Approval::Open.name().to_owned()));
    let approval = named.map(|name| {
        let known = Approval::named(&name);
        known.ok_or_else(|| {
            let names = Approval::ALL.map(Approval::name).join(", ");
            format!("--approval is one of {names}, not {name}")
        })
    });
    approval.transpose()
}

pub fn parse_effort(args: &mut Args) -> Result<Option<String>, String> {
    let effort = args.value("--effort")?.map(|name| {
        let known = EffortRequest::parse(&name).map(|it| it.as_str().to_owned());
        known.ok_or_else(|| {
            let names = EffortRequest::VALUES.join(", ");
            format!("--effort is one of {names}, not {name}")
        })
    });
    effort.transpose()
}

/// The daemon has another working directory.
pub fn absolute(path: impl Into<PathBuf>) -> Result<PathBuf, String> {
    std::path::absolute(path.into()).map_err(|error| error.to_string())
}

/// Any directory in a project says which one is meant.
pub fn here() -> Result<Option<PathBuf>, String> {
    absolute(".").map(Some)
}

/// A bare name is looked up on `PATH`.
pub fn parse_program(args: &mut Args) -> Result<Option<PathBuf>, String> {
    match args.value("--program")?.map(PathBuf::from) {
        Some(program) if program.components().count() > 1 => Ok(Some(absolute(program)?)),
        program => Ok(program),
    }
}
