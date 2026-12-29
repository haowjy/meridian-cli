//! What Claude is told in place of what it would find by itself, since it loads no settings: the instructions of the user and
//! of the project, and where the project's skills and agents are. Claude's own rules for what counts are followed as far as
//! they are known (`.context/clis.md`). It is all text, so nothing of it gives a permission.

use super::sandbox::in_rule;
use crate::contract::UserFiles;
use crate::sandbox::System;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::scanner::TScalarStyle;

const HEADING: &str = "Codebase and user instructions are shown below. Be sure to adhere to these instructions. IMPORTANT: These \
    instructions OVERRIDE any default behavior and you MUST follow them exactly as written.\n\n";
const FIRST: &str = "# Instructions to read first\n\nThese belong to the instructions too, and aren't shown here. Before you \
    begin, read each that you may read, and follow it:\n";
const FURTHER_IN: &str = "# Instructions for a part of the project\n\nYou aren't shown these by themselves. Before you work on a \
    file, read the `CLAUDE.md` of each directory between it and the project's, or its `AGENTS.md` where it has no `CLAUDE.md`, and \
    follow it.\n";
const SKILLS: &str = "\n# Skills of this project\n\nThe Skill tool doesn't know these. When a task fits one, or when a message, a \
    skill or your instructions name it, as `/name` or otherwise, read its file and follow it. A path in it is relative to its \
    directory.\n\n";
const AGENTS: &str = "\n# Agents of this project\n\nThe Agent tool doesn't know these. When a task fits one, or when a message or \
    your instructions name it, start the `general-purpose` agent with the task, and tell it to read the file of the agent first \
    and to work as that says, with the skills that are named at its top.\n\n";

const USERS: &str = "user's private global instructions for all projects";
const PROJECTS: &str = "project instructions, checked into the codebase";
const LOCAL: &str = "user's private project instructions, not checked in";

/// As deep as Claude follows files that name others.
const HOPS: usize = 4;
/// So many names are looked at below one directory. A link there may lead to the whole disk.
const MOST_NAMES: usize = 5_000;
/// A longer file is named and not shown.
const LONGEST: usize = 1 << 20;
/// Of a skill or an agent in its list. The whole is in its file.
const DESCRIPTION: usize = 500;

pub(super) struct Places<'a> {
    pub files: &'a UserFiles<'a>,
    pub account: &'a Path,
    pub cwd: &'a Path,
    /// The root of the repository, or `cwd` outside of one.
    pub root: &'a Path,
    /// Nothing in these is handed over, whoever names it.
    pub closed: &'a [PathBuf],
    /// The rules of the user and of the project that forbid something.
    pub forbidden: &'a Forbidden,
    /// The user let this project's instructions bring in files from elsewhere.
    pub may_leave: bool,
}

/// All of it, each file read once.
pub(super) struct Catalog<'a> {
    places: &'a Places<'a>,
    seen: BTreeSet<PathBuf>,
    instructions: Vec<Instructions>,
    /// Rules for some files only: which, and where they are.
    scoped: Vec<(String, PathBuf)>,
    skills: BTreeMap<String, Entry>,
    agents: BTreeMap<String, Entry>,
    /// For the person: what couldn't be read.
    pub notes: Vec<String>,
}

struct Instructions {
    file: PathBuf,
    whose: &'static str,
    /// None where Claude's own Read has to decide whether it may be shown.
    text: Option<String>,
}

/// A file that was found.
struct Read {
    real: PathBuf,
    text: String,
    /// Or else Claude's own Read has to decide whether the agent gets the text.
    is_shown: bool,
}

struct Entry {
    description: String,
    file: PathBuf,
}

impl Places<'_> {
    /// None where there is nothing, or nothing to tell of.
    /// Of a project's file `within` is what it may not lead out of.
    fn read(&self, path: &Path, within: Option<&Path>, notes: &mut Vec<String>) -> Option<Read> {
        let real = (self.files.real)(path);
        let is_closed = self.closed.iter().any(|it| real.starts_with(it));
        let leaves = !self.may_leave && within.is_some_and(|it| !real.starts_with(it));
        if is_closed || leaves {
            return None;
        }
        let text = (self.files.text)(&real).unwrap_or_else(|why| {
            notes.push(why);
            String::new()
        });
        // Claude shows the user's own instructions whatever they forbid.
        let is_own = path.starts_with(self.account);
        let is_forbidden = || self.forbidden.covers(path) || self.forbidden.covers(&real);
        let is_shown = text.len() < LONGEST && (is_own || !is_forbidden());
        (!text.is_empty()).then_some(Read {
            real,
            text,
            is_shown,
        })
    }

    /// What it has, or nothing where it can't be read.
    fn names(&self, directory: &Path) -> Vec<PathBuf> {
        (self.files.names)(directory).unwrap_or_default()
    }

    /// The Markdown files in it, also further in.
    fn markdown(&self, directory: &Path) -> Vec<PathBuf> {
        let (mut left, mut found) = (MOST_NAMES, Vec::new());
        self.look_in(directory, HOPS, &mut left, &mut found);
        found
    }

    fn look_in(&self, directory: &Path, hops: usize, left: &mut usize, found: &mut Vec<PathBuf>) {
        for path in self.names(directory) {
            if *left == 0 {
                return;
            }
            *left -= 1;
            if path.extension().is_some_and(|it| it == "md") {
                found.push(path);
            } else if hops > 0 {
                self.look_in(&path, hops - 1, left, found);
            }
        }
    }
}

impl<'a> Catalog<'a> {
    pub fn read(places: &'a Places<'a>) -> Self {
        let mut catalog = Self {
            places,
            seen: BTreeSet::new(),
            instructions: Vec::new(),
            scoped: Vec::new(),
            skills: BTreeMap::new(),
            agents: BTreeMap::new(),
            notes: Vec::new(),
        };
        catalog.read_instructions();
        // The nearest last, since it counts.
        let above: Vec<_> = places.cwd.ancestors().collect();
        let above = above.iter().rev().filter(|it| it.starts_with(places.root));
        for configuration in above.map(|it| it.join(".claude")) {
            for file in places.markdown(&configuration.join("commands")) {
                let name = file.file_stem().map(|it| it.to_string_lossy().into_owned());
                catalog.add_entry(|it| &mut it.skills, file, name);
            }
            for folder in places.names(&configuration.join("skills")) {
                let name = folder
                    .file_name()
                    .map(|it| it.to_string_lossy().into_owned());
                catalog.add_entry(|it| &mut it.skills, folder.join("SKILL.md"), name);
            }
            for file in places.markdown(&configuration.join("agents")) {
                let name = file.file_stem().map(|it| it.to_string_lossy().into_owned());
                catalog.add_entry(|it| &mut it.agents, file, name);
            }
        }
        catalog
    }

    fn read_instructions(&mut self) {
        let places = self.places;
        self.follow(&places.account.join("CLAUDE.md"), USERS, None, HOPS, false);
        for rule in places.markdown(&places.account.join("rules")) {
            self.follow(&rule, USERS, None, HOPS, false);
        }
        let mut above: Vec<_> = places.cwd.ancestors().collect();
        // Not the root of the disk.
        above.pop();
        above.reverse();
        let mut has_own = false;
        for directory in &above {
            let within = if directory.starts_with(places.root) {
                places.root
            } else {
                directory
            };
            let mut add = |path: &Path, whose| self.follow(path, whose, Some(within), HOPS, false);
            has_own |= add(&directory.join("CLAUDE.md"), PROJECTS);
            has_own |= add(&directory.join(".claude/CLAUDE.md"), PROJECTS);
            for rule in places.markdown(&directory.join(".claude/rules")) {
                add(&rule, PROJECTS);
            }
            has_own |= add(&directory.join("CLAUDE.local.md"), LOCAL);
        }
        for directory in above.iter().filter(|_| !has_own) {
            for name in ["AGENTS.md", ".claude/AGENTS.md"] {
                self.follow(
                    &directory.join(name),
                    PROJECTS,
                    Some(directory),
                    HOPS,
                    false,
                );
            }
        }
    }

    /// Whether the file is there. With it come those that it names, and if it `is_named` alone, so are they.
    fn follow(
        &mut self,
        path: &Path,
        whose: &'static str,
        within: Option<&Path>,
        hops: usize,
        is_named: bool,
    ) -> bool {
        let Some(found) = self.places.read(path, within, &mut self.notes) else {
            return false;
        };
        let Read { real, text, .. } = found;
        if !self.seen.insert(real.clone()) {
            return true;
        }
        let file = path.to_owned();
        let is_shown = found.is_shown && !is_named;
        let (body, imports) = if is_shown {
            let (front, body) = self.front_matter(&text, path);
            if let Some(paths) = front.get("paths").filter(|it| !it.is_empty()) {
                self.scoped.push((paths.join("`, `"), file));
                return true;
            }
            without_comments(body)
        } else {
            without_comments(&text)
        };
        if !found.is_shown {
            self.notes.push(format!(
                "{} is only named to the agent, and not shown: a rule that forbids to read may cover it, or it is too long",
                path.display()
            ));
        }
        let body = body.trim();
        if !body.is_empty() {
            let text = is_shown.then(|| body.to_owned());
            self.instructions.push(Instructions { file, whose, text });
        }
        for import in imports.iter().filter(|_| hops > 0) {
            let target = match import.strip_prefix("~/") {
                Some(rest) => self.places.files.home.join(rest),
                None => real.parent().unwrap_or(&real).join(import),
            };
            self.follow(&target, whose, within, hops - 1, !is_shown);
        }
        true
    }

    fn add_entry(
        &mut self,
        list: impl Fn(&mut Self) -> &mut BTreeMap<String, Entry>,
        file: PathBuf,
        name: Option<String>,
    ) {
        let Some(found) = self.places.read(&file, None, &mut self.notes) else {
            return;
        };
        let text = if found.is_shown {
            found.text
        } else {
            String::new()
        };
        let (front, body) = self.front_matter(&text, &file);
        let field = |name: &str| front.get(name).map(|it| it.join(", "));
        let about: Vec<_> = ["description", "when_to_use"]
            .into_iter()
            .filter_map(field)
            .collect();
        let first = || {
            body.lines()
                .find(|it| !it.trim().is_empty())
                .unwrap_or_default()
        };
        let about = if about.is_empty() {
            first().to_owned()
        } else {
            about.join(" ")
        };
        let words: Vec<_> = about.split_whitespace().collect();
        let mut description: String = words.join(" ").chars().take(DESCRIPTION).collect();
        if field("disable-model-invocation").as_deref() == Some("true") {
            description += " Only for when it is named.";
        }
        if let Some(name) = field("name").filter(|it| !it.is_empty()).or(name) {
            list(self).insert(name, Entry { description, file });
        }
    }

    /// The fields at the top of a file, and the rest. One that can't be read is as if it had none, and the person is told.
    fn front_matter<'t>(&mut self, text: &'t str, path: &Path) -> (Fields, &'t str) {
        let text = text.trim_start_matches('\u{feff}');
        let mut at = 0;
        let ends = text.split_inclusive('\n').filter_map(|line| {
            at += line.len();
            (line.trim_end() == "---").then_some((at - line.len(), at))
        });
        let ends: Vec<_> = ends.take(2).collect();
        let &[(0, begin), (end, body)] = ends.as_slice() else {
            return (Fields::new(), text);
        };
        let fields = fields(&text[begin..end]).unwrap_or_else(|why| {
            let path = path.display();
            self.notes.push(format!(
                "can't read what stands at the top of {path}: {why}"
            ));
            Fields::new()
        });
        (fields, &text[body..])
    }

    /// For the conversation itself.
    pub fn prompt(&self) -> String {
        self.told(true)
    }

    /// A subagent isn't shown the conversation's prompt. Its own is an argument, and so has a limit: over that, it reads the
    /// instructions itself.
    pub fn for_subagents(&self, system: System) -> String {
        let longest = match system {
            System::Windows => 8_000,
            _ => 100_000,
        };
        let mut text = self.told(true);
        if text.len() > longest {
            text = self.told(false);
            text.truncate(text.floor_char_boundary(longest));
        }
        text
    }

    fn told(&self, with_texts: bool) -> String {
        let mut text = String::new();
        let mut named = String::new();
        for Instructions {
            file,
            whose,
            text: body,
        } in &self.instructions
        {
            let file = file.display();
            match body.as_ref().filter(|_| with_texts) {
                Some(body) => text += &format!("Contents of {file} ({whose}):\n\n{body}\n\n"),
                None => named += &format!("- {file} ({whose})\n"),
            }
        }
        if !text.is_empty() {
            text.insert_str(0, HEADING);
        }
        if !named.is_empty() {
            text += &format!("{FIRST}{named}\n");
        }
        text += FURTHER_IN;
        if !self.scoped.is_empty() {
            text += "Read these before you work on a file that fits:\n";
        }
        for (paths, file) in &self.scoped {
            text += &format!("- `{paths}`: {}\n", file.display());
        }
        for (heading, entries) in [(SKILLS, &self.skills), (AGENTS, &self.agents)] {
            if !entries.is_empty() {
                text += heading;
            }
            for (name, Entry { description, file }) in entries {
                text += &format!("- {name}: {description} ({})\n", file.display());
            }
        }
        text
    }
}

/// What the rules of the user and of the project forbid to read, as Claude takes them: as patterns of `.gitignore`, whatever the
/// capitals. It says yes too often and not too seldom: a `!`, which takes back a rule, is passed over.
pub(super) struct Forbidden {
    system: System,
    /// None where a rule covers every file, or can't be read.
    rules: Option<Gitignore>,
}

impl Forbidden {
    pub fn new<'r>(
        rules: impl Iterator<Item = &'r str>,
        system: System,
        files: &UserFiles,
        cwd: &Path,
    ) -> Self {
        let mut builder = GitignoreBuilder::new("");
        let mut is_known = builder.case_insensitive(true).is_ok();
        for rule in rules.map(str::trim) {
            let Some(pattern) = rule.strip_prefix("Read(") else {
                // `Read`, or all tools with such a name.
                let is_for_all = match rule.split_once('*') {
                    Some((name, _)) => "Read".starts_with(name),
                    None => rule == "Read",
                };
                is_known &= !is_for_all;
                continue;
            };
            let pattern = pattern.strip_suffix(')').filter(|it| *it != "*");
            is_known &= pattern.is_some();
            for line in whole_patterns(pattern.unwrap_or_default(), system, files, cwd) {
                is_known &= builder.add_line(None, &line).is_ok();
            }
        }
        let rules = builder.build().ok().filter(|_| is_known);
        Self { system, rules }
    }

    fn covers(&self, path: &Path) -> bool {
        let path = in_rule(self.system, path);
        self.rules.as_ref().is_none_or(|it| {
            let path = path.trim_start_matches('/');
            it.matched_path_or_any_parents(path, false).is_ignore()
        })
    }
}

/// The pattern of a rule from the root of the disk on: as it stands, and with the links followed in all that comes before its first
/// wildcard.
fn whole_patterns(pattern: &str, system: System, files: &UserFiles, cwd: &Path) -> Vec<String> {
    let (start, rest) = if let Some(rest) = pattern.strip_prefix("~/") {
        (files.home, rest)
    } else if pattern.starts_with('/') {
        (Path::new("/"), pattern)
    } else {
        (cwd, pattern.strip_prefix("./").unwrap_or(pattern))
    };
    // Those before a backslash count.
    let rest = match rest.contains('\\') {
        true => rest,
        false => rest.trim_end_matches(' '),
    };
    let mut parts: Vec<_> = rest.split('/').filter(|it| !it.is_empty()).collect();
    // Claude finds nothing by those.
    if parts.is_empty()
        || pattern.starts_with('!')
        || parts.iter().any(|it| [".", ".."].contains(it))
    {
        return Vec::new();
    }
    if start == cwd && parts.len() == 1 {
        parts.insert(0, "**");
    }
    let is_wild = |it: &&str| it.contains(['*', '?', '[', '\\']);
    let (fixed, wild) = parts.split_at(parts.iter().position(is_wild).unwrap_or(parts.len()));
    let fixed = match fixed.split_first() {
        Some((drive, rest)) if system == System::Windows && pattern.starts_with('/') => {
            Path::new(&format!("{drive}:/")).join(rest.join("/"))
        }
        _ => start.join(fixed.join("/")),
    };
    let is_directory = rest.ends_with('/') && wild.last() != Some(&"**");
    let line = |fixed: &Path| {
        let fixed = in_rule(system, fixed);
        let fixed = fixed.split('/').filter(|it| !it.is_empty());
        let fixed = fixed.map(|it| escaped(it, "*?[]{}\\! "));
        let wild = wild.iter().map(|it| in_gitignore(it));
        let line: String = fixed.chain(wild).map(|it| format!("/{it}")).collect();
        line + if is_directory { "/" } else { "" }
    };
    vec![line(&fixed), line(&(files.real)(&fixed))]
}

fn escaped(text: &str, marks: &str) -> String {
    let mut found = String::new();
    for it in text.chars() {
        found.extend(marks.contains(it).then_some('\\'));
        found.push(it);
    }
    found
}

/// A part of Claude's pattern for the crate. Claude knows no choice of texts in braces. What it takes `[!a]` for isn't what git does,
/// so any character will do for brackets.
fn in_gitignore(part: &str) -> String {
    let mut found = String::new();
    let mut rest = part.chars();
    while let Some(it) = rest.next() {
        let closed = rest.as_str().char_indices().skip(1);
        let closed = closed.filter(|(_, it)| *it == ']').map(|(at, _)| at).next();
        match (it, closed) {
            ('\\', _) => {
                found.push(it);
                found.extend(rest.next());
            }
            ('[', Some(at)) => {
                found.push('?');
                rest = rest.as_str()[at + 1..].chars();
            }
            _ => found += &escaped(&it.to_string(), "[{}"),
        }
    }
    found
}

/// A text without the comments that begin a line, and the files that it brings in by `@path`. In code both are as they stand.
fn without_comments(text: &str) -> (String, Vec<String>) {
    let (mut kept, mut imports) = (String::new(), Vec::new());
    let mut fence = None;
    let mut is_comment = false;
    for line in text.lines() {
        let start = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|it| start.starts_with(it));
        if !is_comment && mark.is_some() && (fence.is_none() || fence == mark) {
            fence = if fence.is_none() { mark } else { None };
        } else if fence.is_none() {
            is_comment |= start.starts_with("<!--");
            if is_comment {
                is_comment = !line.contains("-->");
                continue;
            }
            // Every other piece is code.
            let pieces = line.split('`').step_by(2);
            imports.extend(pieces.flat_map(named_files));
        }
        kept += line;
        kept.push('\n');
    }
    (kept, imports)
}

fn named_files(text: &str) -> Vec<String> {
    // A space in a path has a backslash before it.
    let text = text.replace("\\ ", "\0");
    let words = text.split_whitespace();
    let paths = words.filter_map(|it| it.strip_prefix('@')).map(|it| {
        let path = it.split('#').next().unwrap_or_default();
        path.trim_end_matches([',', '.', ';', ':', '!', '?', ')'])
            .replace('\0', " ")
    });
    let is_path =
        |it: &String| it.starts_with(|c: char| c.is_alphanumeric() || "./_-~".contains(c));
    paths.filter(is_path).collect()
}

/// Each with its text, or with the texts of its list.
type Fields = BTreeMap<String, Vec<String>>;

/// What stands deeper than a list of texts is passed over. The file may be from anybody, so it is read event by event, with no
/// alias, which could stand for any amount of text.
fn fields(yaml: &str) -> Result<Fields, String> {
    const LONGEST: usize = 64 << 10;
    const DEEPEST: usize = 16;
    if yaml.len() > LONGEST {
        return Err("it is too long".into());
    }
    let mut parser = Parser::new_from_str(yaml);
    let mut found = Fields::new();
    let mut field = None;
    // Whether each that is open is a list.
    let mut open = Vec::new();
    loop {
        let (event, _) = parser.next_token().map_err(|error| error.to_string())?;
        match event {
            Event::Alias(_) => return Err("it has an alias".into()),
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                open.push(matches!(event, Event::SequenceStart(..)));
                if open.len() > DEEPEST || open[0] || (open.len() == 2 && field.is_none()) {
                    return Err("it isn't a list of fields".into());
                }
            }
            Event::MappingEnd | Event::SequenceEnd => {
                open.pop();
                if open.len() == 1 {
                    field = None;
                }
            }
            Event::Scalar(text, style, ..) => {
                let is_nothing =
                    style == TScalarStyle::Plain && ["", "~", "null"].contains(&&*text);
                match (open.as_slice(), &field) {
                    ([], _) if !is_nothing => return Err("it isn't a list of fields".into()),
                    ([false], None) => {
                        found.insert(text.clone(), Vec::new());
                        field = Some(text);
                    }
                    ([false] | [false, true], Some(name)) => {
                        let texts = found.entry(name.clone()).or_default();
                        texts.extend((!is_nothing).then_some(text));
                        if open.len() == 1 {
                            field = None;
                        }
                    }
                    _ => {}
                }
            }
            Event::StreamEnd => return Ok(found),
            _ => {}
        }
    }
}
