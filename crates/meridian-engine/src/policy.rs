//! What an agent may do, how hard it thinks and when it compacts, the same for every CLI: each one's module turns a [`Policy`]
//! into its own arguments, for a spawn and a chat alike. Also what decides on a call that a CLI's hook asks about. No I/O.
//!
//! **A CLI's own rules for shell commands aren't enough.** A hook of the person's may rewrite a command before the CLI looks at it
//! (`git stash` becomes `rtk git stash`), and no rule of ours matches then. A hook sees each command as the agent wrote it, whatever
//! other hooks make of it. Where a CLI takes such rules for one launch, it gets them too, for a command that only becomes a denied
//! one by such a hook.
//!
//! It is a guard against accidents and no sandbox: `bash -c`, `sudo`, substitutions, scripts and interpreters get past it. Don't
//! add a shell parser for one of those.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::path::PathBuf;

/// What an agent does without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// It asks the person, in the way that the CLI has for that.
    Confirm,
    /// A model of the CLI's decides what goes through.
    Auto,
    #[default]
    Open,
}

impl Approval {
    pub const ALL: [Self; 3] = [Self::Confirm, Self::Auto, Self::Open];

    pub fn name(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Auto => "auto",
            Self::Open => "open",
        }
    }

    pub fn is_open(&self) -> bool {
        *self == Self::Open
    }

    /// By any name that a profile, a setting or a person has for it.
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "confirm" => Self::Confirm,
            "auto" => Self::Auto,
            "open" | "never" | "yolo" | "default" => Self::Open,
            _ => return None,
        })
    }
}

impl fmt::Display for Approval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What one launch is held to. A host writes it to a file, which the hook reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// None where the CLI's own arguments say it ([`crate::adapter::own_permissions`]): then ours say nothing of it, and nobody here
    /// knows it. An older build takes that for open, and only the CLI's launch goes by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
    /// What of that the CLI has to be told in its requests too, by its own names.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub own_permissions: Map<String, Value>,
    pub allow_native_subagents: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// How many tokens a conversation may have before it is summarized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_percent: Option<u8>,
    /// By the CLI's own names. One with a scope, `Skill(init)`, denies only that.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
    /// Patterns of shell commands: `git stash *`, which is also `git stash` alone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_commands: Vec<String>,
    /// As `denied_tools`, and before one of these it asks, in an open agent too. Only of a CLI that can ([`crate::adapter::asks`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked_tools: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked_commands: Vec<String>,
    /// For OpenCode: the ordered rules from Mars (`tools.opencode_permission`), which include any author overrides.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub opencode_rules: Vec<OpenCodeRule>,
    /// Where the agent works beside the directory that the CLI starts in. In `auto` and `confirm` they save a question and are no
    /// fence; in Claude they also open a worktree for its own sandbox.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
    /// The repositories of all those directories: each one's `.git`, and for a linked worktree what it shares and its own part of that. To
    /// commit, an agent in a sandbox has to write there.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<PathBuf>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            approval: Some(Approval::Open),
            own_permissions: Map::new(),
            allow_native_subagents: false,
            effort: None,
            compact_tokens: None,
            compact_percent: None,
            denied_tools: Vec::new(),
            denied_commands: Vec::new(),
            asked_tools: Vec::new(),
            asked_commands: Vec::new(),
            opencode_rules: Vec::new(),
            folders: Vec::new(),
            repositories: Vec::new(),
        }
    }
}

/// One rule of OpenCode's permission list, as Mars built it, in the order OpenCode's last-match rule reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeRule {
    pub permission: String,
    pub pattern: String,
    pub action: String,
}

/// The program that decides on a call ([`crate::adapter::decide`]), which gets the CLI's name and the policy's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyHook {
    pub program: String,
    pub file: String,
}

/// How long a CLI waits for the hook. All of them let the call run once that is over, so the program itself refuses long before
/// ([`DECIDES_WITHIN_SECS`]), and this is never reached.
pub(crate) const HOOK_LIMIT_SECS: u64 = 3600;
/// How long the program may take before it has to refuse.
pub const DECIDES_WITHIN_SECS: u64 = 5;
/// The words after the program and before the file are these, around the CLI's name.
pub const HOOK_COMMAND: [&str; 2] = ["hook", "pre-tool-use"];

const BLOCKED: &str = "Blocked by Meridian policy: ";

/// What the agent is told of a call that nobody could decide on.
pub fn undecided(why: &str) -> String {
    format!(
        "{BLOCKED}Meridian couldn't check this call, and so refuses it: {why}. Tell your user or whoever started you"
    )
}

/// What a CLI asks its hook.
#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    /// By the CLI's own name.
    pub tool: String,
    /// Of a tool that runs one in a shell.
    pub command: Option<String>,
}

/// What the policy has against a call, for the agent or for whoever is asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Objection {
    Denies(String),
    Asks(String),
}

/// How a CLI is told that a call may not run, or not unasked. To let it run, the hook ends without a word: any other answer would have a
/// say in the person's own permissions.
#[derive(Debug, PartialEq, Eq)]
pub enum HookAnswer {
    /// By this on its standard output.
    Print(String),
    /// By its ending with 2 and this on standard error.
    Fail(String),
}

impl PolicyHook {
    /// For a shell: the program with its arguments.
    pub(crate) fn command(&self, cli: &str) -> String {
        let [hook, event] = HOOK_COMMAND;
        let words = [&self.program, hook, cli, event, &self.file];
        words.map(|it| quoted(it, cfg!(windows))).join(" ")
    }

    /// The same for a CLI that takes 2 as a refusal and any other failure as nothing. Without a shell it would take a program that
    /// isn't there any more as nothing, too.
    pub(crate) fn refusing_command(&self, cli: &str) -> String {
        format!("{} || exit 2", self.command(cli))
    }
}

/// For `sh`, or for `cmd`, where no path has a quote in it.
pub(crate) fn quoted(word: &str, for_cmd: bool) -> String {
    match for_cmd {
        true => format!("\"{word}\""),
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

impl Policy {
    /// It asks, or has a model decide.
    pub fn asks(&self) -> bool {
        self.approval.is_some_and(|it| !it.is_open())
    }

    /// The tools that are denied altogether.
    pub(crate) fn whole_tools(&self) -> impl Iterator<Item = &str> {
        self.denied_tools
            .iter()
            .map(String::as_str)
            .filter(|it| !it.contains('('))
    }

    /// What in the repositories stays closed: the hooks, and the settings that name programs. Git would run those outside of the sandbox later.
    pub(crate) fn closed(&self) -> impl Iterator<Item = PathBuf> {
        // The part of a linked worktree has neither.
        let is_part = |it: &PathBuf| {
            let mut others = self.repositories.iter();
            others.any(|other| other != it && it.starts_with(other))
        };
        let whole = self.repositories.iter().filter(move |it| !is_part(it));
        whole.flat_map(|it| ["hooks", "config"].map(|name| it.join(name)))
    }

    pub(crate) fn scoped_tools(&self) -> impl Iterator<Item = &str> {
        self.denied_tools
            .iter()
            .map(String::as_str)
            .filter(|it| it.contains('('))
    }

    /// The tools that it asks about have rules of the CLI's own, which no other hook gets past.
    pub fn objects(&self, call: &Call) -> Option<Objection> {
        if self.whole_tools().any(|it| it == call.tool) {
            let why = format!("{BLOCKED}this agent may not use {}", call.tool);
            return Some(Objection::Denies(why));
        }
        let command = call.command.as_deref()?;
        let segments = segments(command);
        let among = |patterns: &[String]| {
            let is_one = |it: &&String| segments.iter().any(|segment| matches(it, segment));
            patterns.iter().find(is_one).cloned()
        };
        if let Some(denied) = among(&self.denied_commands) {
            return Some(Objection::Denies(format!(
                "{BLOCKED}this agent may not run `{denied}`. Attempted: {command}"
            )));
        }
        let asked = among(&self.asked_commands)?;
        Some(Objection::Asks(format!(
            "this agent's profile has it ask before `{asked}`"
        )))
    }
}

/// The commands of a line, which `;`, `&`, `|` and line ends divide outside of quotes. As Python Meridian does it
/// (`tool_policy_runtime/evaluate.py`), and both decide alike on `tests/fixtures/tool_policy_cases.json`. Each segment is
/// matched as written, so options between a program and its subcommand (such as `git -C <dir> stash`) get past by design.
fn segments(command: &str) -> Vec<String> {
    // These have quoting of their own, which isn't followed. An escaped quote ends the string there, as an escape read wrongly could hide
    // what comes after it.
    const OWN_QUOTING: [&str; 5] = ["#", "<<", "$(", "`", "$'"];
    let escapes = !OWN_QUOTING.iter().any(|it| command.contains(it));
    let mut segments = vec![String::new()];
    let mut rest = command;
    while let Some(first) = rest.chars().next() {
        let (token, after) = rest.split_at(token_len(rest, first, escapes));
        rest = after;
        match first {
            ';' | '&' | '|' | '\n' => segments.push(String::new()),
            _ => segments.last_mut().expect("there is one").push_str(token),
        }
    }
    let trimmed = segments.iter().map(|it| it.trim().to_owned());
    trimmed.filter(|it| !it.is_empty()).collect()
}

/// Of a whole string in quotes, a character with the backslash before it, or a single one. A quote that never closes is a single one, so
/// what follows it is still divided. So is a backslash before a line end, which divides too.
fn token_len(text: &str, first: char, escapes: bool) -> usize {
    let single = first.len_utf8();
    let mut others = text[single..].char_indices();
    if first == '\\' && escapes {
        let escaped = others.next().filter(|(_, it)| *it != '\n');
        return single + escaped.map_or(0, |(_, it)| it.len_utf8());
    }
    if !matches!(first, '\'' | '"') {
        return single;
    }
    while let Some((at, it)) = others.next() {
        if it == first {
            return single + at + it.len_utf8();
        }
        if it == '\\' && first == '"' && escapes {
            others.next();
        }
    }
    single
}

/// `*` stands for anything, and ` *` at the end for nothing too.
fn matches(pattern: &str, value: &str) -> bool {
    if pattern.strip_suffix(" *") == Some(value) {
        return true;
    }
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = value.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}
