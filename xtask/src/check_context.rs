//! Checks the pages that guide work on the Rust crates: conflict markers, links and headings
//! everywhere, and in the guides (`AGENTS.md`, `.context/`) paths and Rust names in backticks that the
//! branch removed.

use crate::repo::{basename, dirname, git, git_files, join, read};
use crate::rust_symbols::{Kind, fields_in, is_word, symbols_in, tokenize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub fn run(root: &Path, base: Option<&str>) -> crate::Outcome {
    let Report { problems, skipped } = check_context(root, base)?;
    for problem in &problems {
        eprintln!("check-context: {problem}");
    }
    if let Some(skipped) = skipped {
        println!("check-context: {skipped}");
    }
    if problems.is_empty() {
        println!("check-context: OK");
    }
    Ok(problems.is_empty())
}

fn is_page(file: &str) -> bool {
    let areas = [".context/", "crates/", "specs/", "xtask/"];
    let is_ours = file == "AGENTS.md" || areas.iter().any(|it| file.starts_with(it));
    is_ours && file.ends_with(".md")
}

fn is_guide(page: &str) -> bool {
    page.split('/').any(|it| it == ".context") || basename(page) == "AGENTS.md"
}

/// The code that the guides describe. The checks' own tests name Rust code that doesn't exist.
fn is_crate_code(file: &str) -> bool {
    file.starts_with("crates/") && file.ends_with(".rs")
}

fn is_other_code(file: &str) -> bool {
    let extension = file.rsplit_once('.').map_or("", |(_, extension)| extension);
    let known = matches!(
        extension,
        "py" | "qnt"
            | "js"
            | "cjs"
            | "mjs"
            | "ts"
            | "cts"
            | "mts"
            | "toml"
            | "yml"
            | "yaml"
            | "sh"
            | "json"
            | "rs"
    );
    known && !is_crate_code(file)
}

/// Blanks a range, leaving every line, and every byte after it, where it was.
fn blank(text: &str, ranges: impl IntoIterator<Item = (usize, usize)>) -> String {
    let mut out = String::with_capacity(text.len());
    for (start, end) in ranges {
        out.push_str(&text[out.len()..start]);
        out.extend(
            text[start..end]
                .bytes()
                .map(|it| if it == b'\n' { '\n' } else { ' ' }),
        );
    }
    out.push_str(&text[out.len()..]);
    out
}

fn strip_spaces(text: &str, most: usize) -> &str {
    let spaces = text.bytes().take(most).take_while(|it| *it == b' ').count();
    &text[spaces..]
}

/// A line's fence, and what follows it.
fn fence_in(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start_matches(|it: char| it.is_whitespace() || it == '>');
    let mark = line.chars().next().filter(|it| matches!(it, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let fence = &line[..line.len() - rest.len()];
    (fence.len() >= 3).then_some((fence, rest))
}

/// The page without fenced code and comments, each line where it was.
fn prose(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut open: Option<&str> = None;
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let fence = fence_in(line);
        match (open, fence) {
            (None, Some((fence, info))) if !(fence.starts_with('`') && info.contains('`')) => {
                open = Some(fence);
            }
            (None, _) => {
                lines.push(line);
                continue;
            }
            (Some(opened), Some((fence, rest)))
                if fence.starts_with(opened) && rest.trim().is_empty() =>
            {
                open = None;
            }
            _ => {}
        }
        lines.push("");
    }
    let text = lines.join("\n");

    let mut comments = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find("<!--").map(|it| at + it) {
        let Some(length) = text[start + 4..].find("-->") else {
            break;
        };
        at = start + 4 + length + 3;
        comments.push((start, at));
    }
    blank(&text, comments)
}

/// Each `` `code` `` on one line, as where it starts, where it ends and what it holds.
fn code_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut at = 0;
    let run_at = |at: usize| text[at..].bytes().take_while(|it| *it == b'`').count();
    while let Some(start) = text[at..].find('`').map(|it| at + it) {
        let ticks = run_at(start);
        let inside = start + ticks;
        at = inside;
        if text[..start].ends_with('\\') {
            continue;
        }
        let line_end = text[inside..]
            .find('\n')
            .map_or(text.len(), |it| inside + it);
        let mut close = inside;
        while let Some(found) = text[close..line_end].find('`').map(|it| close + it) {
            let length = run_at(found);
            close = found + length;
            if length == ticks {
                spans.push((start, close, &text[inside..found]));
                at = close;
                break;
            }
        }
    }
    spans
}

/// A link's href, at `(` or a definition's `:`, in `<...>`; `rest` says whether what follows it fits.
fn in_angles<T>(text: &str, rest: impl Fn(usize) -> Option<T>) -> Option<(&str, T)> {
    let line = text.split('\n').next()?.strip_prefix('<')?;
    let mut ends = line.match_indices('>').map(|(end, _)| end);
    ends.find_map(|end| Some((&line[..end], rest(end + 2)?)))
}

fn skip_space(text: &str, at: usize) -> usize {
    text.len() - text[at..].trim_start().len()
}

/// The end of a link after its href: maybe a title, then `)`.
fn link_end(text: &str, at: usize) -> Option<usize> {
    let mut end = skip_space(text, at);
    if end > at
        && let Some(quote) = text[end..]
            .chars()
            .next()
            .filter(|it| matches!(it, '"' | '\''))
    {
        let mut cursor = end + 1;
        let mut closed = None;
        while let Some(ch) = text[cursor..].chars().next() {
            if ch == '\\' {
                cursor += 1;
                if let Some(escaped) = text[cursor..].chars().next() {
                    cursor += escaped.len_utf8();
                }
                continue;
            }
            if ch == quote {
                closed = Some(cursor);
                break;
            }
            cursor += ch.len_utf8();
        }
        end = skip_space(text, closed? + 1);
    }
    text[end..].starts_with(')').then_some(end + 1)
}

/// The `[text](href)` that starts at `start`: its text, its href and where it ends.
fn link_at(text: &str, start: usize) -> Option<(&str, &str, usize)> {
    if text[..start].ends_with('\\') {
        return None;
    }
    let label_end = start + text[start..].find(']')?;
    let label = &text[start + 1..label_end];
    if !text[label_end + 1..].starts_with('(') {
        return None;
    }
    let href_at = skip_space(text, label_end + 2);
    let href = &text[href_at..];
    if let Some((href, end)) = in_angles(href, |at| link_end(text, href_at + at)) {
        return Some((label, href, end));
    }
    let stops = |it: char| it.is_whitespace() || matches!(it, '(' | ')');
    let mut length = 0;
    loop {
        let plain = href[length..].find(stops).unwrap_or(href.len() - length);
        length += plain;
        // Parentheses are part of an href in pairs.
        let Some(inner) = href[length..].strip_prefix('(') else {
            break;
        };
        match inner.find(stops) {
            Some(end) if inner[end..].starts_with(')') => length += end + 2,
            _ => break,
        }
    }
    let end = link_end(text, href_at + length)?;
    (length > 0).then_some((label, &href[..length], end))
}

fn links(text: &str) -> Vec<(usize, &str, &str, usize)> {
    let mut links = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find('[').map(|it| at + it) {
        at = start + 1;
        if let Some((label, href, end)) = link_at(text, start) {
            links.push((start, label, href, end));
            at = end;
        }
    }
    links
}

/// Each `[name]: href` line, as where it starts, where it ends and its href.
fn definitions(text: &str) -> Vec<(usize, usize, &str)> {
    let mut found: Vec<(usize, usize, &str)> = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let line_start = start;
        start += line.len();
        if found.last().is_some_and(|(_, end, _)| *end > line_start) {
            continue;
        }
        let label = strip_spaces(line, 3).strip_prefix('[');
        let Some((label, after)) = label.and_then(|it| it.split_once(']')) else {
            continue;
        };
        if label.is_empty() || label.contains('\n') || !after.starts_with(':') {
            continue;
        }
        let href_at = skip_space(text, line_start + line.len() - after.len() + 1);
        let rest = &text[href_at..];
        let (href, length) = in_angles(rest, Some).unwrap_or_else(|| {
            let length = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..length], length)
        });
        if length > 0 {
            found.push((line_start, href_at + length, href));
        }
    }
    found
}

/// Where each link of a page is, and where it leads.
fn links_in(text: &str) -> Vec<(usize, String)> {
    let body = blank(
        text,
        code_spans(text)
            .iter()
            .map(|(start, end, _)| (*start, *end)),
    );
    let definitions = definitions(&body);
    let inline = blank(
        &body,
        definitions.iter().map(|(start, end, _)| (*start, *end)),
    );
    let mut found: Vec<(usize, String)> = Vec::new();
    found.extend(
        definitions
            .iter()
            .map(|(at, _, href)| (*at, (*href).to_owned())),
    );
    found.extend(
        links(&inline)
            .iter()
            .map(|(at, _, href, _)| (*at, (*href).to_owned())),
    );
    found
}

/// Decodes `%20` and the like, or `None` where that gives no text.
fn percent_decode(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let digits = part
            .get(..2)
            .filter(|it| it.bytes().all(|it| it.is_ascii_hexdigit()))?;
        bytes.push(u8::from_str_radix(digits, 16).ok()?);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

fn leads_elsewhere(href: &str) -> bool {
    let has_scheme = href.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|it: char| it.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|it| it.is_ascii_alphanumeric() || "+.-".contains(it))
    });
    has_scheme || href.starts_with("//")
}

/// The file and heading a link leads to in this repository, or `None` for a link that can't be read.
fn local_target(page: &str, href: &str) -> Option<(String, String)> {
    let mut parts = href.split('#');
    let name = percent_decode(parts.next()?)?;
    let fragment = percent_decode(parts.next().unwrap_or_default())?;
    let target = name.split('?').next()?;
    let file = match target.strip_prefix('/') {
        Some(from_root) => join(".", from_root),
        None if target.is_empty() => page.to_owned(),
        None => join(dirname(page), target),
    };
    Some((file, fragment))
}

/// The text of a heading at the start of `lines`, and how many lines it takes.
fn heading_at<'a>(lines: &[&'a str]) -> Option<(&'a str, usize)> {
    let line = lines[0];
    let marked = strip_spaces(line, 3);
    let text = marked.trim_start_matches('#');
    if (1..=6).contains(&(marked.len() - text.len())) && text.starts_with(' ') && text.len() > 1 {
        return Some((text, 1));
    }
    let underline = strip_spaces(lines.get(1)?, 3).trim_end_matches(' ');
    let is_underline = !underline.is_empty()
        && (underline.bytes().all(|it| it == b'=') || underline.bytes().all(|it| it == b'-'));
    let is_text = !line.is_empty() && !line.starts_with(|it: char| it.is_whitespace() || it == '#');
    (is_underline && is_text).then_some((line, 2))
}

/// The anchor GitHub makes of a heading, before it numbers those that are the same.
fn slug(heading: &str) -> String {
    let mut text = String::new();
    let mut at = 0;
    for (start, label, _, end) in links(heading) {
        text.push_str(&heading[at..start]);
        text.push_str(label);
        at = end;
    }
    text.push_str(&heading[at..]);

    let mut plain = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find('<') {
        let tag = rest[start + 1..].find('>').filter(|length| *length > 0);
        let kept = if tag.is_some() { start } else { start + 1 };
        plain.push_str(&rest[..kept]);
        rest = &rest[start + 1 + tag.map_or(0, |length| length + 1)..];
    }
    plain.push_str(rest);

    let mut plain = plain.trim_end_matches(' ');
    let unclosed = plain.trim_end_matches('#');
    if unclosed.ends_with(' ') {
        plain = unclosed;
    }
    let lower = plain.trim().to_lowercase();
    let kept = lower.chars().filter_map(|it| match it {
        _ if it.is_whitespace() => Some('-'),
        '_' | '-' => Some(it),
        _ => it.is_alphanumeric().then_some(it),
    });
    kept.collect()
}

/// The `id` or `name` of each tag; the last, where a tag has several.
fn tag_ids(text: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find('<').map(|it| at + it + 1) {
        at = start;
        if !text[start..].starts_with(|it: char| it.is_ascii_alphabetic()) {
            continue;
        }
        let name = text[start..]
            .find(|it: char| !(it.is_ascii_alphanumeric() || it == '-'))
            .unwrap_or(text.len() - start);
        if text[start + name..].starts_with(is_word) {
            continue;
        }
        let Some(tag_end) = text[start + name..].find('>').map(|it| start + name + it) else {
            continue;
        };
        let attributes = &text[start + name..tag_end];
        let mut ids_here = attributes.char_indices().filter_map(|(i, _)| {
            if !attributes[..i].ends_with(char::is_whitespace) {
                return None;
            }
            let is = |word: &str| {
                let found = attributes.get(i..i + word.len());
                found
                    .is_some_and(|it| it.eq_ignore_ascii_case(word))
                    .then_some(i + word.len())
            };
            let value_at = is("id=").or_else(|| is("name="))?;
            let quote = attributes[value_at..]
                .chars()
                .next()
                .filter(|it| matches!(it, '"' | '\''))?;
            let rest = &attributes[value_at + 1..];
            let length = rest.find(quote).filter(|length| *length > 0)?;
            Some(&rest[..length])
        });
        if let Some(id) = ids_here.next_back() {
            ids.push(id);
            at = tag_end + 1;
        }
    }
    ids
}

/// The anchors GitHub gives a page's headings, and those it sets itself.
fn anchors_in(text: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let lines: Vec<&str> = text.split('\n').collect();
    let mut at = 0;
    while at < lines.len() {
        let Some((heading, length)) = heading_at(&lines[at..]) else {
            at += 1;
            continue;
        };
        at += length;
        let base = slug(heading);
        let mut id = base.clone();
        let mut same = 0;
        while !ids.insert(id) {
            same += 1;
            id = format!("{base}-{same}");
        }
    }
    ids.extend(tag_ids(text).into_iter().map(str::to_owned));
    ids
}

/// The files and directories of a revision.
struct Snapshot(HashSet<String>);

impl Snapshot {
    fn new(files: &[String]) -> Snapshot {
        let mut present: HashSet<String> = files.iter().cloned().collect();
        for file in files {
            let mut directory = dirname(file);
            while present.insert(directory.to_owned()) {
                directory = dirname(directory);
            }
        }
        Snapshot(present)
    }

    fn has(&self, name: &str) -> bool {
        self.0.contains(name.strip_suffix('/').unwrap_or(name))
    }

    /// What a path in backticks means on this page.
    fn resolve(&self, page: &str, value: &str) -> Option<String> {
        if value.starts_with(['/', '~']) {
            return None;
        }
        let here = dirname(page);
        let mut krate = here;
        while krate != "." && !self.has(&join(krate, "Cargo.toml")) {
            krate = dirname(krate);
        }
        // A crate's guide names its modules' files from `src/`.
        let bases = [here, krate, &join(krate, "src"), "."];
        let mut paths = bases.iter().map(|base| join(base, value));
        paths.find(|path| self.has(path))
    }
}

/// Whether a name can't be an ordinary word: `snake_case`, `Capital` or `camelCase`.
fn is_distinctive(name: &str) -> bool {
    let is_lower = name.starts_with(|it: char| it.is_ascii_lowercase());
    let after_capitals = name.trim_start_matches(|it: char| it.is_ascii_uppercase());
    if is_lower {
        name[..name.len() - 1].contains('_') || name.contains(|it: char| it.is_ascii_uppercase())
    } else {
        after_capitals.len() < name.len()
            && after_capitals.starts_with(|it: char| it.is_ascii_lowercase())
    }
}

/// The names in a code span that Rust code should have: each part of `Type::member` and the pair
/// itself, and otherwise only one that can't be an ordinary word.
fn rust_names(value: &str) -> Vec<String> {
    let path = value.strip_suffix("()").unwrap_or(value);
    let parts: Vec<&str> = path.split("::").collect();
    let is_name = |it: &&str| {
        !it.is_empty() && it.chars().all(is_word) && !it.starts_with(|it: char| it.is_ascii_digit())
    };
    if !parts.iter().all(is_name) {
        return Vec::new();
    }
    let mut names: Vec<String> = parts.iter().map(|it| (*it).to_owned()).collect();
    if let [.., owner, member] = parts[..] {
        names.push(format!("{owner}::{member}"));
    } else if path.len() == value.len() && !is_distinctive(value) {
        return Vec::new();
    }
    names
}

/// Every word that could be a name.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|it| !is_word(it))
        .map(|it| it.trim_start_matches(|it: char| it.is_ascii_digit()))
        .filter(|it| !it.is_empty())
}

/// Adds what Rust source defines and mentions, comments aside. A name on the wire is only in a string.
fn add_rust_names(file: &str, source: &str, names: &mut HashSet<String>) -> Result<(), String> {
    let tokens = tokenize(source).map_err(|error| format!("{file}: {error}"))?;
    for token in &tokens {
        match token.kind {
            Kind::Ident => _ = names.insert(token.name().to_owned()),
            Kind::String => names.extend(words(token.text).map(str::to_owned)),
            _ => {}
        }
    }
    names.extend(symbols_in(&tokens).into_iter().map(|it| it.name));
    names.extend(fields_in(&tokens));
    Ok(())
}

struct Report {
    problems: Vec<String>,
    /// Why removed names weren't looked for.
    skipped: Option<&'static str>,
}

/// What a guide has in backticks.
struct Mention {
    page: String,
    line: usize,
    value: String,
}

fn line_at(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn check_context(root: &Path, base: Option<&str>) -> Result<Report, String> {
    let listed = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    let mut files = git_files(root, &listed)?;
    files.retain(|file| root.join(file).exists());
    let now = Snapshot::new(&files);
    let mut problems = Vec::new();
    let mut mentions = Vec::new();
    let mut anchors: HashMap<String, HashSet<String>> = HashMap::new();

    for page in files.iter().filter(|it| is_page(it)) {
        let text = prose(&read(root, page)?);
        for (index, line) in text.split('\n').enumerate() {
            if line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> ") {
                problems.push(format!("{page}:{}: merge conflict marker", index + 1));
            }
        }
        for (at, href) in links_in(&text) {
            if leads_elsewhere(&href) {
                continue;
            }
            let problem = match local_target(page, &href) {
                None => "invalid link",
                Some((file, _)) if !now.has(&file) => "broken link",
                Some((file, fragment)) if !fragment.is_empty() && file.ends_with(".md") => {
                    if !anchors.contains_key(&file) {
                        let found = anchors_in(&prose(&read(root, &file)?));
                        anchors.insert(file.clone(), found);
                    }
                    if anchors[&file].contains(&fragment) {
                        continue;
                    }
                    "missing heading"
                }
                Some(_) => continue,
            };
            problems.push(format!("{page}:{}: {problem}: {href}", line_at(&text, at)));
        }
        if is_guide(page) {
            mentions.extend(code_spans(&text).into_iter().map(|(at, _, value)| Mention {
                page: page.clone(),
                line: line_at(&text, at),
                value: value.trim().to_owned(),
            }));
        }
    }

    let from = match (
        git(root, &["merge-base", "HEAD", base.unwrap_or("origin/main")]),
        base,
    ) {
        (Ok(from), _) => from.trim().to_owned(),
        (Err(error), Some(base)) => {
            return Err(format!("no merge base with {base}: {error}")
                .trim_end()
                .to_owned());
        }
        (Err(_), None) => {
            let skipped = Some("no origin/main here, so nothing was checked for removed names");
            return Ok(Report { problems, skipped });
        }
    };

    let before = Snapshot::new(&git_files(root, &["ls-tree", "-rz", "--name-only", &from])?);
    for Mention { page, line, value } in &mentions {
        if let Some(was) = before.resolve(page, value)
            && now.resolve(page, value).is_none()
        {
            problems.push(format!(
                "{page}:{line}: names a path that is gone: {value} (was {was})"
            ));
        }
    }

    let mut lost = HashSet::new();
    let changed = [
        "diff",
        "--name-only",
        "--no-renames",
        "--diff-filter=MD",
        "-z",
        &from,
    ];
    for file in git_files(root, &changed)?
        .iter()
        .filter(|it| is_crate_code(it))
    {
        let source = git(root, &["show", &format!("{from}:{file}")])?;
        add_rust_names(file, &source, &mut lost)?;
    }
    let suspects: Vec<(&Mention, Vec<String>)> = mentions
        .iter()
        .map(|mention| (mention, rust_names(&mention.value)))
        .map(|(mention, names)| {
            (
                mention,
                names.into_iter().filter(|it| lost.contains(it)).collect(),
            )
        })
        .filter(|(_, names): &(_, Vec<String>)| !names.is_empty())
        .collect();

    // A crate's guide means the crates' code, whatever Python still has under the same name.
    let mut in_crates = HashSet::new();
    let mut elsewhere = HashSet::new();
    if !suspects.is_empty() {
        let wanted: HashSet<&str> = suspects
            .iter()
            .flat_map(|(_, names)| names)
            .map(String::as_str)
            .collect();
        for file in &files {
            if is_crate_code(file) {
                add_rust_names(file, &read(root, file)?, &mut in_crates)?;
            } else if is_other_code(file) {
                elsewhere.extend(
                    words(&read(root, file)?)
                        .filter_map(|it| wanted.get(it))
                        .copied(),
                );
            }
        }
    }
    for (Mention { page, line, value }, names) in &suspects {
        let is_kept = |name: &String| {
            in_crates.contains(name)
                || (!page.starts_with("crates/") && elsewhere.contains(name.as_str()))
        };
        if !names.iter().all(is_kept) {
            problems.push(format!(
                "{page}:{line}: names Rust code that is gone: {value}"
            ));
        }
    }
    Ok(Report {
        problems,
        skipped: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A git repository with one commit, gone when the test ends.
    struct Repository(PathBuf);

    impl Repository {
        fn new(name: &str, files: &[(&str, &str)]) -> Repository {
            let directory = format!("xtask-{}-{name}", std::process::id());
            let repository = Repository(std::env::temp_dir().join(directory));
            std::fs::create_dir(&repository.0).unwrap();
            repository.git(&["init", "--quiet"]);
            repository.write(files);
            repository.git(&["add", "."]);
            let commit = ["commit", "--quiet", "--no-verify", "-m", "one"];
            let author = ["-c", "user.name=t", "-c", "user.email=t@t"];
            repository.git(&[&author[..], &commit[..]].concat());
            repository
        }

        fn git(&self, args: &[&str]) {
            git(&self.0, args).unwrap();
        }

        fn write(&self, files: &[(&str, &str)]) {
            for (file, text) in files {
                let path = self.0.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
        }

        fn problems(&self, base: Option<&str>) -> Vec<String> {
            check_context(&self.0, base).unwrap().problems
        }
    }

    impl Drop for Repository {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn broken_links_headings_and_conflict_markers_fail_without_a_base() {
        let page = [
            "# Top `code`",
            "[ok](specs/README.md#a-heading) [self](#top-code) [web](https://x.y/z)",
            "[gone](specs/GONE.md)",
            "[no heading](specs/README.md#other)",
            "```",
            "[in a fence](GONE.md)",
            "```",
            "<<<<<<< HEAD",
        ];
        let repository = Repository::new(
            "links",
            &[
                ("AGENTS.md", &page.join("\n")),
                ("specs/README.md", "A heading\n---\n"),
                ("docs/elsewhere.md", "[not ours](GONE.md)"),
            ],
        );
        let report = check_context(&repository.0, None).unwrap();
        assert!(report.skipped.unwrap().contains("no origin/main"));
        assert_eq!(
            report.problems,
            [
                "AGENTS.md:8: merge conflict marker",
                "AGENTS.md:3: broken link: specs/GONE.md",
                "AGENTS.md:4: missing heading: specs/README.md#other",
            ]
        );
        let error = check_context(&repository.0, Some("nowhere")).err().unwrap();
        assert!(error.contains("no merge base with nowhere"), "{error}");
    }

    #[test]
    fn a_guide_that_names_a_removed_path_or_rust_name_fails() {
        let guide = [
            "`old.rs` and `b.rs`",
            "`take_in`, `Thread::append`, `Kept`, `outcome`",
            "`Thread::read`, `run()`, `never_there`",
            "`Thread::map`, `Thread::behind`, `Kind::B`",
        ];
        let repository = Repository::new(
            "names",
            &[
                ("crates/a/Cargo.toml", ""),
                ("crates/a/AGENTS.md", &guide.join("\n")),
                ("crates/a/src/old.rs", "fn take_in() {}"),
                (
                    "crates/a/src/b.rs",
                    "struct Thread { pub map: Map<A, B>, behind: bool } \
                     enum Kind { A(u8), B { x: u8 } } \
                     impl Thread { fn append() {} fn read() {} } \
                     struct Kept; fn outcome() {} fn run() {}",
                ),
                ("src/python.py", "def take_in(): ..."),
            ],
        );
        assert!(repository.problems(Some("HEAD")).is_empty());
        std::fs::remove_file(repository.0.join("crates/a/src/old.rs")).unwrap();
        // `append`, `behind` and `B` live on elsewhere, and `run` only in a comment.
        repository.write(&[(
            "crates/a/src/b.rs",
            "struct Thread { map: Map<A, B> } enum Kind { A(u8) } impl Thread { fn read() {} } \
             struct Kept; struct Log { behind: bool } impl Log { fn append() {} } // run",
        )]);
        assert_eq!(
            repository.problems(Some("HEAD")),
            [
                "crates/a/AGENTS.md:1: names a path that is gone: old.rs (was crates/a/src/old.rs)",
                "crates/a/AGENTS.md:2: names Rust code that is gone: take_in",
                "crates/a/AGENTS.md:2: names Rust code that is gone: Thread::append",
                "crates/a/AGENTS.md:3: names Rust code that is gone: run()",
                "crates/a/AGENTS.md:4: names Rust code that is gone: Thread::behind",
                "crates/a/AGENTS.md:4: names Rust code that is gone: Kind::B",
            ]
        );
    }

    #[test]
    fn a_code_span_of_three_backticks_and_crlf_headings_are_read() {
        let page = [
            "```inline``` is a code span, not a fence.",
            "[ok](specs/README.md#a-heading)",
            "[gone](specs/GONE.md)",
        ];
        let repository = Repository::new(
            "crlf",
            &[
                ("AGENTS.md", &page.join("\r\n")),
                ("specs/README.md", "A heading\r\n---\r\n"),
            ],
        );
        assert_eq!(
            repository.problems(None),
            ["AGENTS.md:3: broken link: specs/GONE.md"]
        );
    }

    #[test]
    fn html_tag_anchors_and_link_title_quotes_are_handled() {
        assert_eq!(
            tag_ids(
                r#"<h2 id="sec">Title</h2>
<a name="foo'bar"></a>
<a id="unclosed> text "bleed"</a>
<div data-id="ignored"></div>
<span id='single' name="last"></span>"#
            ),
            ["sec", "foo'bar", "last"]
        );

        let page = [
            r#"[ok](specs/README.md#sec "it's fine")"#,
            r#"[bad1](specs/GONE.md "it's broken")"#,
            r#"[bad2](specs/GONE.md 'say "hi"')"#,
            r#"[bad3](specs/GONE.md "say \"escaped\"")"#,
        ];
        let repository = Repository::new(
            "html-and-titles",
            &[
                ("AGENTS.md", &page.join("\n")),
                ("specs/README.md", r#"<h2 id="sec">Section</h2>"#),
            ],
        );
        assert_eq!(
            repository.problems(None),
            [
                "AGENTS.md:2: broken link: specs/GONE.md",
                "AGENTS.md:3: broken link: specs/GONE.md",
                "AGENTS.md:4: broken link: specs/GONE.md",
            ]
        );
    }
}
