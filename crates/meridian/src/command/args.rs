//! Reading the words of a command. An option is taken out by whoever knows it, and what is left is a mistake.

use mars_schema::agent::EffortRequest;
use meridian::wire::ThreadRef;
use meridian_engine::adapter::{Approval, HarnessKind};
use std::path::PathBuf;

/// The options that take what follows them, whatever that looks like. An option that is added has to be here too.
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
    "--effort",
    "--expand",
    "--file",
    "--fingerprint",
    "--harness",
    "--held",
    "--kind",
    "--limit",
    "--listen",
    "--machine",
    "--may-join",
    "--model",
    "--program",
    "--prompt",
    "--prompt-file",
    "--python-home",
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

/// The same, unless another option follows. `--name=value` works for both.
const MAY_HAVE_VALUE: &[&str] = &["--fork", "--from"];

pub fn asks_for_help(args: &[String]) -> bool {
    let mut args = Args::new(args.to_vec());
    args.flag("--help") || args.has_short_help()
}

/// Looked for before anything else is, so that a mistake in the rest is told as JSON too.
pub fn asks_for_json(args: &[String]) -> bool {
    Args::new(args.to_vec()).flag("--json")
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
            let arg = if arg == "-s" {
                "--skills".to_owned()
            } else {
                arg
            };
            args.push(match arg.split_once('=') {
                _ if !arg.starts_with("--") => Arg::Word(arg),
                Some((name, value)) => Arg::Option {
                    name: name.to_owned(),
                    value: Some(value.to_owned()),
                },
                None => Arg::Option {
                    value: match arg.as_str() {
                        name if WITH_VALUE.contains(&name) => left.next(),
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
        let value = taken.map(|value| value.ok_or_else(|| format!("{name} needs a value")));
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
            Arg::Option { name, .. } => Err(format!("unknown option {name}")),
        });
        words.chain(self.rest.into_iter().map(Ok)).collect()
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

pub fn parse_approval(args: &mut Args) -> Result<Option<Approval>, String> {
    let approval = args.value("--approval")?.map(|name| {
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
