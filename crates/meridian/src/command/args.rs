//! Reading the words of a command. An option is taken out by whoever knows it, and what is left is a mistake.

use mars_schema::agent::EffortRequest;
use meridian::wire::ThreadRef;
use meridian_engine::adapter::{Approval, HarnessKind};
use std::ffi::OsString;
use std::path::PathBuf;

/// The options that need a value. An option that is added has to be here too.
const WITH_VALUE: &[&str] = &[
    "--agent",
    "--approval",
    "--arg",
    "--around",
    "--assignment",
    "--before",
    "--ca-cert",
    "--continue",
    "--data-dir",
    "--desc",
    "--directory",
    "--effort",
    "--env",
    "--expand",
    "--file",
    "--fingerprint",
    "--format",
    "--goal",
    "--harness",
    "--held",
    "--kind",
    "--limit",
    "--listen",
    "--machine",
    "--may-join",
    "--model",
    "--name",
    "--parent",
    "--program",
    "--prompt",
    "--prompt-file",
    "--python-home",
    "--reason",
    "--reason-file",
    "--relpath",
    "--retire-at",
    "--skills",
    "--status",
    "--system-prompt-file",
    "--task-dir",
    "--timeout",
    "--tls-cert",
    "--tls-key",
    "--token",
    "--ttl",
    "--uses",
    "--view",
    "--work",
];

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

/// The same, unless another option follows. `--name=value` works for both.
const MAY_HAVE_VALUE: &[&str] = &["--fork", "--from"];

fn named(arg: String) -> String {
    let ours = ALSO.iter().find(|it| it.0 == arg);
    ours.map_or(arg, |it| it.1.to_owned())
}

// A missing value must not swallow the next option, in particular --dry-run.
// --arg passes an option through to the CLI. Other literal options use --name=value.
fn takes(name: &str, next: &str) -> bool {
    name == "--arg" || !next.starts_with('-') || next == "-" || next.contains(char::is_whitespace)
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
            if !args
                .get(at)
                .is_some_and(|next| takes(&arg, &next.to_string_lossy()))
            {
                return Err("-C needs a directory".to_owned());
            }
            directory = Some(args.remove(at));
        } else if let Some(given) = arg.strip_prefix("--directory=") {
            directory = Some(given.into());
            args.remove(at);
        } else {
            let value = WITH_VALUE.contains(&&*arg)
                && args
                    .get(at + 1)
                    .is_some_and(|next| takes(&arg, &next.to_string_lossy()));
            at += 1 + usize::from(value);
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
    args.flag("--help") || args.has_short_help()
}

/// Looked for before anything else is, so that a mistake in the rest is told as JSON too.
pub fn asks_for_json(args: &[String]) -> bool {
    Args::new(args.to_vec()).json() == Ok(true)
}

enum Arg {
    Word(String),
    Option { name: String, value: Option<String> },
}

/// Arguments, from which options are taken out one by one. What is left at the end is a mistake.
pub struct Args {
    args: Vec<Arg>,
    /// After a lone `--`.
    rest: Vec<String>,
}

impl Args {
    pub fn new(args: Vec<String>) -> Self {
        let mut left = args.into_iter().peekable();
        let mut args = Vec::new();
        while let Some(arg) = left.next() {
            if arg == "--" {
                break;
            }
            let arg = named(arg);
            args.push(match arg.split_once('=') {
                _ if !arg.starts_with("--") => Arg::Word(arg),
                Some((name, value)) => Arg::Option {
                    name: name.to_owned(),
                    value: Some(value.to_owned()),
                },
                None => Arg::Option {
                    value: match arg.as_str() {
                        name if WITH_VALUE.contains(&name) => left.next_if(|it| takes(name, it)),
                        name if MAY_HAVE_VALUE.contains(&name) => {
                            left.next_if(|it| !it.starts_with('-'))
                        }
                        _ => None,
                    },
                    name: arg,
                },
            });
        }
        Self {
            args,
            rest: left.collect(),
        }
    }

    fn take(&mut self, wanted: &str) -> Option<Option<String>> {
        let is_it = |arg: &Arg| matches!(arg, Arg::Option { name, .. } if name == wanted);
        let at = self.args.iter().position(is_it)?;
        match self.args.remove(at) {
            Arg::Option { value, .. } => Some(value),
            Arg::Word(_) => None,
        }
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

    fn has_short_help(&self) -> bool {
        let mut args = self.args.iter();
        args.any(|arg| matches!(arg, Arg::Word(word) if word == "-h"))
    }

    /// One with a value is left, as a mistake.
    pub fn flag(&mut self, wanted: &str) -> bool {
        let is_it = |arg: &Arg| matches!(arg, Arg::Option { name, value: None } if name == wanted);
        let at = self.args.iter().position(is_it);
        at.map(|at| self.args.remove(at)).is_some()
    }

    pub fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        debug_assert!(WITH_VALUE.contains(&name), "{name}");
        let taken = self.take(name);
        let value = taken.map(|value| {
            value.ok_or_else(|| {
                format!("{name} needs a value; use {name}=<value> for a value starting with -")
            })
        });
        value.transpose()
    }

    /// Of one that means something without a value too.
    pub fn optional_value(&mut self, name: &str) -> Option<Option<String>> {
        debug_assert!(MAY_HAVE_VALUE.contains(&name), "{name}");
        self.take(name)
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
            let mut args = self.args.iter();
            args.any(|arg| matches!(arg, Arg::Option { name, .. } if name == **wanted))
        };
        names.iter().find(is_there).copied()
    }

    /// Those that are no options, whatever else is there.
    pub fn words_alone(&self) -> Vec<String> {
        let words = self.args.iter().filter_map(|arg| match arg {
            Arg::Word(word) => Some(word),
            Arg::Option { .. } => None,
        });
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
        let words = self.args.into_iter().map(|arg| match arg {
            Arg::Word(word) => Ok(word),
            Arg::Option { name, .. } => Err(unknown(&name)),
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
