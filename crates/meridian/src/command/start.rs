//! What a person's chat and a spawn are both started with, and the text that either is given first.

use super::args::{Args, parse_approval, parse_effort, parse_harness, parse_program};
use meridian::wire::{LaunchOptions, ThreadRef};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A file that is longer is only named. It is what Python Meridian takes, and an agent reads the rest better in parts.
const LONGEST_FILE: u64 = 100 << 10;

/// How something starts, and as what.
pub struct Start {
    pub options: LaunchOptions,
    /// The ended one that goes on.
    pub resume: Option<String>,
    pub from: Vec<ThreadRef>,
    pub task_dir: Option<String>,
    pub work: Option<String>,
    pub prompt: Prompt,
    /// Only what it would come to.
    pub dry_run: bool,
}

/// Options a CLI can be given anew on each start or attach.
pub fn read_how(args: &mut Args, is_elsewhere: bool) -> Result<LaunchOptions, String> {
    Ok(LaunchOptions {
        program: match is_elsewhere {
            true => args.value("--program")?.map(PathBuf::from),
            false => parse_program(args)?,
        },
        args: args.values("--arg")?,
        model: args.value("--model")?,
        effort: parse_effort(args)?,
        approval: parse_approval(args)?,
        ..LaunchOptions::default()
    })
}

impl Start {
    /// `what` it is called.
    pub fn read(args: &mut Args, what: &str, is_elsewhere: bool) -> Result<Self, String> {
        let task_dir = args.value("--task-dir")?;
        let mut options = read_how(args, is_elsewhere)?;
        options.harness = parse_harness(args)?;
        options.task_dir = task_dir.as_ref().map(PathBuf::from);
        options.agent = args.value("--agent")?;
        options.skills = args.skills()?;
        let start = Self {
            options,
            resume: args.value("--continue")?,
            from: args.sources(),
            task_dir,
            work: args.value("--work")?,
            prompt: Prompt::read(args)?,
            dry_run: args.flag("--dry-run"),
        };
        if start.resume.is_some() {
            if !start.from.is_empty() {
                return Err("--from can't be combined with --continue, which has the whole conversation already".to_owned());
            }
            start.options.check_continue(what)?;
        }
        Ok(start)
    }

    /// What is to run.
    pub fn names_one(&self) -> bool {
        self.options.names_one()
    }
}

/// The first message, as it was asked for. Nothing of it has been read yet.
pub struct Prompt {
    text: Option<String>,
    file: Option<String>,
    /// That go with it.
    files: Vec<String>,
}

impl Prompt {
    fn read(args: &mut Args) -> Result<Self, String> {
        let prompt = Self {
            text: args.value("--prompt")?,
            file: args.value("--prompt-file")?,
            files: args.values("--file")?,
        };
        match prompt.text.is_some() && prompt.file.is_some() {
            true => Err("give --prompt or --prompt-file, not both".to_owned()),
            false => Ok(prompt),
        }
    }

    pub fn is_given(&self) -> bool {
        self.text.is_some() || self.file.is_some()
    }

    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    /// The files, and below them what the agent is to do.
    pub fn text(self, reading: &Reading) -> io::Result<String> {
        let prompt = match (self.text, self.file) {
            (Some(text), _) => text,
            (None, Some(path)) => read_named(path, reading.for_tool)?,
            (None, None) => String::new(),
        };
        let mut parts = Vec::new();
        let mut room = reading.most.saturating_sub(prompt.len());
        for file in self.files {
            let part = reading.reference(&file, room)?;
            room = room.saturating_sub(part.len() + BETWEEN.len());
            parts.push(part);
        }
        if parts.is_empty() || !prompt.is_empty() {
            parts.push(prompt);
        }
        Ok(parts.join(BETWEEN))
    }
}

const BETWEEN: &str = "\n\n";

/// Who reads a prompt's files, and for whom.
pub struct Reading {
    pub for_tool: bool,
    /// The agent is to run on another machine, which doesn't have them.
    pub is_elsewhere: bool,
    /// How long the message may get by them.
    pub most: usize,
}

impl Reading {
    /// Its text, or that the agent is to read it itself.
    fn reference(&self, file: &str, room: usize) -> io::Result<String> {
        let path = std::path::absolute(file)?;
        let failed = |kind, why: &str| io::Error::new(kind, format!("{}: {why}", path.display()));
        let about = fs::metadata(&path).map_err(|why| failed(why.kind(), &why.to_string()))?;
        let heading = format!("# Reference: {}", path.display());
        let is_short = about.is_file() && about.len() <= LONGEST_FILE;
        // What isn't text can't be read so.
        let text = is_short.then(|| meridian::files::read(&path).ok());
        let whole = text
            .flatten()
            .map(|it| [&*heading, it.trim_end()].join(BETWEEN));
        if let Some(whole) = whole.filter(|it| it.len() + BETWEEN.len() <= room) {
            return Ok(whole);
        }
        if self.is_elsewhere {
            let why = "only a short text can go to an agent on another machine. Put it there, and name it in the prompt";
            return Err(failed(io::ErrorKind::InvalidInput, why));
        }
        let instead = match about.is_dir() {
            true => "[A directory. Look there for what you need.]",
            false => "[Not shown here. Read it from disk.]",
        };
        Ok([&*heading, instead].join(BETWEEN))
    }
}

/// The tool reads for an agent, and a shell's own commands read as that shell can.
pub fn read_named(path: String, for_tool: bool) -> io::Result<String> {
    let text = match path.as_str() {
        "-" if for_tool => Err(io::Error::other("there is no stdin to read here")),
        "-" => io::read_to_string(io::stdin()),
        path if for_tool => meridian::files::read(Path::new(path)),
        path => fs::read_to_string(path),
    };
    text.map_err(|why| io::Error::new(why.kind(), format!("{path}: {why}")))
}
