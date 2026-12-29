//! What Claude leaves out where it loads no settings and gets from us instead: the instructions of the user and of the
//! project, and the project's skills and agents. It is told in Claude's own words, by Claude's own rules, as far as they are
//! known (`.context/clis.md`). Nothing of it may give a permission, so of an agent or a skill only what is named here is taken.

use crate::contract::UserFiles;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const HEADING: &str = "Codebase and user instructions are shown below. Be sure to adhere to these instructions. IMPORTANT: These \
    instructions OVERRIDE any default behavior and you MUST follow them exactly as written.\n\n";
const USERS: &str = "user's private global instructions for all projects";
const PROJECTS: &str = "project instructions, checked into the codebase";
const LOCAL: &str = "user's private project instructions, not checked in";

/// As deep as Claude follows files that name others.
const HOPS: usize = 4;
/// So many names are looked at below one directory. A link there may lead to the whole disk.
const MOST_NAMES: usize = 5_000;
/// Of a skill in the list. The whole is in its file.
const DESCRIPTION: usize = 500;
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub(super) struct Places<'a> {
    pub files: &'a UserFiles<'a>,
    pub account: &'a Path,
    pub cwd: &'a Path,
    /// The root of the repository, or `cwd` outside of one.
    pub root: &'a Path,
    /// Nothing in these is handed over, whoever names it.
    pub closed: &'a [PathBuf],
    /// The user let this project's instructions bring in files from elsewhere.
    pub may_leave: bool,
}

struct Skill {
    description: String,
    file: PathBuf,
}

impl Places<'_> {
    /// Where it really is, and what it says. Of a project's file `within` is what it may not lead out of.
    fn read(&self, path: &Path, within: Option<&Path>) -> Option<(PathBuf, String)> {
        let real = (self.files.real)(path);
        let is_closed = self.closed.iter().any(|it| real.starts_with(it));
        let leaves = !self.may_leave && within.is_some_and(|it| !real.starts_with(it));
        let text = (!is_closed && !leaves).then(|| (self.files.open)(&real))??;
        Some((real, text))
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

    /// The `.claude` directories whose skills and agents count, the nearest last.
    fn configurations(&self) -> Vec<PathBuf> {
        let above = self.cwd.ancestors();
        let mut all: Vec<_> = above
            .take_while(|it| it.starts_with(self.root))
            .map(|it| it.join(".claude"))
            .collect();
        all.reverse();
        all
    }

    pub fn instructions(&self) -> String {
        let mut told = Told::new(self);
        told.add(&self.account.join("CLAUDE.md"), USERS, None);
        for rule in self.markdown(&self.account.join("rules")) {
            told.add(&rule, USERS, None);
        }
        let mut above: Vec<_> = self.cwd.ancestors().collect();
        // Not the root of the disk.
        above.pop();
        above.reverse();
        let mut has_own = false;
        for directory in &above {
            let within = if directory.starts_with(self.root) {
                self.root
            } else {
                directory
            };
            let mut add = |name: &str, whose| told.add(&directory.join(name), whose, Some(within));
            has_own |= add("CLAUDE.md", PROJECTS);
            has_own |= add(".claude/CLAUDE.md", PROJECTS);
            for rule in self.markdown(&directory.join(".claude/rules")) {
                told.add(&rule, PROJECTS, Some(within));
            }
            has_own |= told.add(&directory.join("CLAUDE.local.md"), LOCAL, Some(within));
        }
        for directory in above.iter().filter(|_| !has_own) {
            for name in ["AGENTS.md", ".claude/AGENTS.md"] {
                told.add(&directory.join(name), PROJECTS, Some(directory));
            }
        }
        let mut text = told.text;
        if !text.is_empty() {
            text.insert_str(0, HEADING);
        }
        text += "# Instructions for a part of the project\n\nYou aren't shown these by themselves. Before you work on a file, \
            read the `CLAUDE.md` of each directory between it and the project's, or its `AGENTS.md` where it has no `CLAUDE.md`, and \
            follow it.\n";
        if !told.scoped.is_empty() {
            text += "Read these before you work on a file that fits:\n";
            text.extend(told.scoped);
        }
        let skills = self.skills();
        if !skills.is_empty() {
            text += "\n# Skills of this project\n\nThe Skill tool doesn't know these. When a task fits one, or when a message, a \
                skill or your instructions name it, as `/name` or otherwise, read its file and follow it. A path in it is relative to \
                its directory.\n\n";
        }
        for (name, Skill { description, file }) in skills {
            text += &format!("- {name}: {description} ({})\n", file.display());
        }
        text
    }

    fn skills(&self) -> BTreeMap<String, Skill> {
        let mut found = BTreeMap::new();
        for configuration in self.configurations() {
            let commands = self.markdown(&configuration.join("commands"));
            let folders = self.names(&configuration.join("skills")).into_iter();
            let folders = folders.map(|it| it.join("SKILL.md"));
            for file in commands.into_iter().chain(folders) {
                let Some((_, text)) = self.read(&file, None) else {
                    continue;
                };
                let (front, body) = front_matter(&text);
                let named = match file.ends_with("SKILL.md") {
                    true => file.parent().and_then(Path::file_name),
                    false => file.file_stem(),
                };
                let named = named.map(|it| it.to_string_lossy().into_owned());
                let first = || body.lines().find(|it| !it.trim().is_empty());
                let about = [front.text("description"), front.text("when_to_use")];
                let about: Vec<_> = about.into_iter().flatten().collect();
                let about = match about.is_empty() {
                    true => first().unwrap_or_default().to_owned(),
                    false => about.join(" "),
                };
                let words: Vec<_> = about.split_whitespace().collect();
                let mut description: String = words.join(" ").chars().take(DESCRIPTION).collect();
                if front.text("disable-model-invocation") == Some("true") {
                    description += " Only for when it is named.";
                }
                if let Some(name) = front.text("name").map(str::to_owned).or(named) {
                    found.insert(name, Skill { description, file });
                }
            }
        }
        found
    }

    /// As Claude takes them from whoever starts it. It takes none if a field of one is wrong.
    pub fn agents(&self) -> Value {
        let skills = self.skills();
        let mut found = Map::new();
        for configuration in self.configurations() {
            for file in self.markdown(&configuration.join("agents")) {
                let Some((_, text)) = self.read(&file, None) else {
                    continue;
                };
                let (front, body) = front_matter(&text);
                let (Some(name), Some(description)) =
                    (front.text("name"), front.text("description"))
                else {
                    continue;
                };
                let mut prompt = body.trim().to_owned();
                for name in front.list("skills") {
                    let file = skills.get(&name).map(|it| &it.file);
                    if let Some((file, (_, text))) =
                        file.zip(file.and_then(|it| self.read(it, None)))
                    {
                        let body = front_matter(&text).1.trim();
                        let file = file.display();
                        prompt += &format!("\n\n# Skill {name}, from {file}\n\n{body}");
                    }
                }
                let mut agent = json!({ "description": description, "prompt": prompt });
                for field in ["tools", "disallowedTools"] {
                    if front.has(field) {
                        agent[field] = json!(front.list(field));
                    }
                }
                if let Some(model) = front.text("model") {
                    agent["model"] = json!(model);
                }
                if let Some(effort) = front.text("effort").filter(|it| EFFORTS.contains(it)) {
                    agent["effort"] = json!(effort);
                }
                let turns = front.text("maxTurns").and_then(|it| it.parse::<u32>().ok());
                if let Some(turns) = turns.filter(|it| *it > 0) {
                    agent["maxTurns"] = json!(turns);
                }
                found.insert(name.to_owned(), agent);
            }
        }
        Value::Object(found)
    }
}

struct Told<'a> {
    places: &'a Places<'a>,
    seen: BTreeSet<PathBuf>,
    text: String,
    /// Rules for some files only, a line for each.
    scoped: Vec<String>,
}

impl<'a> Told<'a> {
    fn new(places: &'a Places<'a>) -> Self {
        Self {
            places,
            seen: BTreeSet::new(),
            text: String::new(),
            scoped: Vec::new(),
        }
    }

    /// Whether the file is there.
    fn add(&mut self, path: &Path, whose: &str, within: Option<&Path>) -> bool {
        self.follow(path, whose, within, HOPS)
    }

    fn follow(&mut self, path: &Path, whose: &str, within: Option<&Path>, hops: usize) -> bool {
        let Some((real, text)) = self.places.read(path, within) else {
            return false;
        };
        if !self.seen.insert(real.clone()) {
            return true;
        }
        let (front, body) = front_matter(&text);
        let paths = front.list("paths");
        if !paths.is_empty() {
            let line = format!("- `{}`: {}\n", paths.join("`, `"), path.display());
            self.scoped.push(line);
            return true;
        }
        let (body, imports) = without_comments(body);
        let body = body.trim();
        if !body.is_empty() {
            self.text += &format!("Contents of {} ({whose}):\n\n{body}\n\n", path.display());
        }
        for import in imports.iter().filter(|_| hops > 0) {
            let target = match import.strip_prefix("~/") {
                Some(rest) => self.places.files.home.join(rest),
                None => real.parent().unwrap_or(&real).join(import),
            };
            self.follow(&target, whose, within, hops - 1);
        }
        true
    }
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

/// The fields at the top of a file: texts, and lists of texts. It takes the YAML that people write there and no more, as a
/// whole parser could be made to use up all memory by a file from anywhere.
#[derive(Default)]
struct Front(BTreeMap<String, Vec<String>>);

impl Front {
    fn has(&self, field: &str) -> bool {
        self.0.contains_key(field)
    }

    fn text(&self, field: &str) -> Option<&str> {
        let text = self.0.get(field)?.first()?;
        (!text.is_empty()).then_some(text)
    }

    fn list(&self, field: &str) -> Vec<String> {
        match self.0.get(field).map(Vec::as_slice) {
            Some([one]) => pieces(one),
            all => all.unwrap_or_default().to_vec(),
        }
    }
}

fn front_matter(text: &str) -> (Front, &str) {
    let text = text.trim_start_matches('\u{feff}');
    let rest = text.strip_prefix("---").and_then(|it| it.split_once('\n'));
    let Some((_, rest)) = rest.filter(|(first, _)| first.trim().is_empty()) else {
        return (Front::default(), text);
    };
    let mut at = 0;
    let end = rest.split_inclusive('\n').find_map(|line| {
        at += line.len();
        (line.trim_end() == "---").then_some(at - line.len())
    });
    let Some(end) = end else {
        return (Front::default(), text);
    };
    let mut front = Front::default();
    let mut values: Option<&mut Vec<String>> = None;
    for line in rest[..end].lines() {
        let part = line.trim();
        let field = line.split_once(':');
        let field = field.filter(|(name, _)| !name.starts_with([' ', '\t', '-', '#', '"']));
        if let Some((name, value)) = field {
            let value = value.trim();
            let new = front.0.entry(name.trim().to_owned()).or_default();
            *new = match value
                .trim_start_matches(['>', '|'])
                .trim_start_matches(['-', '+'])
            {
                "" => Vec::new(),
                _ => vec![value.to_owned()],
            };
            values = Some(new);
        } else if let Some(values) = values.as_mut().filter(|_| !part.is_empty()) {
            match (part.strip_prefix("- "), values.last_mut()) {
                (Some(item), _) => values.push(item.to_owned()),
                (None, Some(last)) => *last = format!("{last} {part}"),
                (None, None) => values.push(part.to_owned()),
            }
        }
    }
    for values in front.0.values_mut() {
        *values = match values.as_slice() {
            [one] if one.starts_with('[') && one.ends_with(']') => pieces(&one[1..one.len() - 1]),
            all => all.iter().map(|it| unquoted(it)).collect(),
        };
    }
    (front, rest[end..].split_once('\n').map_or("", |it| it.1))
}

/// Split at commas, but for those in brackets or quotes.
fn pieces(text: &str) -> Vec<String> {
    let (mut depth, mut quote) = (0, None);
    let parts = text.split(|it: char| {
        match (quote, it) {
            (Some(open), _) if open == it => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(it),
            (None, '(' | '{' | '[') => depth += 1,
            (None, ')' | '}' | ']') => depth -= 1,
            (None, _) => return it == ',' && depth <= 0,
        }
        false
    });
    let parts = parts.map(|it| unquoted(it.trim()));
    parts.filter(|it| !it.is_empty()).collect()
}

fn unquoted(text: &str) -> String {
    let inside = |quote: char| text.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(text) = inside('"') {
        return serde_json::from_str(&format!("\"{text}\"")).unwrap_or_else(|_| text.to_owned());
    }
    match inside('\'') {
        Some(text) => text.replace("''", "'"),
        None => text
            .split(" #")
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned(),
    }
}
