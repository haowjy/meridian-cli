//! Finds what is wrong in the documents that agents write: links that lead nowhere, Mermaid diagrams that don't parse, and folders whose
//! guides are incomplete. Every file is found in one walk and read once, whichever of the three is asked for.

mod markdown;
mod mermaid;

use ignore::gitignore::Gitignore;
use markdown::{Page, PageLink};
use meridian::files;
use meridian_engine::plain_path;
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// Links and wikilinks that lead nowhere, and conflict markers and flags that were left in a page.
    Links,
    Mermaid,
    /// `AGENTS.md` and `.context/CONTEXT.md`.
    Guides,
}

impl Check {
    pub const ALL: [Self; 3] = [Self::Links, Self::Mermaid, Self::Guides];

    pub fn name(self) -> &'static str {
        match self {
            Self::Links => "links",
            Self::Mermaid => "mermaid",
            Self::Guides => "guides",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Serialize)]
pub struct Finding {
    pub check: Check,
    pub severity: Severity,
    /// Below the path as it was given, so that whoever gave that can open it.
    pub file: PathBuf,
    /// `None` for what is about the whole file or folder.
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub files: usize,
    pub links: usize,
    pub diagrams: usize,
    pub guides: usize,
}

/// What programs make and keep for themselves.
const SKIPPED: &[&str] = &[
    ".git",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".venv",
    "__pycache__",
    "build",
    "dist",
    "node_modules",
    "site-packages",
    "venv",
];
const GUIDE: &str = "AGENTS.md";
const CONTEXT: &str = ".context";
const CONTEXT_GUIDE: &str = "CONTEXT.md";

/// All of these files, and all that is below these directories.
pub fn run(paths: &[PathBuf], checks: &[Check]) -> io::Result<Report> {
    let mut run = Run {
        checks,
        files: BTreeMap::new(),
        report: Report::default(),
    };
    for path in paths {
        let real = path.canonicalize();
        let real = real.map_err(|why| named(path, &why))?;
        let real = plain_path(&real);
        if real.is_dir() {
            run.walk(real, path)?;
        } else {
            run.add(real, path.clone(), |_| true);
        }
    }
    for (path, file) in std::mem::take(&mut run.files) {
        run.read(&path, &file);
    }
    let mut report = run.report;
    report
        .findings
        .sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    Ok(report)
}

fn named(path: &Path, why: &io::Error) -> io::Error {
    let hint = (why.kind() == io::ErrorKind::NotFound)
        .then(|| context_variable(path))
        .flatten()
        .map_or(String::new(), |var| {
            format!(" (if this is a context name, pass \"${var}\")")
        });
    io::Error::new(why.kind(), format!("{}: {why}{hint}", path.display()))
}

fn context_variable(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let mut parts = path.components();
    let (Some(Component::Normal(_)), None) = (parts.next(), parts.next()) else {
        return None;
    };
    if raw.contains(std::path::is_separator) {
        return None;
    }
    let upper = |it: char| match it.is_ascii_alphanumeric() {
        true => it.to_ascii_uppercase(),
        false => '_',
    };
    let name: String = raw.chars().map(upper).collect();
    let name = name.trim_matches('_');
    (!name.is_empty()).then(|| format!("MERIDIAN_CONTEXT_{name}_DIR"))
}

struct Run<'a> {
    checks: &'a [Check],
    /// By their real paths: two of the paths given may hold the same one.
    files: BTreeMap<PathBuf, FoundFile>,
    report: Report,
}

struct FoundFile {
    shown: PathBuf,
    checks: Vec<Check>,
}

impl Run<'_> {
    fn walk(&mut self, root: PathBuf, shown: &Path) -> io::Result<()> {
        let links = ignored(&root.join(".kgignore"))?;
        // `./page.md` is `page.md`.
        let shown: PathBuf = match shown == Path::new(".") {
            true => PathBuf::new(),
            false => shown.to_owned(),
        };
        let mut left = vec![(root, shown)];
        while let Some((directory, shown)) = left.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(why) => {
                    self.cannot_read(self.checks[0], &shown, &why);
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(why) => {
                        self.cannot_read(self.checks[0], &shown, &why);
                        continue;
                    }
                };
                let (path, name) = (entry.path(), entry.file_name());
                let shown = shown.join(&name);
                let kind = entry.file_type();
                if kind.as_ref().is_ok_and(fs::FileType::is_dir) {
                    if !SKIPPED.iter().any(|it| name == *it) {
                        left.push((path, shown));
                    }
                    continue;
                }
                // A link to a directory isn't followed, as it could lead back here.
                if kind.is_ok_and(|it| it.is_symlink()) && path.is_dir() {
                    continue;
                }
                self.add(path.clone(), shown, |check| match check {
                    Check::Links => is_page(&path) && !is_ignored(links.as_ref(), &path),
                    Check::Mermaid | Check::Guides => true,
                });
            }
        }
        Ok(())
    }

    /// For those of the checks that are about such a file and that `wants` it.
    fn add(&mut self, path: PathBuf, shown: PathBuf, wants: impl Fn(Check) -> bool) {
        let concerns = |check: Check| match check {
            Check::Links => true,
            Check::Mermaid => is_page(&path) || is_diagram(&path),
            Check::Guides => is_guide(&path),
        };
        let checks = self.checks.iter().copied();
        let checks: Vec<_> = checks.filter(|it| concerns(*it) && wants(*it)).collect();
        if checks.is_empty() {
            return;
        }
        let file = self.files.entry(path).or_insert(FoundFile {
            shown,
            checks: Vec::new(),
        });
        // One that is ignored below one of the paths may not be below another.
        file.checks.extend(checks);
    }

    fn read(&mut self, path: &Path, file: &FoundFile) {
        let shown = &file.shown;
        let wants = |check| file.checks.contains(&check);
        let mut text = Vec::new();
        let read = files::open(path).and_then(|mut it| it.read_to_end(&mut text));
        if let Err(why) = read {
            return self.cannot_read(file.checks[0], shown, &why);
        }
        let text = String::from_utf8_lossy(&text);
        self.report.files += 1;
        if is_diagram(path) && wants(Check::Mermaid) {
            self.check_diagram(&text, shown, 0);
            return;
        }
        let page = Page::read(&text);
        if wants(Check::Guides) {
            self.report.guides += 1;
            if path.ends_with(CONTEXT_GUIDE)
                && !path
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|it| it.join(GUIDE).is_file())
            {
                let message = format!("there is no {GUIDE} beside {CONTEXT}/");
                self.find(Check::Guides, Severity::Warning, shown, None, message);
            }
        }
        if wants(Check::Links) {
            self.report.links += page.links.len();
            self.look_for_leftovers(&text, &page, shown);
        }
        for link in &page.links {
            let (check, severity) = match wants(Check::Guides) && !link.is_wiki {
                true => (Check::Guides, Severity::Error),
                false => (Check::Links, Severity::Warning),
            };
            if wants(check) && !leads_somewhere(link, path) {
                let message = match (&*link.target, link.is_wiki) {
                    (_, true) => format!(
                        "Wikilinks aren't supported; use a Markdown link: [[{}]]",
                        link.target
                    ),
                    ("", false) => "A link without a target".to_owned(),
                    (target, false) => format!("Broken link: {target}"),
                };
                self.find(check, severity, shown, Some(link.line), message);
            }
        }
        if wants(Check::Mermaid) {
            for block in page.blocks.iter().filter(|it| it.is_mermaid) {
                self.check_diagram(&block.text, shown, block.lines.start);
            }
        }
    }

    /// `before`: how many lines of the file are above its first one.
    fn check_diagram(&mut self, text: &str, shown: &Path, before: usize) {
        self.report.diagrams += 1;
        if let Some(message) = mermaid::check(text) {
            self.find(
                Check::Mermaid,
                Severity::Error,
                shown,
                Some(before.max(1)),
                message,
            );
        }
    }

    fn look_for_leftovers(&mut self, text: &str, page: &Page, shown: &Path) {
        let mut in_conflict = false;
        let mut blocks = page.blocks.iter().map(|it| &it.lines).peekable();
        for (line, text) in (1..).zip(text.lines()) {
            while blocks.next_if(|it| it.end <= line).is_some() {}
            if blocks.peek().is_some_and(|it| it.contains(&line)) {
                continue;
            }
            let quoted = text.trim_start().strip_prefix('>');
            if quoted.is_some_and(|it| it.trim_start().starts_with("[!FLAG]")) {
                let message = "A flag is still open".to_owned();
                self.find(Check::Links, Severity::Warning, shown, Some(line), message);
            }
            let (begins, ends) = (text.starts_with("<<<<<<<"), text.starts_with(">>>>>>>"));
            if begins || ends || (in_conflict && text.starts_with("=======")) {
                let message = "Git conflict marker".to_owned();
                self.find(Check::Links, Severity::Error, shown, Some(line), message);
            }
            in_conflict = begins || (in_conflict && !ends);
        }
    }

    /// `check` hasn't looked there, so it can't say that nothing is wrong.
    fn cannot_read(&mut self, check: Check, shown: &Path, why: &io::Error) {
        let message = format!("can't be read: {why}");
        self.find(check, Severity::Error, shown, None, message);
    }

    fn find(
        &mut self,
        check: Check,
        severity: Severity,
        file: &Path,
        line: Option<usize>,
        message: String,
    ) {
        self.report.findings.push(Finding {
            check,
            severity,
            file: file.to_owned(),
            line,
            message,
        });
    }
}

fn has_extension(path: &Path, wanted: &[&str]) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    extension.is_some_and(|it| wanted.iter().any(|wanted| it.eq_ignore_ascii_case(wanted)))
}

fn is_page(path: &Path) -> bool {
    has_extension(path, &["md"])
}

fn is_diagram(path: &Path) -> bool {
    has_extension(path, &["mmd", "mermaid"])
}

fn is_guide(path: &Path) -> bool {
    let folder = path.parent().and_then(Path::file_name);
    path.ends_with(GUIDE) || (path.ends_with(CONTEXT_GUIDE) && folder == Some(CONTEXT.as_ref()))
}

/// What a file of patterns, as in `.gitignore`, leaves out.
fn ignored(path: &Path) -> io::Result<Option<Gitignore>> {
    if !path.exists() {
        return Ok(None);
    }
    match Gitignore::new(path) {
        (patterns, None) => Ok(Some(patterns)),
        (_, Some(why)) => Err(io::Error::other(why)),
    }
}

fn is_ignored(patterns: Option<&Gitignore>, path: &Path) -> bool {
    patterns.is_some_and(|it| it.matched_path_or_any_parents(path, false).is_ignore())
}

/// Nothing is asked on the network, so what is there counts as found.
fn leads_somewhere(link: &PageLink, page: &Path) -> bool {
    if link.is_wiki {
        return false;
    }
    const ELSEWHERE: &[&str] = &[
        "#",
        "//",
        "mailto:",
        "tel:",
        "data:",
        "blob:",
        "javascript:",
    ];
    let target = &link.target;
    let is_url = target.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty() && scheme.chars().all(|it| it.is_ascii_alphanumeric())
    });
    if is_url || ELSEWHERE.iter().any(|it| target.starts_with(it)) {
        return true;
    }
    let path = target.split('#').next().unwrap_or_default();
    if path.is_empty() {
        return false;
    }
    let mut full = page.parent().unwrap_or(page).to_owned();
    // By the names alone, as a browser does, also where a folder on the way is a link or isn't there.
    for part in Path::new(&decoded(path)).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    full.exists()
}

/// `a%20b` is `a b`.
fn decoded(path: &str) -> String {
    let mut parts = path.split('%');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let digits = part.get(..2);
        let digits = digits.filter(|it| it.bytes().all(|it| it.is_ascii_hexdigit()));
        match digits.and_then(|it| u8::from_str_radix(it, 16).ok()) {
            Some(byte) => {
                bytes.push(byte);
                bytes.extend(&part.as_bytes()[2..]);
            }
            None => {
                bytes.push(b'%');
                bytes.extend(part.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
